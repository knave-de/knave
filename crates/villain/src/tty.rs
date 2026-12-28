//! Direct Linux output: libseat owns access, GBM allocates buffers, DRM scans
//! them out. Connectors detected at startup each get a CRTC and are
//! laid out left to right in connector order; hotplug is not handled yet.
use crate::state::Villain;
use smithay::{
    backend::{
        allocator::{
            Fourcc,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{DrmDevice, DrmDeviceFd, DrmEvent, GbmBufferedSurface, VrrSupport},
        egl::{EGLContext, EGLDisplay},
        input::{
            AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputEvent, KeyState,
            PointerAxisEvent, PointerButtonEvent, PointerMotionEvent, Switch, SwitchState,
            TabletToolEvent, TabletToolTipState, TouchEvent,
        },
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            Bind,
            damage::OutputDamageTracker,
            element::{
                Kind,
                texture::{TextureBuffer, TextureRenderElement},
            },
            gles::{GlesRenderer, GlesTexture},
        },
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev::{all_gpus, primary_gpu},
    },
    input::{
        pointer::{AxisFrame, ButtonEvent},
        tablet::TabletDescriptor,
    },
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        calloop::EventLoop,
        drm::control::{
            Device, ModeFlags, ModeTypeFlags, connector, crtc, dumbbuffer::DumbBuffer, plane,
            property,
        },
        input::Libinput,
        rustix::fs::OFlags,
    },
    utils::{DeviceFd, SERIAL_COUNTER, Transform},
};
use std::{error::Error, path::PathBuf};

type BufferedSurface = GbmBufferedSurface<GbmAllocator<DrmDeviceFd>, ()>;

/// One scanned-out connector. Each CRTC flips independently, so frame state
/// is per output.
struct DrmOutput {
    surface: BufferedSurface,
    connector: connector::Handle,
    output: Output,
    damage: OutputDamageTracker,
    vrr: crate::vrr::VrrState,
    hdr: crate::drm_hdr::DrmHdrState,
    /// A reload or VT resume requested re-checking the configured DRM mode.
    mode_check_pending: bool,
    /// A queued flip has not completed yet.
    pending: bool,
    lock_flip: bool,
    /// Damage arrived while this output could not render.
    dirty: bool,
    is_internal: bool,
    lid_powered_down: bool,
    runtime_powered_down: bool,
}

impl DrmOutput {
    fn reset(&mut self) {
        self.pending = false;
        self.lock_flip = false;
        self.lid_powered_down = false;
        self.runtime_powered_down = false;
        self.surface.reset_buffers();
    }
}

struct MirrorFrame {
    logical_size: smithay::utils::Size<i32, smithay::utils::Logical>,
    physical_size: smithay::utils::Size<i32, smithay::utils::Physical>,
    buffer: TextureBuffer<GlesTexture>,
    has_lock_content: bool,
}

pub struct Tty {
    // Display resources drop before the event loop's libseat notifier.
    // Index 0 sits at the layout origin.
    outputs: Vec<DrmOutput>,
    pub renderer: GlesRenderer,
    drm: DrmDevice,
    active: bool,
    powered_down: bool,
    pub session: LibSeatSession,
    mirror_cache: Option<MirrorFrame>,
    input_devices: Vec<smithay::reexports::input::Device>,
}

impl Drop for Tty {
    fn drop(&mut self) {
        if self.active {
            for entry in &mut self.outputs {
                if entry.hdr.active {
                    entry.hdr.restore_sdr(&self.drm, entry.connector);
                }
            }
        }
    }
}

impl Tty {
    pub(crate) fn output_hdr_active(&self, output_name: &str) -> bool {
        self.outputs
            .iter()
            .find(|entry| entry.output.name() == output_name)
            .is_some_and(|entry| entry.hdr.active)
    }

    pub(crate) fn sync_all_hdr(&mut self, rules: &[knave_config::DisplayConfig]) -> bool {
        let mut changed = false;
        for entry in &mut self.outputs {
            let name = entry.output.name();
            let enable = crate::color_management::resolve_hdr_enabled(rules, &name);
            if entry.hdr.sync(&self.drm, entry.connector, &name, enable) {
                entry.dirty = true;
                changed = true;
            }
        }
        changed
    }

    pub(crate) fn clear_mirror_cache(&mut self) {
        self.mirror_cache = None;
    }

    pub(crate) fn refresh_damage(&mut self) {
        self.mirror_cache = None;
        for output in &mut self.outputs {
            output.damage = OutputDamageTracker::from_output(&output.output);
            output.dirty = true;
        }
    }

    /// Switch an output's DRM mode at runtime for `zwlr_output_management_v1`.
    pub(crate) fn set_runtime_mode(&mut self, output_name: &str, mode: Mode) -> bool {
        let Some(drm_out) = self
            .outputs
            .iter_mut()
            .find(|entry| entry.output.name() == output_name)
        else {
            return false;
        };
        let Ok(info) = self.drm.get_connector(drm_out.connector, false) else {
            return false;
        };
        let Some(target_mode) = info.modes().iter().copied().find(|candidate| {
            i32::from(candidate.size().0) == mode.size.w
                && i32::from(candidate.size().1) == mode.size.h
                && mode_refresh_mhz(candidate) as i32 == mode.refresh
        }) else {
            return false;
        };
        if target_mode == drm_out.surface.pending_mode() {
            return true;
        }
        if let Err(error) = drm_out.surface.use_mode(target_mode) {
            tracing::warn!(output = %output_name, %error, "could not apply runtime DRM mode");
            return false;
        }
        drm_out
            .output
            .change_current_state(Some(mode), None, None, None);
        drm_out.damage = OutputDamageTracker::from_output(&drm_out.output);
        drm_out.vrr.reset_notifications();
        drm_out.dirty = true;
        self.mirror_cache = None;
        true
    }

    pub(crate) fn query_gamma(
        &self,
        output_name: &str,
    ) -> Option<(u32, Option<crate::gamma_control::GammaRamp>)> {
        let drm_out = self
            .outputs
            .iter()
            .find(|entry| entry.output.name() == output_name)?;
        let crtc = drm_out.surface.crtc();
        let info = self.drm.get_crtc(crtc).ok()?;
        let size = info.gamma_length();
        if size == 0 {
            return None;
        }
        let mut r = vec![0u16; size as usize];
        let mut g = vec![0u16; size as usize];
        let mut b = vec![0u16; size as usize];
        let original = self
            .drm
            .get_gamma(crtc, &mut r, &mut g, &mut b)
            .ok()
            .map(|()| (r, g, b));
        Some((size, original))
    }

    pub(crate) fn set_gamma(
        &mut self,
        output_name: &str,
        red: &[u16],
        green: &[u16],
        blue: &[u16],
    ) -> bool {
        let Some(drm_out) = self
            .outputs
            .iter()
            .find(|entry| entry.output.name() == output_name)
        else {
            return false;
        };
        let crtc = drm_out.surface.crtc();
        if let Err(error) = self.drm.set_gamma(crtc, red, green, blue) {
            tracing::warn!(output = %output_name, ?crtc, %error, "could not set CRTC gamma ramp");
            return false;
        }
        true
    }

    pub(crate) fn reset_vrr_state(&mut self) {
        for output in &mut self.outputs {
            output.vrr.reset_notifications();
            output.mode_check_pending = true;
        }
    }

    pub(crate) fn update_keyboard_leds(&mut self, leds: smithay::reexports::input::Led) {
        for device in &mut self.input_devices {
            if device.has_capability(smithay::reexports::input::DeviceCapability::Keyboard) {
                device.led_update(leds);
            }
        }
    }

    /// Apply configured per-output scale, transform, and layout/position.
    /// Returns the primary output's logical size.
    pub(crate) fn set_layout(
        &mut self,
        default_scale: f64,
        config: &knave_config::OutputConfig,
        space: &mut smithay::desktop::Space<smithay::desktop::Window>,
    ) -> Option<smithay::utils::Size<i32, smithay::utils::Logical>> {
        self.mirror_cache = None;
        layout_outputs(&mut self.outputs, default_scale, config, space)
    }

