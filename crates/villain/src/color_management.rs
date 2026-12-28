//! `wp_color_management_v1` (v1) protocol handler, color math, and ICC validation.
//!
//! Advertises parametric and ICC image descriptions, CIE 1931 primaries,
//! luminance ranges, mastering display metadata, and `windows_scrgb`. Output
//! descriptions reflect `[compositor.output.display]` HDR/brightness settings.

use std::{
    io::{Read, Seek, SeekFrom},
    os::fd::OwnedFd,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
};

use knave_config::DisplayConfig;
use smithay::{
    output::Output,
    reexports::{
        wayland_protocols::wp::color_management::v1::server::{
            wp_color_management_output_v1::{self, WpColorManagementOutputV1},
            wp_color_management_surface_feedback_v1::{self, WpColorManagementSurfaceFeedbackV1},
            wp_color_management_surface_v1::{self, WpColorManagementSurfaceV1},
            wp_color_manager_v1::{
                self, Feature, Primaries, RenderIntent, TransferFunction, WpColorManagerV1,
            },
            wp_image_description_creator_icc_v1::{self, WpImageDescriptionCreatorIccV1},
            wp_image_description_creator_params_v1::{self, WpImageDescriptionCreatorParamsV1},
            wp_image_description_info_v1::WpImageDescriptionInfoV1,
            wp_image_description_v1::{self, Cause, WpImageDescriptionV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum, Weak,
            backend::{ClientId, GlobalId},
            protocol::{wl_output::WlOutput, wl_surface::WlSurface},
        },
    },
    wayland::compositor::{Cacheable, with_states},
};

use crate::state::Villain;

/// Maximum accepted ICC profile payload size (8 MiB).
const MAX_ICC_BYTES: usize = 8 * 1024 * 1024;
/// Minimum valid ICC header size defined by ICC.1.
const ICC_HEADER_LEN: usize = 128;
/// Default ITU-R BT.2408 SDR reference white in HDR mode (cd/m²).
pub(crate) const DEFAULT_SDR_REFERENCE_NITS: f64 = 203.0;
/// Default peak luminance assumed for HDR outputs without EDID overrides.
pub(crate) const DEFAULT_HDR_MAX_NITS: f64 = 1000.0;
/// Default minimum luminance assumed for HDR outputs.
pub(crate) const DEFAULT_HDR_MIN_NITS: f64 = 0.005;

/// Transfer-function encoding identifiers shared with `color_manage.glsl`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum ColorTransfer {
    #[default]
    Srgb,
    ExtSrgb,
    Gamma22,
    Gamma28,
    Bt1886,
    Linear,
    St2084Pq,
    Hlg,
    Power(f32),
}

impl ColorTransfer {
    /// Shader enum ID matching `color_manage.glsl`.
    pub(crate) fn shader_id(self) -> i32 {
        match self {
            Self::Srgb | Self::ExtSrgb => 0,
            Self::Gamma22 => 1,
            Self::Gamma28 => 2,
            Self::Bt1886 => 3,
            Self::Linear => 4,
            Self::St2084Pq => 5,
            Self::Hlg => 6,
            Self::Power(_) => 7,
        }
    }

    pub(crate) fn power_exponent(self) -> f32 {
        match self {
            Self::Power(exp) => exp,
            Self::Gamma22 => 2.2,
            Self::Gamma28 => 2.8,
            Self::Bt1886 => 2.4,
            _ => 1.0,
        }
    }

    pub(crate) fn named(self) -> Option<TransferFunction> {
        match self {
            Self::Srgb => Some(TransferFunction::Srgb),
            Self::ExtSrgb => Some(TransferFunction::ExtSrgb),
            Self::Gamma22 => Some(TransferFunction::Gamma22),
            Self::Gamma28 => Some(TransferFunction::Gamma28),
            Self::Bt1886 => Some(TransferFunction::Bt1886),
            Self::Linear => Some(TransferFunction::ExtLinear),
            Self::St2084Pq => Some(TransferFunction::St2084Pq),
            Self::Hlg => Some(TransferFunction::Hlg),
            Self::Power(_) => None,
        }
    }

    pub(crate) fn from_protocol(tf: TransferFunction) -> Option<Self> {
        match tf {
            TransferFunction::Srgb => Some(Self::Srgb),
            TransferFunction::ExtSrgb => Some(Self::ExtSrgb),
            TransferFunction::Gamma22 => Some(Self::Gamma22),
            TransferFunction::Gamma28 => Some(Self::Gamma28),
            TransferFunction::Bt1886 => Some(Self::Bt1886),
            TransferFunction::ExtLinear => Some(Self::Linear),
            TransferFunction::St2084Pq => Some(Self::St2084Pq),
            TransferFunction::Hlg => Some(Self::Hlg),
            _ => None,
        }
    }

    pub(crate) fn is_hdr(self) -> bool {
        matches!(self, Self::St2084Pq | Self::Hlg)
    }
}

/// CIE 1931 xy chromaticity coordinates for a color space's primaries and white point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Chromaticities {
    pub r: [f64; 2],
    pub g: [f64; 2],
    pub b: [f64; 2],
    pub w: [f64; 2],
}

impl Chromaticities {
    pub(crate) const SRGB: Self = Self {
        r: [0.640, 0.330],
        g: [0.300, 0.600],
        b: [0.150, 0.060],
        w: [0.3127, 0.3290],
    };
    pub(crate) const BT2020: Self = Self {
        r: [0.708, 0.292],
        g: [0.170, 0.797],
        b: [0.131, 0.046],
        w: [0.3127, 0.3290],
    };
    pub(crate) const DISPLAY_P3: Self = Self {
        r: [0.680, 0.320],
        g: [0.265, 0.690],
        b: [0.150, 0.060],
        w: [0.3127, 0.3290],
    };
    pub(crate) const DCI_P3: Self = Self {
        r: [0.680, 0.320],
        g: [0.265, 0.690],
        b: [0.150, 0.060],
        w: [0.314, 0.351],
    };
    pub(crate) const ADOBE_RGB: Self = Self {
        r: [0.640, 0.330],
        g: [0.210, 0.710],
        b: [0.150, 0.060],
        w: [0.3127, 0.3290],
    };

