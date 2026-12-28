//! DRM/KMS HDR static metadata, colorspace, and max-bpc signaling.
//!
//! Encodes CTA-861.3 Type 1 HDR static metadata matching Linux's UAPI
//! `struct hdr_output_metadata` and manages connector property lifetimes so
//! property blobs are destroyed cleanly when HDR is toggled off or dropped.

use smithay::{
    backend::drm::DrmDevice,
    reexports::drm::control::{Device, connector, property},
};

use crate::color_management::{Chromaticities, DEFAULT_HDR_MAX_NITS, DEFAULT_HDR_MIN_NITS};

/// Linux DRM `HDMI_EOTF_*` values used in `hdr_metadata_infoframe`.
#[allow(dead_code)]
pub(crate) const EOTF_SDR: u8 = 0;
pub(crate) const EOTF_SMPTE_ST2084_PQ: u8 = 2;
#[allow(dead_code)]
pub(crate) const EOTF_HLG: u8 = 3;

/// Kernel `struct hdr_metadata_infoframe` (CTA-861.3 static metadata Type 1).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct HdrMetadataInfoframe {
    pub eotf: u8,
    pub metadata_type: u8,
    pub display_primaries: [[u16; 2]; 3],
    pub white_point: [u16; 2],
    pub max_display_mastering_luminance: u16,
    pub min_display_mastering_luminance: u16,
    pub max_cll: u16,
    pub max_fall: u16,
}

/// Kernel `struct hdr_output_metadata`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct HdrOutputMetadata {
    pub metadata_type: u32,
    pub infoframe: HdrMetadataInfoframe,
}

impl HdrOutputMetadata {
    /// Encode a BT.2020 HDR10 (SMPTE ST 2084 PQ) metadata blob.
    pub(crate) fn bt2020_pq(
        primaries: Chromaticities,
        min_nits: f64,
        max_nits: f64,
        max_cll: u16,
        max_fall: u16,
    ) -> Self {
        let to_50000 = |v: f64| (v.clamp(0.0, 1.0) * 50_000.0).round() as u16;
        Self {
            metadata_type: 0, // HDMI_STATIC_METADATA_TYPE1
            infoframe: HdrMetadataInfoframe {
                eotf: EOTF_SMPTE_ST2084_PQ,
                metadata_type: 0,
                display_primaries: [
                    [to_50000(primaries.r[0]), to_50000(primaries.r[1])],
                    [to_50000(primaries.g[0]), to_50000(primaries.g[1])],
                    [to_50000(primaries.b[0]), to_50000(primaries.b[1])],
                ],
                white_point: [to_50000(primaries.w[0]), to_50000(primaries.w[1])],
                max_display_mastering_luminance: max_nits.round().clamp(1.0, 65535.0) as u16,
                min_display_mastering_luminance: (min_nits * 10_000.0).round().clamp(0.0, 65535.0)
                    as u16,
                max_cll,
                max_fall,
            },
        }
    }
}

/// Discovered HDR connector properties and current active blob handle.
#[derive(Clone, Debug, Default)]
pub(crate) struct DrmHdrState {
    hdr_metadata_prop: Option<property::Handle>,
    colorspace_prop: Option<property::Handle>,
    colorspace_default: Option<u64>,
    colorspace_bt2020: Option<u64>,
    max_bpc_prop: Option<property::Handle>,
    max_bpc_original: Option<u64>,
    edid_supports_hdr10: bool,
    active_blob: Option<u64>,
    pub(crate) active: bool,
}