    fn apply_configured_mode(
        &mut self,
        index: usize,
        default_scale: f64,
        config: &knave_config::OutputConfig,
        space: &mut smithay::desktop::Space<smithay::desktop::Window>,
    ) -> Option<smithay::utils::Size<i32, smithay::utils::Logical>> {
        let (connector, output_name) = {
            let drm_out = &self.outputs[index];
            (drm_out.connector, drm_out.output.name())
        };
        let info = match self.drm.get_connector(connector, false) {
            Ok(info) => info,
            Err(error) => {
                tracing::warn!(output = %output_name, %error, "could not query connector modes");
                return None;
            }
        };
        let requested = resolve_output_mode(&config.display, &output_name);
        let target_mode = select_connector_mode(info.modes(), requested, &output_name)?;
        let drm_out = &mut self.outputs[index];
        if target_mode == drm_out.surface.pending_mode() {
            return None;
        }
        if let Err(error) = drm_out.surface.use_mode(target_mode) {
            tracing::warn!(
                output = %output_name,
                mode = ?target_mode.size(),
                refresh_mhz = mode_refresh_mhz(&target_mode),
                %error,
                "could not switch output mode"
            );
            return None;
        }
        let wl_mode = Mode {
            size: (
                i32::from(target_mode.size().0),
                i32::from(target_mode.size().1),
            )
                .into(),
            refresh: mode_refresh_mhz(&target_mode) as i32,
        };
        drm_out
            .output
            .change_current_state(Some(wl_mode), None, None, None);
        drm_out.damage = OutputDamageTracker::from_output(&drm_out.output);
        drm_out.vrr.reset_notifications();
        drm_out.dirty = true;
        tracing::info!(
            output = %output_name,
            mode = ?target_mode.size(),
            refresh_mhz = wl_mode.refresh,
            "updated output mode"
        );
        self.mirror_cache = None;
        layout_outputs(&mut self.outputs, default_scale, config, space)
    }
}

fn layout_outputs(
    outputs: &mut [DrmOutput],
    default_scale: f64,
    config: &knave_config::OutputConfig,
    space: &mut smithay::desktop::Space<smithay::desktop::Window>,
) -> Option<smithay::utils::Size<i32, smithay::utils::Logical>> {
    let specs: Vec<_> = outputs
        .iter()
        .filter_map(|drm| {
            let mode = drm.output.current_mode()?;
            Some((drm.output.name(), mode.size))
        })
        .collect();
    let spec_refs: Vec<_> = specs
        .iter()
        .map(|(name, size)| (name.as_str(), *size))
        .collect();
    let placements =
        crate::output_pair::compute_output_placements(&spec_refs, default_scale, config);
    let mut primary = None;
    for (drm, placement) in outputs
        .iter_mut()
        .filter(|drm| drm.output.current_mode().is_some())
        .zip(placements)
    {
        drm.output.change_current_state(
            None,
            Some(crate::output_pair::smithay_transform(placement.transform)),
            Some(Scale::Fractional(placement.scale)),
            Some(placement.location),
        );
        space.map_output(&drm.output, placement.location);
        drm.damage = OutputDamageTracker::from_output(&drm.output);
        drm.dirty = true;
        primary.get_or_insert(placement.logical_size);
    }
    primary
}

fn plane_crtc(
    surface: &smithay::backend::drm::DrmSurface,
    plane: plane::Handle,
) -> Option<Option<crtc::Handle>> {
    let props = surface.get_properties(plane).ok()?;
    let (ids, vals) = props.as_props_and_values();
    for (&prop, &val) in ids.iter().zip(vals.iter()) {
        let info = surface.get_property(prop).ok()?;
        if info.name().to_str().ok() == Some("CRTC_ID") {
            return match info.value_type().convert_value(val) {
                property::Value::CRTC(bound) => Some(bound),
                _ => None,
            };
        }
    }
    None
}

fn should_clear_cursor_plane(
    bound_crtc: Option<Option<crtc::Handle>>,
    surface_crtc: crtc::Handle,
) -> bool {
    match bound_crtc {
        Some(Some(bound)) => bound == surface_crtc,
        Some(None) => false,
        None => true,
    }
}

/// Disable any hardware cursor plane on this output's CRTC so a stale cursor
/// from a display manager, VT switch, or virtual GPU does not appear alongside
/// Villain's software cursor.
fn clear_cursor_planes(surface: &smithay::backend::drm::DrmSurface) {
    let crtc = surface.crtc();
    if surface.is_legacy() {
        #[allow(deprecated)]
        if let Err(error) = surface.set_cursor(crtc, Option::<&DumbBuffer>::None) {
            tracing::warn!(?crtc, %error, "could not clear legacy DRM cursor");
        }
        return;
    }
    for plane in &surface.planes().cursor {
        if !should_clear_cursor_plane(plane_crtc(surface, plane.handle), crtc) {
            continue;
        }
        if let Err(error) = surface.clear_plane(plane.handle) {
            tracing::warn!(?crtc, plane = ?plane.handle, %error, "could not clear DRM cursor plane");
        }
    }
}

struct Selected {
    surface: smithay::backend::drm::DrmSurface,
    mode: smithay::reexports::drm::control::Mode,
    connector: connector::Info,
}

/// Claim a distinct CRTC for each of the first connected connectors.
fn select_outputs(
    drm: &mut DrmDevice,
    rules: &[knave_config::DisplayConfig],
) -> Result<Vec<Selected>, Box<dyn Error>> {
    let resources = drm.resource_handles()?;
    let mut selected: Vec<Selected> = Vec::new();
    let mut claimed: Vec<crtc::Handle> = Vec::new();
    'connectors: for handle in resources.connectors() {
        let info = drm.get_connector(*handle, true)?;
        if info.state() != connector::State::Connected {
            continue;
        }
        let output_name = connector_output_name(info.interface(), info.interface_id());
        let requested = resolve_output_mode(rules, &output_name);
        let Some(mode) = select_connector_mode(info.modes(), requested, &output_name) else {
            continue;
        };
        let encoders = info.encoders().to_vec();
        for encoder in encoders {
            let encoder = drm.get_encoder(encoder)?;
            for crtc in resources.filter_crtcs(encoder.possible_crtcs()) {
                if claimed.contains(&crtc) {
                    continue;
                }
                match drm.create_surface(crtc, mode, &[*handle]) {
                    Ok(surface) => {
                        claimed.push(crtc);
                        selected.push(Selected {
                            surface,
                            mode,
                            connector: info,
                        });
                        continue 'connectors;
                    }
                    Err(error) => {
                        tracing::debug!(?crtc, %error, "CRTC unusable for connector");
                    }
                }
            }
        }
        tracing::warn!(
            connector = ?info.interface(),
            "connected display has no free usable CRTC; leaving it dark"
        );
    }
    Ok(selected)
}