    pub(crate) fn from_named(p: Primaries) -> Option<Self> {
        match p {
            Primaries::Srgb => Some(Self::SRGB),
            Primaries::Bt2020 => Some(Self::BT2020),
            Primaries::DisplayP3 => Some(Self::DISPLAY_P3),
            Primaries::DciP3 => Some(Self::DCI_P3),
            Primaries::AdobeRgb => Some(Self::ADOBE_RGB),
            _ => None,
        }
    }

    pub(crate) fn is_valid(self) -> bool {
        let coords = [self.r, self.g, self.b, self.w];
        if coords.iter().any(|[x, y]| {
            !x.is_finite() || !y.is_finite() || *y <= 1e-6 || *x < 0.0 || *x > 1.0 || *y > 1.0
        }) {
            return false;
        }
        // Reject degenerate/collinear primaries.
        rgb_to_xyz(self).is_some()
    }

    fn to_protocol_i32(v: f64) -> i32 {
        (v * 1_000_000.0).round() as i32
    }
}

/// Primary color volume luminance range and reference white (cd/m²).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Luminances {
    pub min: f64,
    pub max: f64,
    pub reference: f64,
}

impl Default for Luminances {
    fn default() -> Self {
        Self {
            min: 0.2,
            max: 80.0,
            reference: 80.0,
        }
    }
}

/// Resolved image description metadata shared across protocol and GLES/DRM paths.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ColorDescription {
    pub id: u32,
    pub primaries_named: Option<Primaries>,
    pub primaries: Chromaticities,
    pub transfer: ColorTransfer,
    pub luminances: Luminances,
    pub target_primaries: Option<Chromaticities>,
    pub target_luminance: Option<(f64, f64)>,
    pub max_cll: Option<u32>,
    pub max_fall: Option<u32>,
    pub icc_version_major: Option<u8>,
}

impl ColorDescription {
    pub(crate) fn srgb(id: u32) -> Self {
        Self {
            id,
            primaries_named: Some(Primaries::Srgb),
            primaries: Chromaticities::SRGB,
            transfer: ColorTransfer::Srgb,
            luminances: Luminances::default(),
            target_primaries: None,
            target_luminance: None,
            max_cll: None,
            max_fall: None,
            icc_version_major: None,
        }
    }

    pub(crate) fn windows_scrgb(id: u32) -> Self {
        Self {
            id,
            primaries_named: Some(Primaries::Srgb),
            primaries: Chromaticities::SRGB,
            transfer: ColorTransfer::Linear,
            luminances: Luminances {
                min: 0.2,
                max: 80.0,
                reference: 80.0,
            },
            target_primaries: None,
            target_luminance: None,
            max_cll: None,
            max_fall: None,
            icc_version_major: None,
        }
    }

    pub(crate) fn hdr_bt2020_pq(id: u32, sdr_reference_nits: f64) -> Self {
        Self {
            id,
            primaries_named: Some(Primaries::Bt2020),
            primaries: Chromaticities::BT2020,
            transfer: ColorTransfer::St2084Pq,
            luminances: Luminances {
                min: DEFAULT_HDR_MIN_NITS,
                max: DEFAULT_HDR_MAX_NITS,
                reference: sdr_reference_nits,
            },
            target_primaries: Some(Chromaticities::BT2020),
            target_luminance: Some((DEFAULT_HDR_MIN_NITS, DEFAULT_HDR_MAX_NITS)),
            max_cll: Some(DEFAULT_HDR_MAX_NITS as u32),
            max_fall: Some(400),
            icc_version_major: None,
        }
    }

    pub(crate) fn is_default_srgb(&self) -> bool {
        self.primaries_named == Some(Primaries::Srgb)
            && self.transfer == ColorTransfer::Srgb
            && !self.is_hdr()
    }

    pub(crate) fn is_hdr(&self) -> bool {
        self.transfer.is_hdr() || self.luminances.max > self.luminances.reference * 1.1
    }
}

/// Double-buffered color-management state attached to a `WlSurface`.
#[derive(Clone, Debug)]
pub(crate) struct SurfaceColorState {
    pub description: Option<Arc<ColorDescription>>,
    pub intent: RenderIntent,
}

impl Default for SurfaceColorState {
    fn default() -> Self {
        Self {
            description: None,
            intent: RenderIntent::Perceptual,
        }
    }
}

impl Cacheable for SurfaceColorState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        self.clone()
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

/// Returns the committed color description for `surface`, if explicitly set.
pub(crate) fn surface_color_description(surface: &WlSurface) -> Option<Arc<ColorDescription>> {
    with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceColorState>()
            .current()
            .description
            .clone()
    })
}

/// Resolve whether HDR is requested for `output_name` by `[[compositor.output.display]]`.
pub(crate) fn resolve_hdr_enabled(rules: &[DisplayConfig], output_name: &str) -> bool {
    let mut enabled = false;
    for rule in rules {
        if crate::input_devices::matches(&rule.name, output_name)
            && let Some(value) = rule.hdr
        {
            enabled = value;
        }
    }
    enabled
}

/// Resolve SDR reference white luminance in nits for `output_name`.
pub(crate) fn resolve_sdr_brightness(rules: &[DisplayConfig], output_name: &str) -> f64 {
    let mut nits = DEFAULT_SDR_REFERENCE_NITS;
    for rule in rules {
        if crate::input_devices::matches(&rule.name, output_name)
            && let Some(value) = rule.sdr_brightness
        {
            nits = value;
        }
    }
    nits
}

/// Resolve whether `wp_color_management_v1` processing is enabled for `output_name`.
pub(crate) fn resolve_color_management_enabled(rules: &[DisplayConfig], output_name: &str) -> bool {
    let mut enabled = true;
    for rule in rules {
        if crate::input_devices::matches(&rule.name, output_name)
            && let Some(value) = rule.color_management
        {
            enabled = value;
        }
    }
    enabled
}