/// Returns `true` when a raw EDID contains a CTA-861 extension block with an
/// HDR Static Metadata Data Block (extended tag `0x06`) advertising SMPTE ST 2084 PQ.
pub(crate) fn edid_supports_hdr10_pq(edid: &[u8]) -> bool {
    if edid.len() < 128 {
        return false;
    }
    let ext_count = usize::from(edid[126]);
    for i in 1..=ext_count {
        let Some(block) = edid.get(i * 128..(i + 1) * 128) else {
            break;
        };
        // CTA-861 extension tag.
        if block[0] != 0x02 {
            continue;
        }
        let dtd_start = usize::from(block[2]).min(127);
        let mut pos = 4;
        while pos < dtd_start {
            let header = block[pos];
            let tag = (header >> 5) & 0x07;
            let len = usize::from(header & 0x1f);
            let next = pos + 1 + len;
            if next > dtd_start || next > block.len() {
                break;
            }
            // Extended tag 0x06 = HDR Static Metadata Data Block (CTA-861-G).
            if tag == 7 && len >= 2 && block[pos + 1] == 0x06 {
                let supported_eotf = block[pos + 2];
                // Bit 2 = SMPTE ST 2084 (PQ).
                if (supported_eotf & 0x04) != 0 {
                    return true;
                }
            }
            pos = next;
        }
    }
    false
}

impl DrmHdrState {
    /// Inspect DRM connector properties and EDID to determine HDR10 support.
    pub(crate) fn probe(drm: &DrmDevice, connector: connector::Handle) -> Self {
        let mut state = Self::default();
        let Ok(props) = drm.get_properties(connector) else {
            return state;
        };
        for (&handle, &raw_value) in props.iter() {
            let Ok(info) = drm.get_property(handle) else {
                continue;
            };
            let name = info.name().to_string_lossy();
            match name.as_ref() {
                "EDID" => {
                    if let Ok(blob) = drm.get_property_blob(raw_value) {
                        state.edid_supports_hdr10 = edid_supports_hdr10_pq(&blob);
                    }
                }
                "HDR_OUTPUT_METADATA" => {
                    state.hdr_metadata_prop = Some(handle);
                }
                "Colorspace" => {
                    state.colorspace_prop = Some(handle);
                    if let property::ValueType::Enum(values) = info.value_type() {
                        for item in values.values().1 {
                            match item.name().to_string_lossy().as_ref() {
                                "Default" => state.colorspace_default = Some(item.value()),
                                "BT2020_RGB" => state.colorspace_bt2020 = Some(item.value()),
                                _ => {}
                            }
                        }
                    }
                }
                "max bpc" => {
                    state.max_bpc_prop = Some(handle);
                    state.max_bpc_original = Some(raw_value);
                }
                _ => {}
            }
        }
        state
    }

    pub(crate) fn supported(&self) -> bool {
        self.edid_supports_hdr10
            && self.hdr_metadata_prop.is_some()
            && self.colorspace_prop.is_some()
            && self.colorspace_bt2020.is_some()
    }

    /// Enable or disable HDR10 metadata on `connector`.
    /// Returns `true` if the active HDR state changed.
    pub(crate) fn sync(
        &mut self,
        drm: &DrmDevice,
        connector: connector::Handle,
        output_name: &str,
        enable: bool,
    ) -> bool {
        if enable == self.active {
            return false;
        }
        if enable && !self.supported() {
            if !self.edid_supports_hdr10 {
                tracing::warn!(
                    output = %output_name,
                    "HDR requested but connector EDID does not advertise HDR10 (SMPTE ST 2084 PQ) support; keeping SDR"
                );
            } else {
                tracing::warn!(
                    output = %output_name,
                    "HDR requested but connector lacks HDR_OUTPUT_METADATA or BT2020_RGB Colorspace"
                );
            }
            return false;
        }
        if enable {
            let meta = HdrOutputMetadata::bt2020_pq(
                Chromaticities::BT2020,
                DEFAULT_HDR_MIN_NITS,
                DEFAULT_HDR_MAX_NITS,
                DEFAULT_HDR_MAX_NITS as u16,
                400,
            );
            let blob = match drm.create_property_blob(&meta) {
                Ok(property::Value::Blob(id)) => id,
                Ok(_) => return false,
                Err(error) => {
                    tracing::warn!(output = %output_name, %error, "could not create HDR metadata blob");
                    return false;
                }
            };
            if let Some(prop) = self.max_bpc_prop {
                let _ = drm.set_property(connector, prop, 10);
            }
            if let (Some(prop), Some(bt2020)) = (self.colorspace_prop, self.colorspace_bt2020)
                && let Err(error) = drm.set_property(connector, prop, bt2020)
            {
                tracing::warn!(output = %output_name, %error, "could not set BT2020_RGB colorspace");
                let _ = drm.destroy_property_blob(blob);
                return false;
            }
            if let Some(prop) = self.hdr_metadata_prop
                && let Err(error) = drm.set_property(connector, prop, blob)
            {
                tracing::warn!(output = %output_name, %error, "could not set HDR_OUTPUT_METADATA");
                let _ = drm.destroy_property_blob(blob);
                if let (Some(cs_prop), Some(default_cs)) =
                    (self.colorspace_prop, self.colorspace_default)
                {
                    let _ = drm.set_property(connector, cs_prop, default_cs);
                }
                return false;
            }
            if let Some(old) = self.active_blob.replace(blob) {
                let _ = drm.destroy_property_blob(old);
            }
            self.active = true;
            tracing::info!(output = %output_name, "enabled DRM HDR10 BT.2020 PQ metadata");
            true
        } else {
            self.restore_sdr(drm, connector);
            tracing::info!(output = %output_name, "restored SDR colorspace and cleared HDR metadata");
            true
        }
    }