fn connector_output_name(interface: connector::Interface, interface_id: u32) -> String {
    format!("{}-{}", interface.as_str(), interface_id)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ModeCandidate {
    width: u16,
    height: u16,
    refresh_mhz: u32,
    preferred: bool,
}

fn refresh_mhz_from_timings(
    clock_khz: u32,
    htotal: u16,
    vtotal: u16,
    vscan: u16,
    flags: ModeFlags,
    fallback_vrefresh: u32,
) -> u32 {
    let mut num = u64::from(clock_khz).saturating_mul(1_000_000);
    let mut denom = u64::from(htotal).saturating_mul(u64::from(vtotal));
    if flags.contains(ModeFlags::INTERLACE) {
        num = num.saturating_mul(2);
    }
    if flags.contains(ModeFlags::DBLSCAN) {
        denom = denom.saturating_mul(2);
    }
    if vscan > 1 {
        denom = denom.saturating_mul(u64::from(vscan));
    }
    if num > 0 && denom > 0 {
        let mhz = (num + denom / 2) / denom;
        if let Ok(mhz) = u32::try_from(mhz)
            && mhz > 0
        {
            return mhz;
        }
    }
    fallback_vrefresh.saturating_mul(1000)
}

fn mode_refresh_mhz(mode: &smithay::reexports::drm::control::Mode) -> u32 {
    let (_, _, htotal) = mode.hsync();
    let (_, _, vtotal) = mode.vsync();
    refresh_mhz_from_timings(
        mode.clock(),
        htotal,
        vtotal,
        mode.vscan(),
        mode.flags(),
        mode.vrefresh(),
    )
}

fn resolve_output_mode(
    rules: &[knave_config::DisplayConfig],
    output_name: &str,
) -> Option<knave_config::ParsedOutputMode> {
    let mut selected = None;
    for rule in rules {
        if crate::input_devices::matches(&rule.name, output_name)
            && let Some(raw) = rule.mode.as_deref()
        {
            match knave_config::parse_output_mode(raw) {
                Ok(parsed) => selected = Some(parsed),
                Err(error) => {
                    tracing::warn!(output = %output_name, mode = %raw, %error, "ignoring invalid output mode rule");
                }
            }
        }
    }
    selected
}

/// Choose the index of the best matching mode for `requested`, or the default
/// preferred/first mode when `requested` is `None`.
fn select_mode_index(
    candidates: &[ModeCandidate],
    requested: Option<knave_config::ParsedOutputMode>,
) -> Option<usize> {
    let Some(spec) = requested else {
        return candidates
            .iter()
            .position(|mode| mode.preferred)
            .or_else(|| (!candidates.is_empty()).then_some(0));
    };
    let matching = candidates
        .iter()
        .enumerate()
        .filter(|(_, mode)| mode.width == spec.width && mode.height == spec.height);
    if let Some(target_mhz) = spec.refresh_mhz {
        // Allow ±1 Hz tolerance so nominal rates like @144 match 143.98 Hz modes.
        matching
            .filter(|(_, mode)| mode.refresh_mhz.abs_diff(target_mhz) <= 1_000)
            .min_by_key(|(_, mode)| (mode.refresh_mhz.abs_diff(target_mhz), !mode.preferred))
            .map(|(index, _)| index)
    } else {
        matching
            .max_by_key(|(_, mode)| (mode.preferred, mode.refresh_mhz))
            .map(|(index, _)| index)
    }
}

fn select_connector_mode(
    modes: &[smithay::reexports::drm::control::Mode],
    requested: Option<knave_config::ParsedOutputMode>,
    output_name: &str,
) -> Option<smithay::reexports::drm::control::Mode> {
    let candidates: Vec<_> = modes
        .iter()
        .map(|mode| {
            let (width, height) = mode.size();
            ModeCandidate {
                width,
                height,
                refresh_mhz: mode_refresh_mhz(mode),
                preferred: mode.mode_type().contains(ModeTypeFlags::PREFERRED),
            }
        })
        .collect();
    if let Some(index) = select_mode_index(&candidates, requested) {
        return Some(modes[index]);
    }
    if let Some(spec) = requested {
        tracing::warn!(
            output = %output_name,
            width = spec.width,
            height = spec.height,
            refresh_mhz = ?spec.refresh_mhz,
            "requested output mode is unavailable; falling back to default mode"
        );
    }
    select_mode_index(&candidates, None).map(|index| modes[index])
}

fn crtc_vrr_property(
    drm: &DrmDevice,
    crtc: crtc::Handle,
) -> Option<(smithay::reexports::drm::control::property::Handle, u64)> {
    let props = drm.get_properties(crtc).ok()?;
    let (ids, vals) = props.as_props_and_values();
    for (&id, &val) in ids.iter().zip(vals.iter()) {
        if let Ok(info) = drm.get_property(id)
            && info.name().to_str() == Ok("VRR_ENABLED")
        {
            return Some((id, val));
        }
    }
    None
}

/// Work around Smithay's `State::current_state` breaking after reading `ACTIVE`
/// before `VRR_ENABLED`. When the kernel has `VRR_ENABLED = 1` while Smithay's
/// cache reads `false`, prime `current.vrr = true` and `pending.vrr = false`
/// using test-only commits so the next frame does an `ALLOW_MODESET` commit
/// instead of a rejected `page_flip`.
fn resync_vrr_cache(
    drm: &DrmDevice,
    surface: &BufferedSurface,
    crtc: crtc::Handle,
    output_name: &str,
) {
    let kernel_vrr = crtc_vrr_property(drm, crtc).is_some_and(|(_, value)| value != 0);
    if kernel_vrr && !surface.vrr_enabled() {
        if let Err(error) = surface.use_vrr(true).and_then(|()| surface.use_vrr(false)) {
            tracing::warn!(output = %output_name, ?crtc, %error, "could not resync VRR state");
        } else {
            tracing::debug!(output = %output_name, ?crtc, "resynced cached VRR state with kernel");
        }
    }
}

fn query_vrr_support(
    surface: &BufferedSurface,
    connector: connector::Handle,
    output_name: &str,
) -> VrrSupport {
    match surface.vrr_supported(connector) {
        Ok(support) => {
            tracing::info!(output = %output_name, ?support, "queried output VRR support");
            support
        }
        Err(error) => {
            tracing::warn!(output = %output_name, %error, "could not query output VRR support");
            VrrSupport::NotSupported
        }
    }
}

pub(crate) fn device_for_seat(seat: &str) -> std::io::Result<Option<PathBuf>> {
    if let Some(path) = std::env::var_os("VILLAIN_DRM_DEVICE") {
        return Ok(Some(path.into()));
    }
    match primary_gpu(seat)? {
        Some(path) => Ok(Some(path)),
        None => Ok(all_gpus(seat)?.into_iter().next()),
    }
}

pub fn init(
    event_loop: &mut EventLoop<Villain>,
    state: &mut Villain,
) -> Result<(), Box<dyn Error>> {
    tracing::info!("acquiring Linux seat for direct TTY backend");
    let (mut session, notifier) = LibSeatSession::new().map_err(|error| format!("Cannot acquire Linux seat: {error}. Run from a logged-in local TTY with logind or seatd available."))?;
    let seat = session.seat();
    if !session.is_active() {
        return Err("Linux seat is not active; run from the active local TTY".into());
    }
    tracing::info!("Linux seat acquired and active");
    tracing::info!("selecting DRM device for direct TTY backend");
    let path = device_for_seat(&seat)?.ok_or("No DRM GPU found on this seat")?;
    tracing::info!(gpu = %path.display(), "opening DRM device through Linux seat");
    let fd = session.open(&path, OFlags::RDWR | OFlags::CLOEXEC | OFlags::NONBLOCK)?;
    let fd = DrmDeviceFd::new(DeviceFd::from(fd));
    let device_id = fd.dev_id()?;
    tracing::info!(gpu = %path.display(), "initializing DRM device and querying connectors");
    let (mut drm, drm_notifier) = DrmDevice::new(fd.clone(), false)?;
    let selected = select_outputs(&mut drm, &state.config.output.display)?;
    if selected.is_empty() {
        return Err(
            "No connected display with a usable CRTC; connect a monitor before starting".into(),
        );
    }
    for output in &selected {
        tracing::info!(
            gpu = %path.display(),
            connector = ?output.connector.interface(),
            crtc = ?output.surface.crtc(),
            mode = ?output.mode.size(),
            "selected direct display mode"
        );
    }
    tracing::info!(gpu = %path.display(), "initializing GBM device");
    let gbm = GbmDevice::new(fd)?;
    // EGL retains the cloned GBM native display. All rendering stays on the
    // event-loop thread, which owns the context for its complete lifetime.
    tracing::info!(gpu = %path.display(), "initializing EGL display and context");
    let egl = unsafe { EGLDisplay::new(gbm.clone())? };
    let context = EGLContext::new(&egl)?;
    tracing::info!(gpu = %path.display(), "initializing GLES renderer");
    let mut renderer = unsafe { GlesRenderer::new(context)? };
    crate::render::release_shader_compiler(&mut renderer);
    // Advertise GPU-buffer import to EGL clients such as Kitty.
    use smithay::{backend::renderer::ImportDma, wayland::dmabuf::DmabufFeedbackBuilder};
    let feedback = DmabufFeedbackBuilder::new(device_id, renderer.dmabuf_formats()).build()?;
    state
        .dmabuf_state
        .create_global_with_default_feedback::<Villain>(&state.display_handle, &feedback);
    let syncobj_fd = drm.device_fd().clone();
    if smithay::wayland::drm_syncobj::supports_syncobj_eventfd(&syncobj_fd) {
        tracing::info!("advertising wp_linux_drm_syncobj_v1 explicit sync");
        state.drm_syncobj_state = Some(smithay::wayland::drm_syncobj::DrmSyncobjState::new::<
            Villain,
        >(&state.display_handle, syncobj_fd));
    } else {
        tracing::debug!("DRM device lacks syncobj_eventfd; not advertising linux-drm-syncobj-v1");
    }
    let formats = renderer
        .egl_context()
        .dmabuf_render_formats()
        .iter()
        .copied()
        .collect::<Vec<_>>();
    let allocator = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT);
    let default_scale = state.config.output_scale;
    let output_config = state.config.output.clone();
    let specs: Vec<_> = selected
        .iter()
        .map(|s| {
            (
                connector_output_name(s.connector.interface(), s.connector.interface_id()),
                smithay::utils::Size::<i32, smithay::utils::Physical>::from((
                    i32::from(s.mode.size().0),
                    i32::from(s.mode.size().1),
                )),
            )
        })
        .collect();
    let spec_refs: Vec<_> = specs
        .iter()
        .map(|(name, size)| (name.as_str(), *size))
        .collect();
    let placements =
        crate::output_pair::compute_output_placements(&spec_refs, default_scale, &output_config);
    let mut outputs = Vec::with_capacity(selected.len());
    for (
        (
            Selected {
                surface,
                mode,
                connector,
            },
            (output_name, size),
        ),
        placement,
    ) in selected.into_iter().zip(specs).zip(placements)
    {
        tracing::info!(gpu = %path.display(), crtc = ?surface.crtc(), "allocating direct display buffers");
        let crtc = surface.crtc();
        let surface = match GbmBufferedSurface::new(
            surface,
            allocator.clone(),
            &[Fourcc::Argb8888, Fourcc::Abgr8888],
            formats.iter().copied(),
        ) {
            Ok(surface) => surface,
            Err(error) if !outputs.is_empty() => {
                // An extra display must not prevent the first one from starting.
                tracing::warn!(?crtc, %error, "could not allocate buffers; leaving display dark");
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        clear_cursor_planes(surface.surface());
        let connector_handle = connector.handle();
        let is_internal = crate::tablet_touch::is_internal_connector(connector.interface());
        let vrr_support = query_vrr_support(&surface, connector_handle, &output_name);
        resync_vrr_cache(&drm, &surface, crtc, &output_name);
        if is_internal {
            state.mark_internal_output(output_name.clone());
        }
        let output = Output::new(
            output_name,
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Villain".into(),
                model: "DRM/KMS".into(),
                serial_number: String::new(),
            },
        );
        output.create_global::<Villain>(&state.display_handle);
        let wl_mode = Mode {
            size,
            refresh: mode_refresh_mhz(&mode) as i32,
        };
        output.change_current_state(
            Some(wl_mode),
            Some(crate::output_pair::smithay_transform(placement.transform)),
            Some(Scale::Fractional(placement.scale)),
            Some(placement.location),
        );
        output.set_preferred(wl_mode);
        state.space.map_output(&output, placement.location);
        let damage = OutputDamageTracker::from_output(&output);
        let mut hdr = crate::drm_hdr::DrmHdrState::probe(&drm, connector_handle);
        let want_hdr =
            crate::color_management::resolve_hdr_enabled(&output_config.display, &output.name());
        if want_hdr {
            hdr.sync(&drm, connector_handle, &output.name(), true);
        }
        outputs.push(DrmOutput {
            surface,
            connector: connector_handle,
            output,
            damage,
            vrr: crate::vrr::VrrState::new(vrr_support),
            hdr,
            mode_check_pending: false,
            pending: false,
            lock_flip: false,
            dirty: true,
            is_internal,
            lid_powered_down: false,
            runtime_powered_down: false,
        });
    }
    let primary = &outputs[0].output;
    let primary_mode = primary.current_mode().ok_or("primary output has no mode")?;
    let primary_scale = primary.current_scale().fractional_scale();
    let primary_transformed = primary
        .current_transform()
        .transform_size(primary_mode.size);
    state.output_size = crate::render::output_logical_size(primary_transformed, primary_scale);
    let primary_origin = state
        .space
        .output_geometry(primary)
        .map(|g| g.loc)
        .unwrap_or_default();
    state.pointer_location = (
        f64::from(primary_origin.x) + f64::from(state.output_size.w) / 2.0,
        f64::from(primary_origin.y) + f64::from(state.output_size.h) / 2.0,
    )
        .into();
    if outputs.len() > 1 {
        let mut layout = crate::output_layout::OutputLayout::from_outputs(
            outputs.iter().map(|entry| entry.output.clone()).collect(),
        )
        .with_workspace_config(&state.config)?;
        if !state.config.output.mirror {
            state.active_workspace = layout.initial_workspace();
        }
        layout.set_mirror(state.config.output.mirror, state.active_workspace);
        state.output_layout = Some(layout);
        state.trim_dynamic_workspaces();
    }
    let size = primary_mode.size;
    let output_count = outputs.len();
    state.tty = Some(Tty {
        outputs,
        renderer,
        drm,
        active: true,
        powered_down: false,
        session: session.clone(),
        mirror_cache: None,
        input_devices: Vec::new(),
    });

    let mut input =
        Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.into());
    tracing::info!("assigning libinput to the active Linux seat");
    input
        .udev_assign_seat(&seat)
        .map_err(|_| "libinput could not assign the seat")?;
    event_loop.handle().insert_source(
        LibinputInputBackend::new(input.clone()),
        |event, _, state| process_input(event, state),
    )?;
    event_loop
        .handle()
        .insert_source(drm_notifier, |event, _, state| {
            if let Some(tty) = state.tty.as_mut() {
                match event {
                    DrmEvent::VBlank(crtc) => {
                        // A dirty output renders from the loop's post-dispatch hook.
                        let Some(output) = tty
                            .outputs
                            .iter_mut()
                            .find(|output| output.surface.crtc() == crtc)
                        else {
                            return;
                        };
                        if let Err(error) = output.surface.frame_submitted() {
                            tracing::error!(?crtc, %error, "page flip completion failed");
                        } else if output.lock_flip {
                            state.session_lock.presented(&output.output);
                            state.ipc_server.poll_lock_waiters();
                        }
                        output.lock_flip = false;
                        output.pending = false;
                    }
                    DrmEvent::Error(error) => {
                        // Revoking DRM master during a VT switch can invalidate
                        // an outstanding page flip. This is recoverable. The
                        // error names no CRTC, so every output restarts.
                        tracing::warn!(%error, "DRM event failed; scheduling a fresh frame");
                        for output in &mut tty.outputs {
                            output.reset();
                            output.vrr.reset_notifications();
                        }
                        state.request_repaint();
                    }
                }
            }
        })?;
    event_loop
        .handle()
        .insert_source(notifier, move |event, _, state| match event {
            SessionEvent::PauseSession => {
                state.cancel_swipe(0);
                state.cancel_workspace_motion();
                state.cancel_touch();
                state.cancel_tablet_tools();
                input.suspend();
                state.release_pointer_buttons();
                let keyboard = state.keyboard.clone();
                for code in keyboard.pressed_keys() {
                    keyboard.input::<(), _>(
                        state,
                        code,
                        KeyState::Released,
                        SERIAL_COUNTER.next_serial(),
                        smithay::backend::input::InputTime::now(),
                        |_, _, _| smithay::input::keyboard::FilterResult::Forward,
                    );
                }
                state.suppressed_keys.clear();
                state.pending_modifier = None;
                state.host_focused = false;
                state.refresh_pointer(0);
                if let Some(tty) = state.tty.as_mut() {
                    tty.active = false;
                    tty.clear_mirror_cache();
                    tty.drm.pause();
                    for output in &mut tty.outputs {
                        // A VT switch can prevent delivery of the last flip event.
                        // Retire only a frame Villain actually submitted.
                        if output.pending
                            && let Err(error) = output.surface.frame_submitted()
                        {
                            tracing::debug!(%error, "could not retire paused DRM frame");
                        }
                        output.reset();
                    }
                }
                tracing::info!("TTY session paused");
            }
            SessionEvent::ActivateSession => {
                if let Err(error) = input.resume() {
                    // Smithay's reference backend keeps the recovered display
                    // alive even if an input device fails to resume.
                    tracing::warn!(?error, "input resume failed");
                }
                crate::state::Villain::sync_keyboard_leds(state);
                let tty = state.tty.as_mut().unwrap();
                // Preserve connector state. Resetting every connector here
                // invalidates the existing DRM surface during VT handoff.
                if let Err(error) = tty.drm.activate(false) {
                    tracing::error!(%error, "DRM resume failed; waiting for another activation");
                    return;
                }
                for output in &mut tty.outputs {
                    output.reset();
                    // Reload Smithay's cached CRTC state after handoff so a
                    // VRR_ENABLED reset during VT switch cannot leave current
                    // and pending out of sync and trigger page_flip EINVALs.
                    if let Err(error) = output.surface.surface().reset_state() {
                        tracing::debug!(
                            output = %output.output.name(),
                            ?error,
                            "could not refresh DRM surface state on resume"
                        );
                    }
                    resync_vrr_cache(
                        &tty.drm,
                        &output.surface,
                        output.surface.crtc(),
                        &output.output.name(),
                    );
                    output.vrr.set_support(query_vrr_support(
                        &output.surface,
                        output.connector,
                        &output.output.name(),
                    ));
                    output.mode_check_pending = true;
                    output.damage = OutputDamageTracker::from_output(&output.output);
                    clear_cursor_planes(output.surface.surface());
                }
                tty.active = true;
                state.host_focused = true;
                state.activity();
                state.refresh_pointer_surface(0);
                state.restore_active_workspace_focus();
                state.request_repaint();
                tracing::info!("TTY session resumed");
            }
        })?;
    tracing::info!("DRM, renderer, and input sources registered");
    tracing::info!(gpu = %path.display(), ?size, outputs = output_count, "TTY backend ready; Ctrl+Alt+F1–F12 switches VT");
    Ok(())
}