/// Compositor-wide `wp_color_management_v1` tracker.
pub(crate) struct ColorManagementState {
    #[allow(dead_code)]
    global: GlobalId,
    next_id: AtomicU32,
    srgb_default: Arc<ColorDescription>,
    outputs: Vec<Weak<WpColorManagementOutputV1>>,
    feedbacks: Vec<(Weak<WpColorManagementSurfaceFeedbackV1>, Weak<WlSurface>)>,
}

impl ColorManagementState {
    pub(crate) fn new(display: &DisplayHandle) -> Self {
        let global = display.create_global::<Villain, WpColorManagerV1, ()>(1, ());
        Self {
            global,
            next_id: AtomicU32::new(2),
            srgb_default: Arc::new(ColorDescription::srgb(1)),
            outputs: Vec::new(),
            feedbacks: Vec::new(),
        }
    }

    pub(crate) fn alloc_id(&self) -> u32 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if id == 0 {
            self.next_id.fetch_add(1, Ordering::Relaxed)
        } else {
            id
        }
    }

    pub(crate) fn srgb_default(&self) -> Arc<ColorDescription> {
        Arc::clone(&self.srgb_default)
    }

    /// Notify bound color-management output and surface-feedback objects that
    /// output color characteristics changed (e.g. after config reload or HDR toggle).
    pub(crate) fn notify_outputs_changed(&mut self) {
        self.outputs.retain(|weak| {
            if let Ok(obj) = weak.upgrade() {
                obj.image_description_changed();
                true
            } else {
                false
            }
        });
        let next_id = &self.next_id;
        self.feedbacks.retain(|(weak, _)| {
            if let Ok(obj) = weak.upgrade() {
                let raw = next_id.fetch_add(1, Ordering::Relaxed);
                let id = if raw == 0 {
                    next_id.fetch_add(1, Ordering::Relaxed)
                } else {
                    raw
                };
                obj.preferred_changed(id);
                true
            } else {
                false
            }
        });
    }
}

impl Villain {
    /// Returns the preferred `ColorDescription` for `output` based on config
    /// and runtime HDR availability.
    pub(crate) fn output_color_description(&self, output: &Output) -> Arc<ColorDescription> {
        let name = output.name();
        let hdr_active = self
            .tty
            .as_ref()
            .is_some_and(|tty| tty.output_hdr_active(&name));
        self.output_color_description_for_hdr(output, hdr_active)
    }

    pub(crate) fn output_color_description_for_hdr(
        &self,
        output: &Output,
        hdr_active: bool,
    ) -> Arc<ColorDescription> {
        let name = output.name();
        let hdr_requested = resolve_hdr_enabled(&self.config.output.display, &name);
        if hdr_requested && hdr_active {
            let sdr_nits = resolve_sdr_brightness(&self.config.output.display, &name);
            Arc::new(ColorDescription::hdr_bt2020_pq(
                self.color_mgmt.alloc_id(),
                sdr_nits,
            ))
        } else {
            self.color_mgmt.srgb_default()
        }
    }
}

// ---------------------------------------------------------------------------
// Color space matrix math (CIE 1931 xy -> XYZ + Bradford D65 adaptation)
// ---------------------------------------------------------------------------

type Mat3 = [[f64; 3]; 3];

fn xy_to_xyz([x, y]: [f64; 2]) -> [f64; 3] {
    [x / y, 1.0, (1.0 - x - y) / y]
}

fn invert_mat3(m: Mat3) -> Option<Mat3> {
    let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    Some([
        [
            (m[1][1] * m[2][2] - m[1][2] * m[2][1]) * inv,
            (m[0][2] * m[2][1] - m[0][1] * m[2][2]) * inv,
            (m[0][1] * m[1][2] - m[0][2] * m[1][1]) * inv,
        ],
        [
            (m[1][2] * m[2][0] - m[1][0] * m[2][2]) * inv,
            (m[0][0] * m[2][2] - m[0][2] * m[2][0]) * inv,
            (m[0][2] * m[1][0] - m[0][0] * m[1][2]) * inv,
        ],
        [
            (m[1][0] * m[2][1] - m[1][1] * m[2][0]) * inv,
            (m[0][1] * m[2][0] - m[0][0] * m[2][1]) * inv,
            (m[0][0] * m[1][1] - m[0][1] * m[1][0]) * inv,
        ],
    ])
}