    pub(crate) fn restore_sdr(&mut self, drm: &DrmDevice, connector: connector::Handle) {
        if let Some(prop) = self.hdr_metadata_prop {
            let _ = drm.set_property(connector, prop, 0);
        }
        if let (Some(prop), Some(default_cs)) = (self.colorspace_prop, self.colorspace_default) {
            let _ = drm.set_property(connector, prop, default_cs);
        }
        if let (Some(prop), Some(original)) = (self.max_bpc_prop, self.max_bpc_original) {
            let _ = drm.set_property(connector, prop, original);
        }
        if let Some(blob) = self.active_blob.take() {
            let _ = drm.destroy_property_blob(blob);
        }
        self.active = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_metadata_encodes_bt2020_pq_type1() {
        let meta = HdrOutputMetadata::bt2020_pq(Chromaticities::BT2020, 0.005, 1000.0, 1000, 400);
        assert_eq!(meta.metadata_type, 0);
        assert_eq!(meta.infoframe.eotf, EOTF_SMPTE_ST2084_PQ);
        assert_eq!(meta.infoframe.metadata_type, 0);
        assert_eq!(meta.infoframe.display_primaries[0], [35400, 14600]);
        assert_eq!(meta.infoframe.display_primaries[1], [8500, 39850]);
        assert_eq!(meta.infoframe.display_primaries[2], [6550, 2300]);
        assert_eq!(meta.infoframe.white_point, [15635, 16450]);
        assert_eq!(meta.infoframe.max_display_mastering_luminance, 1000);
        assert_eq!(meta.infoframe.min_display_mastering_luminance, 50);
        assert_eq!(meta.infoframe.max_cll, 1000);
        assert_eq!(meta.infoframe.max_fall, 400);
        assert_eq!(EOTF_SDR, 0);
        assert_eq!(EOTF_HLG, 3);
    }

    #[test]
    fn edid_hdr10_detection_checks_cta861_pq_bit() {
        // Base-only 128-byte SDR EDID (no extension blocks).
        let sdr = vec![0u8; 128];
        assert!(!edid_supports_hdr10_pq(&sdr));

        // 256-byte EDID with CTA-861 HDR Static Metadata DB advertising PQ (0x04).
        let mut hdr = vec![0u8; 256];
        hdr[126] = 1;
        hdr[128] = 0x02; // CTA-861 tag
        hdr[130] = 8; // dtd_start
        // Data block at offset 4: extended tag (7), length 3.
        hdr[132] = (7 << 5) | 3;
        hdr[133] = 0x06; // HDR Static Metadata Data Block
        hdr[134] = 0x05; // SDR (0x01) + ST 2084 PQ (0x04)
        hdr[135] = 0x01; // Type 1 static metadata
        assert!(edid_supports_hdr10_pq(&hdr));

        // Same block without PQ bit (SDR + HLG only) does not qualify for HDR10 PQ.
        hdr[134] = 0x09;
        assert!(!edid_supports_hdr10_pq(&hdr));

        // Truncated/corrupt EDID never panics.
        assert!(!edid_supports_hdr10_pq(&hdr[..140]));
        assert!(!edid_supports_hdr10_pq(&[]));
    }
}