impl Tty {
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Render output `index` into its next buffer and queue a flip if damaged.
    fn render(&mut self, index: usize, state: &mut Villain) -> Result<(), Box<dyn Error>> {
        if state.outputs_mirrored() {
            return self.render_mirrored(index, state);
        }
        let drm = &mut self.outputs[index];
        let desired_vrr = state.desired_vrr(&drm.output);
        let mut force_full_damage = false;
        if drm.vrr.should_sync(desired_vrr, drm.surface.vrr_enabled()) {
            match drm.surface.use_vrr(desired_vrr) {
                Ok(()) => {
                    drm.vrr.record_success(desired_vrr);
                    // Force a commit/page flip so non-modeset VRR_ENABLED changes
                    // reach KMS even when no window pixels changed this frame.
                    force_full_damage = true;
                    tracing::info!(
                        output = %drm.output.name(),
                        crtc = ?drm.surface.crtc(),
                        enabled = desired_vrr,
                        support = ?drm.vrr.support(),
                        "updated output VRR state"
                    );
                }
                Err(error) => {
                    drm.vrr.record_failure(desired_vrr);
                    tracing::warn!(
                        output = %drm.output.name(),
                        crtc = ?drm.surface.crtc(),
                        desired = desired_vrr,
                        %error,
                        "could not update output VRR state"
                    );
                }
            }
        }
        let (mut buffer, age) = drm.surface.next_buffer()?;
        let mut framebuffer = self.renderer.bind(&mut buffer)?;
        let now = state.start_time.elapsed();
        let scale = state.output_scale_for(&drm.output);
        let paired = state.outputs_extended();
        let (origin, size) = match state.space.output_geometry(&drm.output) {
            Some(geometry) if paired => (geometry.loc.to_f64(), geometry.size),
            _ => (Default::default(), state.output_size),
        };
        let cursor_elements = state.cursor.render_elements(
            &mut self.renderer,
            state.pointer_location - origin,
            now,
            scale,
        );
        let mut has_lock_content = false;
        let elements = if state.session_lock.active {
            let els = state
                .session_lock
                .elements(&mut self.renderer, &drm.output, (0, 0), scale);
            has_lock_content = !els.is_empty();
            els
        } else if paired {
            crate::overview_render::output_elements(
                state,
                &mut self.renderer,
                &drm.output,
                cursor_elements,
            )?
        } else {
            crate::overview_render::elements(state, &mut self.renderer, cursor_elements)?
        };
        // One more frame deletes this frame's retired textures once it has flipped.
        if state.appearance_renderer.retired_pending() {
            state.request_repaint();
        }
        let output_ref = drm.output.clone();
        let output_name = drm.output.name();
        let hdr_active = drm.hdr.active;
        let elements = state.apply_color_management(
            &mut self.renderer,
            &output_ref,
            hdr_active,
            size,
            scale,
            elements,
        )?;
        let elements = if state.gamma_control.is_active(&output_name) {
            elements
        } else {
            state
                .night_light
                .apply(index, &mut self.renderer, size, scale, elements)?
        };
        let drm = &mut self.outputs[index];
        let result = drm.damage.render_output(
            &mut self.renderer,
            &mut framebuffer,
            if state.session_lock.active || force_full_damage {
                0
            } else {
                usize::from(age)
            },
            &elements,
            [0.0, 0.0, 0.0, 1.0],
        )?;
        let sync = result.sync.clone();
        let damage = result.damage.cloned();
        drop(framebuffer);
        if let Some(damage) = damage {
            drm.surface.queue_buffer(Some(sync), Some(damage), ())?;
            drm.pending = true;
            drm.lock_flip = state.session_lock.active && has_lock_content;
        }
        state.schedule_frame_callbacks(&drm.output);
        Ok(())
    }