fn mul_mat3(a: Mat3, b: Mat3) -> Mat3 {
    let mut out = [[0.0; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    out
}

fn mul_vec3(m: Mat3, v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn rgb_to_xyz(c: Chromaticities) -> Option<Mat3> {
    let r = xy_to_xyz(c.r);
    let g = xy_to_xyz(c.g);
    let b = xy_to_xyz(c.b);
    let w = xy_to_xyz(c.w);
    let basis = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
    let inv = invert_mat3(basis)?;
    let s = mul_vec3(inv, w);
    Some([
        [r[0] * s[0], g[0] * s[1], b[0] * s[2]],
        [r[1] * s[0], g[1] * s[1], b[1] * s[2]],
        [r[2] * s[0], g[2] * s[1], b[2] * s[2]],
    ])
}

/// Bradford chromatic adaptation matrix from source white to destination white.
fn bradford_adaptation(src_w: [f64; 2], dst_w: [f64; 2]) -> Mat3 {
    const M: Mat3 = [
        [0.8951, 0.2664, -0.1614],
        [-0.7502, 1.7135, 0.0367],
        [0.0389, -0.0685, 1.0296],
    ];
    const M_INV: Mat3 = [
        [0.9869929, -0.1470543, 0.1599627],
        [0.4323053, 0.5183603, 0.0492912],
        [-0.0085287, 0.0400428, 0.9684867],
    ];
    let s = mul_vec3(M, xy_to_xyz(src_w));
    let d = mul_vec3(M, xy_to_xyz(dst_w));
    let diag = [
        [d[0] / s[0], 0.0, 0.0],
        [0.0, d[1] / s[1], 0.0],
        [0.0, 0.0, d[2] / s[2]],
    ];
    mul_mat3(M_INV, mul_mat3(diag, M))
}

/// Compute a column-major 3×3 matrix converting linear RGB from `src` to `dst`
/// primaries (including Bradford chromatic adaptation when white points differ).
pub(crate) fn gamut_matrix_col_major(src: Chromaticities, dst: Chromaticities) -> [f32; 9] {
    let Some(s_to_xyz) = rgb_to_xyz(src) else {
        return [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    };
    let Some(d_to_xyz) = rgb_to_xyz(dst) else {
        return [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    };
    let Some(xyz_to_d) = invert_mat3(d_to_xyz) else {
        return [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    };
    let adapt = if (src.w[0] - dst.w[0]).abs() > 1e-4 || (src.w[1] - dst.w[1]).abs() > 1e-4 {
        bradford_adaptation(src.w, dst.w)
    } else {
        [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
    };
    let m = mul_mat3(xyz_to_d, mul_mat3(adapt, s_to_xyz));
    [
        m[0][0] as f32,
        m[1][0] as f32,
        m[2][0] as f32,
        m[0][1] as f32,
        m[1][1] as f32,
        m[2][1] as f32,
        m[0][2] as f32,
        m[1][2] as f32,
        m[2][2] as f32,
    ]
}

// ---------------------------------------------------------------------------
// ICC v2/v4 validation and basic tag parsing
// ---------------------------------------------------------------------------

pub(crate) fn parse_icc_profile(bytes: &[u8], id: u32) -> Result<ColorDescription, String> {
    if bytes.len() < ICC_HEADER_LEN {
        return Err("ICC profile shorter than 128-byte header".into());
    }
    let declared_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if declared_size < ICC_HEADER_LEN || declared_size > bytes.len() {
        return Err("ICC profile declared size is invalid or truncated".into());
    }
    if &bytes[36..40] != b"acsp" {
        return Err("ICC profile missing 'acsp' signature".into());
    }
    let version_major = bytes[8];
    if !matches!(version_major, 2 | 4) {
        return Err(format!(
            "unsupported ICC profile major version {version_major}"
        ));
    }
    let class = &bytes[12..16];
    if !matches!(class, b"mntr" | b"scnr" | b"prtr" | b"spac") {
        return Err("unsupported ICC profile device class".into());
    }
    let color_space = &bytes[16..20];
    if color_space != b"RGB " {
        return Err("only RGB ICC profiles are supported".into());
    }

    let mut desc = ColorDescription::srgb(id);
    desc.icc_version_major = Some(version_major);

    // Parse tag table if present (bounded to prevent malicious tag counts).
    if bytes.len() >= 132 {
        let tag_count =
            u32::from_be_bytes([bytes[128], bytes[129], bytes[130], bytes[131]]) as usize;
        if tag_count > 1024 {
            return Err("ICC profile tag count exceeds limit".into());
        }
        let table_end = 132usize.saturating_add(tag_count.saturating_mul(12));
        if table_end <= bytes.len() {
            let mut r_xyz = None;
            let mut g_xyz = None;
            let mut b_xyz = None;
            for i in 0..tag_count {
                let base = 132 + i * 12;
                let sig = &bytes[base..base + 4];
                let off = u32::from_be_bytes([
                    bytes[base + 4],
                    bytes[base + 5],
                    bytes[base + 6],
                    bytes[base + 7],
                ]) as usize;
                let len = u32::from_be_bytes([
                    bytes[base + 8],
                    bytes[base + 9],
                    bytes[base + 10],
                    bytes[base + 11],
                ]) as usize;
                let Some(end) = off.checked_add(len) else {
                    continue;
                };
                if end > bytes.len() {
                    continue;
                }
                let payload = &bytes[off..end];
                match sig {
                    b"cICP" if payload.len() >= 12 && &payload[0..4] == b"cicp" => {
                        let cp = payload[8];
                        let tc = payload[9];
                        match cp {
                            1 => {
                                desc.primaries_named = Some(Primaries::Srgb);
                                desc.primaries = Chromaticities::SRGB;
                            }
                            9 => {
                                desc.primaries_named = Some(Primaries::Bt2020);
                                desc.primaries = Chromaticities::BT2020;
                            }
                            12 => {
                                desc.primaries_named = Some(Primaries::DisplayP3);
                                desc.primaries = Chromaticities::DISPLAY_P3;
                            }
                            _ => {}
                        }
                        match tc {
                            13 => desc.transfer = ColorTransfer::Srgb,
                            16 => {
                                desc.transfer = ColorTransfer::St2084Pq;
                                desc.luminances = Luminances {
                                    min: DEFAULT_HDR_MIN_NITS,
                                    max: DEFAULT_HDR_MAX_NITS,
                                    reference: DEFAULT_SDR_REFERENCE_NITS,
                                };
                            }
                            18 => {
                                desc.transfer = ColorTransfer::Hlg;
                                desc.luminances = Luminances {
                                    min: DEFAULT_HDR_MIN_NITS,
                                    max: DEFAULT_HDR_MAX_NITS,
                                    reference: DEFAULT_SDR_REFERENCE_NITS,
                                };
                            }
                            8 => desc.transfer = ColorTransfer::Linear,
                            _ => {}
                        }
                    }
                    b"rXYZ" => r_xyz = parse_icc_xyz_xy(payload),
                    b"gXYZ" => g_xyz = parse_icc_xyz_xy(payload),
                    b"bXYZ" => b_xyz = parse_icc_xyz_xy(payload),
                    _ => {}
                }
            }
            if let (Some(r), Some(g), Some(b)) = (r_xyz, g_xyz, b_xyz)
                && desc.primaries_named.is_none()
            {
                let candidate = Chromaticities {
                    r,
                    g,
                    b,
                    w: Chromaticities::SRGB.w,
                };
                if candidate.is_valid() {
                    desc.primaries = candidate;
                    desc.primaries_named = None;
                }
            }
        }
    }

    Ok(desc)
}

fn parse_icc_xyz_xy(payload: &[u8]) -> Option<[f64; 2]> {
    if payload.len() < 20 || &payload[0..4] != b"XYZ " {
        return None;
    }
    let s15f16 = |slice: &[u8]| {
        i32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]) as f64 / 65536.0
    };
    let x = s15f16(&payload[8..12]);
    let y = s15f16(&payload[12..16]);
    let z = s15f16(&payload[16..20]);
    let sum = x + y + z;
    if !sum.is_finite() || sum <= 1e-6 {
        return None;
    }
    Some([x / sum, y / sum])
}

fn read_icc_fd(fd: OwnedFd, offset: u32, length: u32) -> Result<Vec<u8>, String> {
    let len = length as usize;
    if len == 0 || len > MAX_ICC_BYTES {
        return Err(format!("ICC profile length {len} is out of bounds"));
    }
    let mut file = std::fs::File::from(fd);
    file.seek(SeekFrom::Start(u64::from(offset)))
        .map_err(|e| format!("failed to seek ICC profile fd: {e}"))?;
    let mut bytes = Vec::with_capacity(len);
    file.take(len as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("failed to read ICC profile fd: {e}"))?;
    if bytes.len() != len {
        return Err("ICC profile fd ended before declared length".into());
    }
    Ok(bytes)
}

// ---------------------------------------------------------------------------
// Wayland object data and dispatch implementations
// ---------------------------------------------------------------------------

pub(crate) struct ImageDescriptionData {
    pub description: Option<Arc<ColorDescription>>,
}

#[derive(Default)]
struct IccCreatorState {
    icc_file: Option<(OwnedFd, u32, u32)>,
}

pub(crate) struct IccCreatorData(Mutex<IccCreatorState>);

#[derive(Default)]
struct ParamsCreatorState {
    primaries_set: bool,
    primaries_named: Option<Primaries>,
    primaries: Option<Chromaticities>,
    tf_set: bool,
    transfer: Option<ColorTransfer>,
    luminances_set: bool,
    luminances: Option<Luminances>,
    mastering_primaries: Option<Chromaticities>,
    mastering_luminance: Option<(f64, f64)>,
    max_cll: Option<u32>,
    max_fall: Option<u32>,
    invalid_reason: Option<&'static str>,
}

pub(crate) struct ParamsCreatorData(Mutex<ParamsCreatorState>);

pub(crate) struct ColorSurfaceData(Weak<WlSurface>);

pub(crate) struct ColorFeedbackData(Weak<WlSurface>);

impl GlobalDispatch<WpColorManagerV1, ()> for Villain {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WpColorManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        for intent in [
            RenderIntent::Perceptual,
            RenderIntent::Relative,
            RenderIntent::Saturation,
            RenderIntent::Absolute,
            RenderIntent::RelativeBpc,
        ] {
            manager.supported_intent(intent);
        }
        for feature in [
            Feature::IccV2V4,
            Feature::Parametric,
            Feature::SetPrimaries,
            Feature::SetTfPower,
            Feature::SetLuminances,
            Feature::SetMasteringDisplayPrimaries,
            Feature::ExtendedTargetVolume,
            Feature::WindowsScrgb,
        ] {
            manager.supported_feature(feature);
        }
        for tf in [
            TransferFunction::Srgb,
            TransferFunction::ExtSrgb,
            TransferFunction::Gamma22,
            TransferFunction::Gamma28,
            TransferFunction::Bt1886,
            TransferFunction::ExtLinear,
            TransferFunction::St2084Pq,
            TransferFunction::Hlg,
        ] {
            manager.supported_tf_named(tf);
        }
        for primaries in [
            Primaries::Srgb,
            Primaries::Bt2020,
            Primaries::DisplayP3,
            Primaries::DciP3,
            Primaries::AdobeRgb,
        ] {
            manager.supported_primaries_named(primaries);
        }
        manager.done();
    }

    fn can_view(_client: Client, _global_data: &()) -> bool {
        true
    }
}

impl Dispatch<WpColorManagerV1, ()> for Villain {
    fn request(
        state: &mut Self,
        _client: &Client,
        _manager: &WpColorManagerV1,
        request: wp_color_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_color_manager_v1::Request::GetOutput { id, output } => {
                let obj = data_init.init(id, output);
                state.color_mgmt.outputs.push(obj.downgrade());
            }
            wp_color_manager_v1::Request::GetSurface { id, surface } => {
                data_init.init(id, ColorSurfaceData(surface.downgrade()));
            }
            wp_color_manager_v1::Request::GetSurfaceFeedback { id, surface } => {
                let obj = data_init.init(id, ColorFeedbackData(surface.downgrade()));
                state
                    .color_mgmt
                    .feedbacks
                    .push((obj.downgrade(), surface.downgrade()));
            }
            wp_color_manager_v1::Request::CreateIccCreator { obj } => {
                data_init.init(obj, IccCreatorData(Mutex::new(IccCreatorState::default())));
            }
            wp_color_manager_v1::Request::CreateParametricCreator { obj } => {
                data_init.init(
                    obj,
                    ParamsCreatorData(Mutex::new(ParamsCreatorState::default())),
                );
            }
            wp_color_manager_v1::Request::CreateWindowsScrgb { image_description } => {
                let id = state.color_mgmt.alloc_id();
                let desc = Arc::new(ColorDescription::windows_scrgb(id));
                let obj = data_init.init(
                    image_description,
                    ImageDescriptionData {
                        description: Some(desc),
                    },
                );
                obj.ready(id);
            }
            wp_color_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<WpColorManagementOutputV1, WlOutput> for Villain {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WpColorManagementOutputV1,
        request: wp_color_management_output_v1::Request,
        wl_output: &WlOutput,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_color_management_output_v1::Request::GetImageDescription { image_description } => {
                let output = Output::from_resource(wl_output);
                let desc = output
                    .map(|out| state.output_color_description(&out))
                    .unwrap_or_else(|| state.color_mgmt.srgb_default());
                let id = desc.id;
                let obj = data_init.init(
                    image_description,
                    ImageDescriptionData {
                        description: Some(desc),
                    },
                );
                obj.ready(id);
            }
            wp_color_management_output_v1::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &WpColorManagementOutputV1,
        _data: &WlOutput,
    ) {
        let id = resource.id();
        state.color_mgmt.outputs.retain(|weak| weak.id() != id);
    }
}

impl Dispatch<WpColorManagementSurfaceV1, ColorSurfaceData> for Villain {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &WpColorManagementSurfaceV1,
        request: wp_color_management_surface_v1::Request,
        data: &ColorSurfaceData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_color_management_surface_v1::Request::SetImageDescription {
                image_description,
                render_intent,
            } => {
                let Ok(surface) = data.0.upgrade() else {
                    resource.post_error(
                        wp_color_management_surface_v1::Error::Inert,
                        "wl_surface has been destroyed",
                    );
                    return;
                };
                let intent = match render_intent {
                    WEnum::Value(intent) => intent,
                    WEnum::Unknown(_) => {
                        resource.post_error(
                            wp_color_management_surface_v1::Error::RenderIntent,
                            "unsupported render intent",
                        );
                        return;
                    }
                };
                let Some(desc) = image_description
                    .data::<ImageDescriptionData>()
                    .and_then(|d| d.description.clone())
                else {
                    resource.post_error(
                        wp_color_management_surface_v1::Error::ImageDescription,
                        "image description is not ready",
                    );
                    return;
                };
                with_states(&surface, |states| {
                    let mut pending = states.cached_state.get::<SurfaceColorState>();
                    let state = pending.pending();
                    state.description = Some(desc);
                    state.intent = intent;
                });
            }
            wp_color_management_surface_v1::Request::UnsetImageDescription => {
                let Ok(surface) = data.0.upgrade() else {
                    resource.post_error(
                        wp_color_management_surface_v1::Error::Inert,
                        "wl_surface has been destroyed",
                    );
                    return;
                };
                with_states(&surface, |states| {
                    let mut pending = states.cached_state.get::<SurfaceColorState>();
                    let state = pending.pending();
                    state.description = None;
                    state.intent = RenderIntent::Perceptual;
                });
            }
            wp_color_management_surface_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<WpColorManagementSurfaceFeedbackV1, ColorFeedbackData> for Villain {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpColorManagementSurfaceFeedbackV1,
        request: wp_color_management_surface_feedback_v1::Request,
        data: &ColorFeedbackData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let preferred_desc = |state: &Villain| -> Arc<ColorDescription> {
            let output = data.0.upgrade().ok().and_then(|surface| {
                state
                    .window_for_surface(&surface)
                    .and_then(|window| state.workspace_for_window(&window))
                    .and_then(|ws| state.output_for_workspace(ws))
                    .cloned()
            });
            output
                .or_else(|| state.space.outputs().next().cloned())
                .map(|out| state.output_color_description(&out))
                .unwrap_or_else(|| state.color_mgmt.srgb_default())
        };
        match request {
            wp_color_management_surface_feedback_v1::Request::GetPreferred {
                image_description,
            }
            | wp_color_management_surface_feedback_v1::Request::GetPreferredParametric {
                image_description,
            } => {
                if data.0.upgrade().is_err() {
                    resource.post_error(
                        wp_color_management_surface_feedback_v1::Error::Inert,
                        "wl_surface has been destroyed",
                    );
                    return;
                }
                let desc = preferred_desc(state);
                let id = desc.id;
                let obj = data_init.init(
                    image_description,
                    ImageDescriptionData {
                        description: Some(desc),
                    },
                );
                obj.ready(id);
            }
            wp_color_management_surface_feedback_v1::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &WpColorManagementSurfaceFeedbackV1,
        _data: &ColorFeedbackData,
    ) {
        let id = resource.id();
        state
            .color_mgmt
            .feedbacks
            .retain(|(weak, _)| weak.id() != id);
    }
}

impl Dispatch<WpImageDescriptionCreatorIccV1, IccCreatorData> for Villain {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpImageDescriptionCreatorIccV1,
        request: wp_image_description_creator_icc_v1::Request,
        data: &IccCreatorData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_image_description_creator_icc_v1::Request::SetIccFile {
                icc_profile,
                offset,
                length,
            } => {
                let mut guard = data.0.lock().unwrap();
                if guard.icc_file.is_some() {
                    resource.post_error(
                        wp_image_description_creator_icc_v1::Error::AlreadySet,
                        "ICC profile file was already set",
                    );
                    return;
                }
                if length == 0 {
                    resource.post_error(
                        wp_image_description_creator_icc_v1::Error::BadSize,
                        "ICC profile length must be greater than zero",
                    );
                    return;
                }
                guard.icc_file = Some((icc_profile, offset, length));
            }
            wp_image_description_creator_icc_v1::Request::Create { image_description } => {
                let icc_file = data.0.lock().unwrap().icc_file.take();
                let Some((fd, offset, length)) = icc_file else {
                    resource.post_error(
                        wp_image_description_creator_icc_v1::Error::IncompleteSet,
                        "set_icc_file must be called before create",
                    );
                    return;
                };
                let id = state.color_mgmt.alloc_id();
                match read_icc_fd(fd, offset, length)
                    .and_then(|bytes| parse_icc_profile(&bytes, id))
                {
                    Ok(desc) => {
                        let obj = data_init.init(
                            image_description,
                            ImageDescriptionData {
                                description: Some(Arc::new(desc)),
                            },
                        );
                        obj.ready(id);
                    }
                    Err(reason) => {
                        let obj = data_init.init(
                            image_description,
                            ImageDescriptionData { description: None },
                        );
                        obj.failed(Cause::Unsupported, reason.to_string());
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionCreatorParamsV1, ParamsCreatorData> for Villain {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpImageDescriptionCreatorParamsV1,
        request: wp_image_description_creator_params_v1::Request,
        data: &ParamsCreatorData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let mut guard = data.0.lock().unwrap();
        match request {
            wp_image_description_creator_params_v1::Request::SetTfNamed { tf } => {
                if guard.tf_set {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::AlreadySet,
                        "transfer function already set",
                    );
                    return;
                }
                let parsed = match tf {
                    WEnum::Value(v) => ColorTransfer::from_protocol(v),
                    WEnum::Unknown(_) => None,
                };
                let Some(transfer) = parsed else {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::InvalidTf,
                        "unsupported named transfer function",
                    );
                    return;
                };
                guard.tf_set = true;
                guard.transfer = Some(transfer);
            }
            wp_image_description_creator_params_v1::Request::SetTfPower { eexp } => {
                if guard.tf_set {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::AlreadySet,
                        "transfer function already set",
                    );
                    return;
                }
                if !(10_000..=100_000).contains(&eexp) {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::InvalidTf,
                        "power exponent must be between 1.0 and 10.0",
                    );
                    return;
                }
                guard.tf_set = true;
                guard.transfer = Some(ColorTransfer::Power(eexp as f32 / 10_000.0));
            }
            wp_image_description_creator_params_v1::Request::SetPrimariesNamed { primaries } => {
                if guard.primaries_set {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::AlreadySet,
                        "primaries already set",
                    );
                    return;
                }
                let named = match primaries {
                    WEnum::Value(v) => v,
                    WEnum::Unknown(_) => {
                        resource.post_error(
                            wp_image_description_creator_params_v1::Error::InvalidPrimariesNamed,
                            "unsupported named primaries",
                        );
                        return;
                    }
                };
                let Some(chroma) = Chromaticities::from_named(named) else {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::InvalidPrimariesNamed,
                        "unsupported named primaries",
                    );
                    return;
                };
                guard.primaries_set = true;
                guard.primaries_named = Some(named);
                guard.primaries = Some(chroma);
            }
            wp_image_description_creator_params_v1::Request::SetPrimaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => {
                if guard.primaries_set {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::AlreadySet,
                        "primaries already set",
                    );
                    return;
                }
                let scale = |v: i32| f64::from(v) / 1_000_000.0;
                let chroma = Chromaticities {
                    r: [scale(r_x), scale(r_y)],
                    g: [scale(g_x), scale(g_y)],
                    b: [scale(b_x), scale(b_y)],
                    w: [scale(w_x), scale(w_y)],
                };
                if !chroma.is_valid() {
                    guard.invalid_reason = Some("invalid CIE 1931 chromaticity coordinates");
                }
                guard.primaries_set = true;
                guard.primaries_named = None;
                guard.primaries = Some(chroma);
            }
            wp_image_description_creator_params_v1::Request::SetLuminances {
                min_lum,
                max_lum,
                reference_lum,
            } => {
                if guard.luminances_set {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::AlreadySet,
                        "luminances already set",
                    );
                    return;
                }
                let min = f64::from(min_lum) / 10_000.0;
                let max = f64::from(max_lum);
                let reference = f64::from(reference_lum);
                if max <= min || reference <= min {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::InvalidLuminance,
                        "max_lum and reference_lum must exceed min_lum",
                    );
                    return;
                }
                guard.luminances_set = true;
                guard.luminances = Some(Luminances {
                    min,
                    max,
                    reference,
                });
            }
            wp_image_description_creator_params_v1::Request::SetMasteringDisplayPrimaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => {
                let scale = |v: i32| f64::from(v) / 1_000_000.0;
                let chroma = Chromaticities {
                    r: [scale(r_x), scale(r_y)],
                    g: [scale(g_x), scale(g_y)],
                    b: [scale(b_x), scale(b_y)],
                    w: [scale(w_x), scale(w_y)],
                };
                if !chroma.is_valid() {
                    guard.invalid_reason = Some("invalid mastering display primaries");
                } else {
                    guard.mastering_primaries = Some(chroma);
                }
            }
            wp_image_description_creator_params_v1::Request::SetMasteringLuminance {
                min_lum,
                max_lum,
            } => {
                let min = f64::from(min_lum) / 10_000.0;
                let max = f64::from(max_lum);
                if max <= min {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::InvalidLuminance,
                        "mastering max_lum must exceed min_lum",
                    );
                    return;
                }
                guard.mastering_luminance = Some((min, max));
            }
            wp_image_description_creator_params_v1::Request::SetMaxCll { max_cll } => {
                guard.max_cll = Some(max_cll);
            }
            wp_image_description_creator_params_v1::Request::SetMaxFall { max_fall } => {
                guard.max_fall = Some(max_fall);
            }
            wp_image_description_creator_params_v1::Request::Create { image_description } => {
                if !guard.primaries_set || !guard.tf_set {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::IncompleteSet,
                        "primaries and transfer function must be set before create",
                    );
                    return;
                }
                if let (Some(cll), Some(fall)) = (guard.max_cll, guard.max_fall)
                    && fall > cll
                {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::InvalidLuminance,
                        "max_fall must not exceed max_cll",
                    );
                    return;
                }
                if let Some((min_l, max_l)) = guard.mastering_luminance {
                    if let Some(cll) = guard.max_cll
                        && (f64::from(cll) <= min_l || f64::from(cll) > max_l)
                    {
                        resource.post_error(
                            wp_image_description_creator_params_v1::Error::InvalidLuminance,
                            "max_cll must lie within mastering luminance range",
                        );
                        return;
                    }
                    if let Some(fall) = guard.max_fall
                        && (f64::from(fall) <= min_l || f64::from(fall) > max_l)
                    {
                        resource.post_error(
                            wp_image_description_creator_params_v1::Error::InvalidLuminance,
                            "max_fall must lie within mastering luminance range",
                        );
                        return;
                    }
                }
                if let Some(reason) = guard.invalid_reason {
                    let obj = data_init.init(
                        image_description,
                        ImageDescriptionData { description: None },
                    );
                    obj.failed(Cause::Unsupported, reason.to_string());
                    return;
                }
                let transfer = guard.transfer.unwrap_or(ColorTransfer::Srgb);
                let primaries = guard.primaries.unwrap_or(Chromaticities::SRGB);
                let mut luminances = guard.luminances.unwrap_or_else(|| {
                    if transfer.is_hdr() {
                        Luminances {
                            min: DEFAULT_HDR_MIN_NITS,
                            max: DEFAULT_HDR_MAX_NITS,
                            reference: DEFAULT_SDR_REFERENCE_NITS,
                        }
                    } else {
                        Luminances::default()
                    }
                });
                if transfer == ColorTransfer::St2084Pq {
                    luminances.max = luminances.min + 10_000.0;
                }
                let id = state.color_mgmt.alloc_id();
                let desc = Arc::new(ColorDescription {
                    id,
                    primaries_named: guard.primaries_named,
                    primaries,
                    transfer,
                    luminances,
                    target_primaries: guard.mastering_primaries,
                    target_luminance: guard.mastering_luminance,
                    max_cll: guard.max_cll,
                    max_fall: guard.max_fall,
                    icc_version_major: None,
                });
                let obj = data_init.init(
                    image_description,
                    ImageDescriptionData {
                        description: Some(desc),
                    },
                );
                obj.ready(id);
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionV1, ImageDescriptionData> for Villain {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpImageDescriptionV1,
        request: wp_image_description_v1::Request,
        data: &ImageDescriptionData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_image_description_v1::Request::GetInformation { information } => {
                let Some(desc) = data.description.as_ref() else {
                    resource.post_error(
                        wp_image_description_v1::Error::NoInformation,
                        "failed image description has no information",
                    );
                    return;
                };
                let info = data_init.init(information, ());
                send_description_info_body(&info, desc);
                // `wp_image_description_info_v1.done` is a destructor event;
                // defer it until after `request()` returns so wayland-backend
                // finishes registering the newly created object's user data.
                let pending = info.clone();
                state.loop_handle.insert_idle(move |_| {
                    if pending.is_alive() {
                        pending.done();
                    }
                });
            }
            wp_image_description_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionInfoV1, ()> for Villain {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WpImageDescriptionInfoV1,
        _request: wayland_protocols::wp::color_management::v1::server::wp_image_description_info_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

fn send_description_info_body(info: &WpImageDescriptionInfoV1, desc: &ColorDescription) {
    let p = desc.primaries;
    info.primaries(
        Chromaticities::to_protocol_i32(p.r[0]),
        Chromaticities::to_protocol_i32(p.r[1]),
        Chromaticities::to_protocol_i32(p.g[0]),
        Chromaticities::to_protocol_i32(p.g[1]),
        Chromaticities::to_protocol_i32(p.b[0]),
        Chromaticities::to_protocol_i32(p.b[1]),
        Chromaticities::to_protocol_i32(p.w[0]),
        Chromaticities::to_protocol_i32(p.w[1]),
    );
    if let Some(named) = desc.primaries_named {
        info.primaries_named(named);
    }
    if let Some(named_tf) = desc.transfer.named() {
        info.tf_named(named_tf);
    } else if let ColorTransfer::Power(exp) = desc.transfer {
        info.tf_power((exp * 10_000.0).round() as u32);
    }
    info.luminances(
        (desc.luminances.min * 10_000.0).round().max(0.0) as u32,
        desc.luminances.max.round().max(1.0) as u32,
        desc.luminances.reference.round().max(1.0) as u32,
    );
    if let Some(tp) = desc.target_primaries {
        info.target_primaries(
            Chromaticities::to_protocol_i32(tp.r[0]),
            Chromaticities::to_protocol_i32(tp.r[1]),
            Chromaticities::to_protocol_i32(tp.g[0]),
            Chromaticities::to_protocol_i32(tp.g[1]),
            Chromaticities::to_protocol_i32(tp.b[0]),
            Chromaticities::to_protocol_i32(tp.b[1]),
            Chromaticities::to_protocol_i32(tp.w[0]),
            Chromaticities::to_protocol_i32(tp.w[1]),
        );
    }
    if let Some((min, max)) = desc.target_luminance {
        info.target_luminance(
            (min * 10_000.0).round().max(0.0) as u32,
            max.round().max(1.0) as u32,
        );
    }
    if let Some(cll) = desc.max_cll {
        info.target_max_cll(cll);
    }
    if let Some(fall) = desc.max_fall {
        info.target_max_fall(fall);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gamut_identity_and_bt2020_roundtrip() {
        let id = gamut_matrix_col_major(Chromaticities::SRGB, Chromaticities::SRGB);
        let expected = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        for (a, b) in id.iter().zip(expected) {
            assert!((a - b).abs() < 1e-4, "{id:?}");
        }
        let s_to_b = gamut_matrix_col_major(Chromaticities::SRGB, Chromaticities::BT2020);
        // White (1,1,1) stays (1,1,1) across D65-anchored gamuts.
        for row in 0..3 {
            let sum = s_to_b[row] + s_to_b[row + 3] + s_to_b[row + 6];
            assert!((sum - 1.0).abs() < 1e-3, "row {row} sum={sum}");
        }
    }

    #[test]
    fn icc_parser_validates_signature_and_cicp() {
        assert!(parse_icc_profile(&[0u8; 32], 1).is_err());

        let mut icc = vec![0u8; 160];
        icc[0..4].copy_from_slice(&(160u32).to_be_bytes());
        icc[8] = 4; // ICC v4
        icc[12..16].copy_from_slice(b"mntr");
        icc[16..20].copy_from_slice(b"RGB ");
        icc[36..40].copy_from_slice(b"acsp");
        icc[128..132].copy_from_slice(&(1u32).to_be_bytes());
        // Tag entry: cICP at offset 144, length 12
        icc[132..136].copy_from_slice(b"cICP");
        icc[136..140].copy_from_slice(&(144u32).to_be_bytes());
        icc[140..144].copy_from_slice(&(12u32).to_be_bytes());
        // cICP payload: BT.2020 (9), PQ (16)
        icc[144..148].copy_from_slice(b"cicp");
        icc[152] = 9;
        icc[153] = 16;

        let parsed = parse_icc_profile(&icc, 42).unwrap();
        assert_eq!(parsed.id, 42);
        assert_eq!(parsed.primaries_named, Some(Primaries::Bt2020));
        assert_eq!(parsed.transfer, ColorTransfer::St2084Pq);
        assert_eq!(parsed.icc_version_major, Some(4));

        // Corrupt signature fails cleanly.
        icc[36..40].copy_from_slice(b"NOPE");
        assert!(parse_icc_profile(&icc, 43).is_err());
    }
}