    fn render_mirrored(&mut self, index: usize, state: &mut Villain) -> Result<(), Box<dyn Error>> {
        let primary_output = self.outputs[0].output.clone();
        let primary_scale = state.output_scale_for(&primary_output);
        let primary_origin = state
            .space
            .output_geometry(&primary_output)
            .map(|g| g.loc.to_f64())
            .unwrap_or_default();
        let primary_size = state.output_size;
        let primary_phys = primary_size.to_physical_precise_round(primary_scale);
        if index == 0 || self.mirror_cache.is_none() {
            let now = state.start_time.elapsed();
            let mut has_lock_content = false;
            let texture = if state.session_lock.active {
                let elements = state.session_lock.elements(
                    &mut self.renderer,
                    &primary_output,
                    (0, 0),
                    primary_scale,
                );
                has_lock_content = !elements.is_empty();
                crate::appearance::render::render_night_texture(
                    &mut self.renderer,
                    primary_phys,
                    primary_scale,
                    &elements,
                )?
            } else {
                let cursor_elements = state.cursor.render_elements(
                    &mut self.renderer,
                    state.pointer_location - primary_origin,
                    now,
                    primary_scale,
                );
                let elements =
                    crate::overview_render::elements(state, &mut self.renderer, cursor_elements)?;
                if state.appearance_renderer.retired_pending() {
                    state.request_repaint();
                }
                let primary_hdr_active = self.outputs[0].hdr.active;
                let elements = state.apply_color_management(
                    &mut self.renderer,
                    &primary_output,
                    primary_hdr_active,
                    primary_size,
                    primary_scale,
                    elements,
                )?;
                let elements = if state.gamma_control.is_active(&primary_output.name()) {
                    elements
                } else {
                    state.night_light.apply(
                        0,
                        &mut self.renderer,
                        primary_size,
                        primary_scale,
                        elements,
                    )?
                };
                crate::appearance::render::render_night_texture(
                    &mut self.renderer,
                    primary_phys,
                    primary_scale,
                    &elements,
                )?
            };
            let tex_buffer =
                TextureBuffer::from_texture(&self.renderer, texture, 1, Transform::Normal, None);
            self.mirror_cache = Some(MirrorFrame {
                logical_size: primary_size,
                physical_size: primary_phys,
                buffer: tex_buffer,
                has_lock_content,
            });
            if index == 0 {
                for output in self.outputs.iter_mut().skip(1) {
                    output.dirty = true;
                }
            }
        }
        let cached = self.mirror_cache.as_ref().unwrap();
        let src = smithay::utils::Rectangle::from_size(
            (
                f64::from(cached.physical_size.w),
                f64::from(cached.physical_size.h),
            )
                .into(),
        );
        let drm = &mut self.outputs[index];
        let target_scale = drm.output.current_scale().fractional_scale();
        let target_size = drm
            .output
            .current_mode()
            .map(|mode| {
                let rotated = drm.output.current_transform().transform_size(mode.size);
                crate::render::output_logical_size(rotated, target_scale)
            })
            .unwrap_or(cached.logical_size);
        let fit = if index == 0 {
            smithay::utils::Rectangle::from_size(cached.logical_size)
        } else {
            crate::output_layout::mirror_fit(
                cached.logical_size,
                smithay::utils::Rectangle::from_size(target_size),
            )
        };
        let element = TextureRenderElement::from_texture_buffer(
            (f64::from(fit.loc.x), f64::from(fit.loc.y)),
            &cached.buffer,
            Some(1.0),
            Some(src),
            Some(fit.size),
            Kind::Unspecified,
        );
        let (mut buffer, _age) = drm.surface.next_buffer()?;
        let mut framebuffer = self.renderer.bind(&mut buffer)?;
        let result = drm.damage.render_output(
            &mut self.renderer,
            &mut framebuffer,
            0,
            &[element],
            [0.0, 0.0, 0.0, 1.0],
        )?;
        let sync = result.sync.clone();
        let damage = result.damage.cloned();
        drop(framebuffer);
        if let Some(damage) = damage {
            drm.surface.queue_buffer(Some(sync), Some(damage), ())?;
            drm.pending = true;
            drm.lock_flip = state.session_lock.active && cached.has_lock_content;
        }
        if index == 0 {
            state.schedule_frame_callbacks(&primary_output);
        } else {
            state.schedule_frame_callbacks(&drm.output);
        }
        Ok(())
    }
}

impl Villain {
    pub(crate) fn sync_keyboard_leds(&mut self) {
        let leds = smithay::reexports::input::Led::from(self.keyboard.led_state());
        if let Some(tty) = self.tty.as_mut() {
            tty.update_keyboard_leds(leds);
        }
    }
}

/// Render every output with damage whose CRTC has no flip in flight. Outputs
/// still waiting for a flip keep their damage until their own vblank.
pub fn render_if_needed(state: &mut Villain) {
    let Some(mut tty) = state.tty.take() else {
        return;
    };
    if !tty.active {
        state.tty = Some(tty);
        return;
    }
    if state.idle.power_off && state.session_lock.confirmed {
        // Drain queued flips before disabling any CRTC. A new frame re-enables it.
        if !tty.outputs.iter().any(|o| o.pending) && !tty.powered_down {
            for output in &mut tty.outputs {
                if let Err(error) = output.surface.surface().clear() {
                    tracing::warn!(%error, "could not disable scanout");
                    state.arm_idle();
                    break;
                }
                output.reset();
                output.damage = OutputDamageTracker::from_output(&output.output);
            }
            tty.powered_down = state.idle.power_off;
        }
        state.tty = Some(tty);
        return;
    }
    if std::mem::take(&mut tty.powered_down) {
        state.request_repaint();
    }
    if std::mem::take(&mut state.repaint_needed) {
        for output in &mut tty.outputs {
            output.dirty = true;
        }
    }
    let mut rendered = false;
    let mut mode_resized = None;
    for index in 0..tty.outputs.len() {
        let should_check_mode = {
            let output = &mut tty.outputs[index];
            if output.is_internal && state.input_ext.lid_closed {
                if output.lid_powered_down {
                    if state.session_lock.active {
                        state.session_lock.presented(&output.output);
                        state.ipc_server.poll_lock_waiters();
                    }
                    continue;
                }
                if (!state.session_lock.active || state.session_lock.confirmed) && !output.pending {
                    if let Err(error) = output.surface.surface().clear() {
                        tracing::warn!(%error, "could not disable internal scanout on lid close");
                    } else {
                        output.reset();
                        output.damage = OutputDamageTracker::from_output(&output.output);
                        output.lid_powered_down = true;
                        output.dirty = false;
                    }
                    continue;
                }
                if output.pending {
                    continue;
                }
            } else if output.lid_powered_down {
                output.lid_powered_down = false;
                output.dirty = true;
            }
            if state.output_power.is_powered_off(&output.output.name()) {
                if output.runtime_powered_down {
                    continue;
                }
                if (!state.session_lock.active || state.session_lock.confirmed) && !output.pending {
                    if let Err(error) = output.surface.surface().clear() {
                        tracing::warn!(%error, "could not disable output scanout for DPMS off");
                    } else {
                        output.reset();
                        output.damage = OutputDamageTracker::from_output(&output.output);
                        output.runtime_powered_down = true;
                        output.dirty = false;
                    }
                }
                continue;
            } else if output.runtime_powered_down {
                output.runtime_powered_down = false;
                output.dirty = true;
            }
            if output.mode_check_pending && !output.pending {
                output.mode_check_pending = false;
                true
            } else {
                false
            }
        };
        if should_check_mode
            && let Some(primary_size) = tty.apply_configured_mode(
                index,
                state.config.output_scale,
                &state.config.output,
                &mut state.space,
            )
        {
            mode_resized = Some(primary_size);
        }
        let output = &mut tty.outputs[index];
        let desired_vrr = state.desired_vrr(&output.output);
        if output.vrr.take_unsupported_warning(desired_vrr) {
            tracing::warn!(
                output = %output.output.name(),
                crtc = ?output.surface.crtc(),
                "VRR requested for output, but hardware/driver reports it is not supported"
            );
        }
        if output
            .vrr
            .should_sync(desired_vrr, output.surface.vrr_enabled())
        {
            output.dirty = true;
        }
        if !output.dirty || output.pending {
            continue;
        }
        output.dirty = false;
        rendered = true;
        if let Err(error) = tty.render(index, state) {
            // The first frame after regaining DRM master can race the kernel
            // handoff. Keep the damage pending for the next real event.
            state.cancel_swipe(0);
            state.cancel_workspace_motion();
            let output = &mut tty.outputs[index];
            tracing::warn!(crtc = ?output.surface.crtc(), %error, "DRM render failed; resetting buffers");
            output.reset();
            output.dirty = true;
        }
    }
    state.tty = Some(tty);
    if let Some(size) = mode_resized {
        state.output_size = size;
        state.pointer_location = state.clamp_to_outputs(state.pointer_location);
        state.relayout_active_workspace();
        crate::screenshot::cancel(state, true);
        state.overview_panes.clear();
        state.pending_overview_panes = None;
        state.request_repaint();
    }
    if rendered {
        let delay = state
            .cursor
            .next_animation_delay(state.start_time.elapsed());
        state.schedule_cursor_frame(delay);
    }
}

fn process_input(event: InputEvent<LibinputInputBackend>, state: &mut Villain) {
    let suppress_activity = matches!(
        &event,
        InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. }
    ) || matches!(
        &event,
        InputEvent::SwitchToggle { event }
            if smithay::backend::input::SwitchToggleEvent::switch(event) == Some(Switch::Lid)
                && smithay::backend::input::SwitchToggleEvent::state(event) == SwitchState::On
    );
    if !suppress_activity {
        state.activity();
    }
    match event {
        InputEvent::DeviceAdded { mut device } => {
            configure_input_device(&mut device, state.config.input, &state.config.devices);
            if device.has_capability(smithay::reexports::input::DeviceCapability::Keyboard) {
                device.led_update(smithay::reexports::input::Led::from(
                    state.keyboard.led_state(),
                ));
            }
            if device.has_capability(smithay::reexports::input::DeviceCapability::Touch) {
                state.ensure_touch();
            }
            if device.has_capability(smithay::reexports::input::DeviceCapability::TabletTool) {
                state.add_tablet_device(&TabletDescriptor::from(&device));
            }
            if let Some(tty) = state.tty.as_mut() {
                tty.input_devices.push(device);
            }
        }
        InputEvent::DeviceRemoved { device } => {
            state.release_pointer_buttons();
            state.screenshot.clear_gesture_streams();
            state.swipe_device_removed(&smithay::backend::input::Device::id(&device));
            if let Some(tty) = state.tty.as_mut() {
                tty.input_devices.retain(|candidate| candidate != &device);
            }
            if device.has_capability(smithay::reexports::input::DeviceCapability::Touch) {
                let has_touch = state.tty.as_ref().is_some_and(|tty| {
                    tty.input_devices.iter().any(|candidate| {
                        candidate.has_capability(smithay::reexports::input::DeviceCapability::Touch)
                    })
                });
                state.sync_touch_capability(has_touch);
            }
            if device.has_capability(smithay::reexports::input::DeviceCapability::TabletTool) {
                state.remove_tablet_device(&TabletDescriptor::from(&device));
            }
        }
        InputEvent::Keyboard { event } => crate::keybinds::handle_keyboard_event(state, event),
        InputEvent::SwitchToggle { event } => {
            if let Some(switch) = smithay::backend::input::SwitchToggleEvent::switch(&event) {
                let switch_state = smithay::backend::input::SwitchToggleEvent::state(&event);
                state.handle_switch_toggle(switch, switch_state);
            }
        }
        _ if state.session_lock.active => {}
        InputEvent::PointerMotion { event } => {
            state.handle_relative_pointer_motion(smithay::input::pointer::RelativeMotionEvent {
                delta: event.delta(),
                delta_unaccel: event.delta_unaccel(),
                time: event.time(),
            });
        }
        InputEvent::PointerMotionAbsolute { event } => {
            let layout = state.pointer_layout_size();
            let location = state.clamp_to_outputs(
                (event.x_transformed(layout.w), event.y_transformed(layout.h)).into(),
            );
            state.handle_absolute_pointer_motion(location, event.time());
        }
        InputEvent::PointerButton { event } => {
            if crate::screenshot::pointer_button(
                state,
                event.button_code(),
                event.state() == ButtonState::Pressed,
                event.time().millis(),
            ) {
                return;
            }
            if event.state() == ButtonState::Pressed {
                state.focus_output_at_pointer();
            }
            if state.handle_compositor_button(
                event.button_code(),
                event.state(),
                event.time().millis(),
            ) {
                return;
            }
            state.refresh_pointer_and_focus(event.time().millis());
            let pointer = state.pointer.clone();
            pointer.button(
                state,
                &ButtonEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: event.time(),
                    button: event.button_code(),
                    state: event.state(),
                },
            );
            pointer.frame(state);
            state.update_interaction_cursor();
        }
        InputEvent::PointerAxis { event } => {
            state.finish_workspace_motion();
            if state.screenshot.intercepting_pointer() {
                return;
            }
            let mut frame = AxisFrame::new(event.time()).source(event.source());
            for axis in [Axis::Horizontal, Axis::Vertical] {
                let amount = event
                    .amount(axis)
                    .unwrap_or_else(|| event.amount_v120(axis).unwrap_or(0.0) * 15.0 / 120.0);
                frame = frame
                    .value(axis, amount)
                    .relative_direction(axis, event.relative_direction(axis));
                if let Some(steps) = event.amount_v120(axis) {
                    frame = frame.v120(axis, steps as i32);
                }
                if event.source() == AxisSource::Finger && event.amount(axis) == Some(0.0) {
                    frame = frame.stop(axis);
                }
            }
            let pointer = state.pointer.clone();
            pointer.axis(state, frame);
            pointer.frame(state);
        }
        InputEvent::GestureSwipeBegin { event } => {
            use smithay::backend::input::{Device, GestureBeginEvent};
            state.swipe_begin(event.device().id(), event.fingers(), event.time().millis());
        }
        InputEvent::GestureSwipeUpdate { event } => {
            use smithay::backend::input::{Device, GestureSwipeUpdateEvent};
            state.swipe_update(
                &event.device().id(),
                event.delta_x() / state.config.output_scale,
                event.delta_y() / state.config.output_scale,
                event.time().millis(),
            );
        }
        InputEvent::GestureSwipeEnd { event } => {
            use smithay::backend::input::{Device, GestureEndEvent};
            state.swipe_end(
                &event.device().id(),
                event.cancelled(),
                event.time().millis(),
            );
        }
        InputEvent::GesturePinchBegin { event } => {
            if !state.screenshot.begin_pinch_gesture() {
                return;
            }
            use smithay::backend::input::GestureBeginEvent;
            state.pointer.clone().gesture_pinch_begin(
                state,
                &smithay::input::pointer::GesturePinchBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: event.time(),
                    fingers: event.fingers(),
                },
            );
        }
        InputEvent::GesturePinchUpdate { event } => {
            if !state.screenshot.update_pinch_gesture() {
                return;
            }
            use smithay::backend::input::GesturePinchUpdateEvent;
            state.pointer.clone().gesture_pinch_update(
                state,
                &smithay::input::pointer::GesturePinchUpdateEvent {
                    time: event.time(),
                    delta: (
                        event.delta_x() / state.config.output_scale,
                        event.delta_y() / state.config.output_scale,
                    )
                        .into(),
                    scale: event.scale(),
                    rotation: event.rotation(),
                },
            );
        }
        InputEvent::GesturePinchEnd { event } => {
            if !state.screenshot.end_pinch_gesture() {
                return;
            }
            use smithay::backend::input::GestureEndEvent;
            state.pointer.clone().gesture_pinch_end(
                state,
                &smithay::input::pointer::GesturePinchEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: event.time(),
                    cancelled: event.cancelled(),
                },
            );
        }
        InputEvent::GestureHoldBegin { event } => {
            if !state.screenshot.begin_hold_gesture() {
                return;
            }
            use smithay::backend::input::GestureBeginEvent;
            state.pointer.clone().gesture_hold_begin(
                state,
                &smithay::input::pointer::GestureHoldBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: event.time(),
                    fingers: event.fingers(),
                },
            );
        }
        InputEvent::GestureHoldEnd { event } => {
            if !state.screenshot.end_hold_gesture() {
                return;
            }
            use smithay::backend::input::GestureEndEvent;
            state.pointer.clone().gesture_hold_end(
                state,
                &smithay::input::pointer::GestureHoldEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: event.time(),
                    cancelled: event.cancelled(),
                },
            );
        }
        InputEvent::TouchDown { event } => {
            let location =
                state.map_absolute_input(|w| event.x_transformed(w), |h| event.y_transformed(h));
            state.handle_touch_down(event.slot(), location, event.time());
        }
        InputEvent::TouchMotion { event } => {
            let location =
                state.map_absolute_input(|w| event.x_transformed(w), |h| event.y_transformed(h));
            state.handle_touch_motion(event.slot(), location, event.time());
        }
        InputEvent::TouchUp { event } => {
            state.handle_touch_up(event.slot(), event.time());
        }
        InputEvent::TouchCancel { .. } => {
            state.handle_touch_cancel();
        }
        InputEvent::TouchFrame { .. } => {
            state.handle_touch_frame();
        }
        InputEvent::TabletToolProximity { event } => {
            let tablet_desc = TabletDescriptor::from(&event.device());
            let tool_desc = event.tool();
            let location =
                state.map_absolute_input(|w| event.x_transformed(w), |h| event.y_transformed(h));
            let axis = crate::tablet_touch::extract_tablet_axis_frame(&event, true);
            let proximity_state = smithay::backend::input::TabletToolProximityEvent::state(&event);
            state.handle_tablet_proximity(
                &tablet_desc,
                &tool_desc,
                proximity_state,
                location,
                axis,
                event.time(),
            );
        }
        InputEvent::TabletToolAxis { event } => {
            let tablet_desc = TabletDescriptor::from(&event.device());
            let tool_desc = event.tool();
            let location =
                state.map_absolute_input(|w| event.x_transformed(w), |h| event.y_transformed(h));
            let axis = crate::tablet_touch::extract_tablet_axis_frame(&event, true);
            state.handle_tablet_axis(&tablet_desc, &tool_desc, location, axis, event.time());
        }
        InputEvent::TabletToolTip { event } => {
            let tablet_desc = TabletDescriptor::from(&event.device());
            let tool_desc = event.tool();
            let location =
                state.map_absolute_input(|w| event.x_transformed(w), |h| event.y_transformed(h));
            let tip_state = smithay::backend::input::TabletToolTipEvent::tip_state(&event);
            let include_pressure = tip_state == TabletToolTipState::Down;
            let axis = crate::tablet_touch::extract_tablet_axis_frame(&event, include_pressure);
            state.handle_tablet_tip(
                &tablet_desc,
                &tool_desc,
                tip_state,
                location,
                axis,
                event.time(),
            );
        }
        InputEvent::TabletToolButton { event } => {
            let tablet_desc = TabletDescriptor::from(&event.device());
            let tool_desc = event.tool();
            let location =
                state.map_absolute_input(|w| event.x_transformed(w), |h| event.y_transformed(h));
            let button_state = smithay::backend::input::TabletToolButtonEvent::button_state(&event);
            state.handle_tablet_button(
                &tablet_desc,
                &tool_desc,
                event.button(),
                button_state,
                location,
                event.time(),
            );
        }
        _ => {}
    }
}

impl smithay::wayland::virtual_pointer::VirtualPointerHandler for Villain {
    fn process_virtual_pointer_event(
        &mut self,
        event: InputEvent<smithay::wayland::virtual_pointer::VirtualPointerBackend>,
    ) {
        if self.session_lock.active
            || !self
                .virtual_pointer_allowed
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        use smithay::backend::input::{AbsolutePositionEvent, Event, PointerButtonEvent};
        match event {
            InputEvent::PointerMotion { event } => {
                self.handle_relative_pointer_motion(smithay::input::pointer::RelativeMotionEvent {
                    delta: event.delta(),
                    delta_unaccel: event.delta_unaccel(),
                    time: event.time(),
                });
            }
            InputEvent::PointerMotionAbsolute { event } => {
                let location = self.virtual_pointer_position(
                    event.device().output().as_ref(),
                    event.x(),
                    event.y(),
                );
                self.handle_absolute_pointer_motion(location, event.time());
            }
            InputEvent::PointerButton { event } => {
                let time = event.time().millis();
                let button = event.button_code();
                let button_state = event.state();
                if crate::screenshot::pointer_button(
                    self,
                    button,
                    button_state == ButtonState::Pressed,
                    time,
                ) {
                    return;
                }
                if button_state == ButtonState::Pressed {
                    self.focus_output_at_pointer();
                }
                if self.handle_compositor_button(button, button_state, time) {
                    return;
                }
                self.refresh_pointer_and_focus(time);
                let pointer = self.pointer.clone();
                pointer.button(
                    self,
                    &ButtonEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time: smithay::backend::input::InputTime::from_millis(time),
                        button,
                        state: button_state,
                    },
                );
                pointer.frame(self);
                self.update_interaction_cursor();
            }
            InputEvent::PointerAxis { event } => {
                use smithay::backend::input::{Axis, AxisSource, PointerAxisEvent};
                self.finish_workspace_motion();
                if self.screenshot.intercepting_pointer() {
                    return;
                }
                let mut frame = AxisFrame::new(event.time()).source(event.source());
                for axis in [Axis::Horizontal, Axis::Vertical] {
                    let amount = event
                        .amount(axis)
                        .unwrap_or_else(|| event.amount_v120(axis).unwrap_or(0.0) * 15.0 / 120.0);
                    frame = frame
                        .value(axis, amount)
                        .relative_direction(axis, event.relative_direction(axis));
                    if let Some(steps) = event.amount_v120(axis) {
                        frame = frame.v120(axis, steps as i32);
                    }
                    if event.source() == AxisSource::Finger && event.amount(axis) == Some(0.0) {
                        frame = frame.stop(axis);
                    }
                }
                let pointer = self.pointer.clone();
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. } => {}
            _ => {}
        }
    }
}

impl smithay::wayland::virtual_keyboard::VirtualKeyboardHandler for Villain {
    fn process_virtual_keyboard_event(
        &mut self,
        event: InputEvent<smithay::wayland::virtual_keyboard::VirtualKeyboardBackend>,
    ) {
        if self.session_lock.active {
            return;
        } // Removal still runs while disabled so an active keymap is restored.
        if !matches!(event, InputEvent::DeviceRemoved { .. })
            && !self
                .virtual_keyboard_allowed
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        crate::virtual_keyboard::process_event(self, event);
    }
}

fn configure_input_device(
    device: &mut smithay::reexports::input::Device,
    global: crate::config::InputConfig,
    rules: &[knave_config::CompositorDeviceConfig],
) {
    if device.config_tap_finger_count() > 0
        && let Err(error) = device.config_tap_set_enabled(global.tap_to_click)
    {
        tracing::warn!(
                    device = %device.name(),
            ?error,
            "could not configure tap-to-click"
        );
    }
    let natural_scroll = crate::input_devices::natural_scroll_default(
        crate::input_devices::is_touchpad(device),
        global,
    );
    if device.config_scroll_has_natural_scroll()
        && let Err(error) = device.config_scroll_set_natural_scroll_enabled(natural_scroll)
    {
        tracing::warn!(
                    device = %device.name(),
            ?error,
            "could not configure natural scrolling"
        );
    }
    // Device rules layer over the global policy in file order; later matches win.
    let name = device.name().into_owned();
    crate::input_devices::set_enabled(device, crate::input_devices::resolved_enabled(rules, &name));
    for rule in rules {
        if crate::input_devices::matches(&rule.name, &name) {
            crate::input_devices::apply(device, rule);
        }
    }
}

impl Villain {
    /// Apply configured device settings and virtual-keyboard client policy.
    pub fn apply_input_config(&mut self) {
        let global = self.config.input;
        let rules = self.config.devices.clone();
        let was_allowed = self.virtual_keyboard_allowed.swap(
            global.allow_virtual_keyboard,
            std::sync::atomic::Ordering::Relaxed,
        );
        if was_allowed != global.allow_virtual_keyboard {
            if global.allow_virtual_keyboard {
                self.display_handle
                    .remove_global::<Self>(self.virtual_keyboard_manager_state.global());
                let policy = std::sync::Arc::clone(&self.virtual_keyboard_allowed);
                self.virtual_keyboard_manager_state =
                    smithay::wayland::virtual_keyboard::VirtualKeyboardManagerState::new::<Self, _>(
                        &self.display_handle,
                        move |_| policy.load(std::sync::atomic::Ordering::Relaxed),
                    );
            } else {
                self.display_handle
                    .disable_global::<Self>(self.virtual_keyboard_manager_state.global());
            }
        }
        let was_pointer_allowed = self.virtual_pointer_allowed.swap(
            global.allow_virtual_pointer,
            std::sync::atomic::Ordering::Relaxed,
        );
        if was_pointer_allowed != global.allow_virtual_pointer {
            if global.allow_virtual_pointer {
                self.display_handle
                    .remove_global::<Self>(self.virtual_pointer_manager_state.global());
                let policy = std::sync::Arc::clone(&self.virtual_pointer_allowed);
                self.virtual_pointer_manager_state =
                    smithay::wayland::virtual_pointer::VirtualPointerManagerState::new::<Self, _>(
                        &self.display_handle,
                        move |_| policy.load(std::sync::atomic::Ordering::Relaxed),
                    );
            } else {
                self.display_handle
                    .disable_global::<Self>(self.virtual_pointer_manager_state.global());
            }
        }
        if let Some(tty) = self.tty.as_mut() {
            for device in &mut tty.input_devices {
                configure_input_device(device, global, &rules);
            }
        }
    }

    /// Snapshot the libinput devices for the desktop `devices` query.
    pub fn device_info(&self) -> Vec<knave_desktop_api::DeviceSummary> {
        use smithay::reexports::input::{DeviceCapability, SendEventsMode};

        const CAPABILITIES: [(DeviceCapability, &str); 7] = [
            (DeviceCapability::Keyboard, "keyboard"),
            (DeviceCapability::Pointer, "pointer"),
            (DeviceCapability::Touch, "touch"),
            (DeviceCapability::TabletTool, "tablet-tool"),
            (DeviceCapability::TabletPad, "tablet-pad"),
            (DeviceCapability::Gesture, "gesture"),
            (DeviceCapability::Switch, "switch"),
        ];

        let Some(tty) = self.tty.as_ref() else {
            // The nested Winit backend has no libinput seat.
            return Vec::new();
        };
        tty.input_devices
            .iter()
            .map(|device| knave_desktop_api::DeviceSummary {
                name: device.name().into_owned(),
                enabled: !device
                    .config_send_events_mode()
                    .contains(SendEventsMode::DISABLED),
                capabilities: CAPABILITIES
                    .iter()
                    .filter(|(capability, _)| device.has_capability(*capability))
                    .map(|(_, label)| (*label).to_owned())
                    .collect(),
                matched_rule: self.config.devices.iter().rposition(|rule| {
                    crate::input_devices::matches(&rule.name, device.name().as_ref())
                }),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clears_only_bound_matching_or_unknown_cursor_planes() {
        let crtc = crtc::Handle::from(std::num::NonZeroU32::new(10).unwrap());
        let other = crtc::Handle::from(std::num::NonZeroU32::new(20).unwrap());

        assert!(should_clear_cursor_plane(Some(Some(crtc)), crtc));
        assert!(!should_clear_cursor_plane(Some(Some(other)), crtc));
        assert!(!should_clear_cursor_plane(Some(None), crtc));
        assert!(should_clear_cursor_plane(None, crtc));
    }

    #[test]
    fn connector_output_names_use_standard_drm_prefixes() {
        assert_eq!(
            connector_output_name(connector::Interface::EmbeddedDisplayPort, 1),
            "eDP-1"
        );
        assert_eq!(
            connector_output_name(connector::Interface::DisplayPort, 2),
            "DP-2"
        );
        assert_eq!(
            connector_output_name(connector::Interface::HDMIA, 1),
            "HDMI-A-1"
        );
        assert_eq!(
            connector_output_name(connector::Interface::HDMIB, 3),
            "HDMI-B-3"
        );
    }
    #[test]
    fn mode_selection_preserves_default_and_matches_resolution_and_refresh() {
        let modes = [
            ModeCandidate {
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                preferred: false,
            },
            ModeCandidate {
                width: 1920,
                height: 1080,
                refresh_mhz: 143_980,
                preferred: false,
            },
            ModeCandidate {
                width: 2560,
                height: 1440,
                refresh_mhz: 59_950,
                preferred: true,
            },
            ModeCandidate {
                width: 2560,
                height: 1440,
                refresh_mhz: 165_000,
                preferred: false,
            },
            ModeCandidate {
                width: 1920,
                height: 1080,
                refresh_mhz: 59_940,
                preferred: false,
            },
        ];

        // Default always selects preferred mode (or first if none preferred).
        assert_eq!(select_mode_index(&modes, None), Some(2));
        assert_eq!(select_mode_index(&modes[..2], None), Some(0));
        assert_eq!(select_mode_index(&[], None), None);

        // Resolution only: picks highest refresh when none of that size is preferred.
        let req_1080 = knave_config::parse_output_mode("1920x1080").unwrap();
        assert_eq!(select_mode_index(&modes, Some(req_1080)), Some(1));

        // Resolution only: picks preferred mode when one of that size is preferred.
        let req_1440 = knave_config::parse_output_mode("2560x1440").unwrap();
        assert_eq!(select_mode_index(&modes, Some(req_1440)), Some(2));

        // Resolution + nominal refresh matches 143.98 Hz within ±1 Hz tolerance.
        let req_144 = knave_config::parse_output_mode("1920x1080@144").unwrap();
        assert_eq!(select_mode_index(&modes, Some(req_144)), Some(1));

        // Closer refresh rate wins between 59.94 and 60.00 Hz.
        let req_5994 = knave_config::parse_output_mode("1920x1080@59.94").unwrap();
        assert_eq!(select_mode_index(&modes, Some(req_5994)), Some(4));
        let req_60 = knave_config::parse_output_mode("1920x1080@60").unwrap();
        assert_eq!(select_mode_index(&modes, Some(req_60)), Some(0));

        // Unavailable mode returns None so caller logs and falls back to default.
        let req_missing = knave_config::parse_output_mode("3840x2160@120").unwrap();
        assert_eq!(select_mode_index(&modes, Some(req_missing)), None);
        let req_bad_hz = knave_config::parse_output_mode("1920x1080@240").unwrap();
        assert_eq!(select_mode_index(&modes, Some(req_bad_hz)), None);
    }

    #[test]
    fn mode_rules_layer_independently_of_vrr() {
        let rules = [
            knave_config::DisplayConfig {
                name: "DP-*".into(),
                mode: Some("2560x1440@165".into()),
                vrr: Some(knave_config::VrrMode::On),
                hdr: None,
                sdr_brightness: None,
                color_management: None,
                transform: None,
                scale: None,
                position: None,
                workspaces: None,
            },
            knave_config::DisplayConfig {
                name: "DP-1".into(),
                mode: None,
                vrr: Some(knave_config::VrrMode::Fullscreen),
                hdr: None,
                sdr_brightness: None,
                color_management: None,
                transform: None,
                scale: None,
                position: None,
                workspaces: None,
            },
        ];
        assert_eq!(
            resolve_output_mode(&rules, "DP-1"),
            Some(knave_config::ParsedOutputMode {
                width: 2560,
                height: 1440,
                refresh_mhz: Some(165_000),
            })
        );
        assert_eq!(resolve_output_mode(&rules, "eDP-1"), None);
    }

    #[test]
    fn mode_refresh_mhz_uses_drm_timings() {
        assert_eq!(
            refresh_mhz_from_timings(148_352, 2200, 1125, 0, ModeFlags::empty(), 60),
            59_940
        );
        // Interlaced doubles refresh; doublescan and vscan divide it.
        assert_eq!(
            refresh_mhz_from_timings(74_250, 2200, 1125, 0, ModeFlags::INTERLACE, 30),
            60_000
        );
        assert_eq!(
            refresh_mhz_from_timings(148_500, 2200, 1125, 0, ModeFlags::DBLSCAN, 60),
            30_000
        );
        assert_eq!(
            refresh_mhz_from_timings(148_500, 2200, 1125, 2, ModeFlags::empty(), 60),
            30_000
        );
        // Missing timing metadata falls back to integer vrefresh * 1000.
        assert_eq!(
            refresh_mhz_from_timings(0, 0, 0, 0, ModeFlags::empty(), 144),
            144_000
        );
    }
}
