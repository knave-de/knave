//! `zwlr_gamma_control_manager_v1` (exclusive per-output CRTC gamma ramps).
//!
//! While an external client holds gamma control on an output, Villain bypasses
//! its built-in Night Light shader on that output so color adjustments do not
//! double-apply. The original CRTC ramp is restored when the control object is
//! destroyed.

use std::{collections::HashMap, fs::File, io::Read, os::fd::OwnedFd};

use smithay::{
    output::Output,
    reexports::wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
    },
};
use wayland_protocols_wlr::gamma_control::v1::server::{
    zwlr_gamma_control_manager_v1::{self as manager, ZwlrGammaControlManagerV1 as Manager},
    zwlr_gamma_control_v1::{self as control, ZwlrGammaControlV1 as Control},
};

use crate::state::Villain;

/// Upper bound on gamma ramp entries per channel to cap memory read from a client fd.
const MAX_GAMMA_SIZE: u32 = 65_536;

/// RGB CRTC gamma ramp tables (`red`, `green`, `blue`).
pub(crate) type GammaRamp = (Vec<u16>, Vec<u16>, Vec<u16>);

#[derive(Default)]
pub(crate) struct GammaControlState {
    active: HashMap<String, ActiveGamma>,
}

struct ActiveGamma {
    control: Control,
    gamma_size: u32,
    original_ramp: Option<GammaRamp>,
}

pub(crate) struct ControlData {
    output_name: Option<String>,
    gamma_size: u32,
}

impl GammaControlState {
    pub(crate) fn new(display: &DisplayHandle) -> Self {
        display.create_global::<Villain, Manager, _>(1, ());
        Self::default()
    }

    pub(crate) fn is_active(&self, output_name: &str) -> bool {
        self.active
            .get(output_name)
            .is_some_and(|entry| entry.control.is_alive())
    }
}

pub(crate) fn read_gamma_tables(fd: OwnedFd, gamma_size: u32) -> Result<GammaRamp, &'static str> {
    if gamma_size == 0 || gamma_size > MAX_GAMMA_SIZE {
        return Err("invalid gamma table size");
    }
    let channel_len = gamma_size as usize;
    let expected_bytes = channel_len
        .checked_mul(3)
        .and_then(|n| n.checked_mul(std::mem::size_of::<u16>()))
        .ok_or("gamma table size overflow")?;
    let mut file = File::from(fd);
    let mut buf = vec![0u8; expected_bytes];
    file.read_exact(&mut buf)
        .map_err(|_| "gamma table fd is smaller than expected")?;
    // Reject trailing bytes so malformed ramps fail loudly.
    let mut extra = [0u8; 1];
    if file.read(&mut extra).unwrap_or(0) != 0 {
        return Err("gamma table fd is larger than expected");
    }
    let to_channel = |slice: &[u8]| -> Vec<u16> {
        slice
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_ne_bytes(*pair))
            .collect()
    };
    let stride = channel_len * 2;
    let r = to_channel(&buf[..stride]);
    let g = to_channel(&buf[stride..stride * 2]);
    let b = to_channel(&buf[stride * 2..stride * 3]);
    Ok((r, g, b))
}

impl GlobalDispatch<Manager, ()> for Villain {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<Manager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }

    fn can_view(client: Client, _: &()) -> bool {
        crate::security_context::is_untrusted_allowed(&client)
    }
}

impl Dispatch<Manager, ()> for Villain {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &Manager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetGammaControl { id, output } = request {
            let resolved = Output::from_resource(&output)
                .filter(|candidate| state.space.outputs().any(|known| known == candidate));
            let Some(output) = resolved else {
                let handle = init.init(
                    id,
                    ControlData {
                        output_name: None,
                        gamma_size: 0,
                    },
                );
                handle.failed();
                return;
            };
            let name = output.name();
            if state.gamma_control.is_active(&name) {
                let handle = init.init(
                    id,
                    ControlData {
                        output_name: None,
                        gamma_size: 0,
                    },
                );
                handle.failed();
                return;
            }
            let Some((gamma_size, original_ramp)) = state
                .tty
                .as_ref()
                .and_then(|tty| tty.query_gamma(&name))
                .filter(|(size, _)| *size > 0 && *size <= MAX_GAMMA_SIZE)
            else {
                let handle = init.init(
                    id,
                    ControlData {
                        output_name: None,
                        gamma_size: 0,
                    },
                );
                handle.failed();
                return;
            };
            let handle = init.init(
                id,
                ControlData {
                    output_name: Some(name.clone()),
                    gamma_size,
                },
            );
            handle.gamma_size(gamma_size);
            state.gamma_control.active.insert(
                name,
                ActiveGamma {
                    control: handle,
                    gamma_size,
                    original_ramp,
                },
            );
            state.request_repaint();
        }
    }
}

impl Dispatch<Control, ControlData> for Villain {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &Control,
        request: control::Request,
        data: &ControlData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let control::Request::SetGamma { fd } = request {
            let Some(output_name) = data.output_name.as_deref() else {
                return;
            };
            let active = state
                .gamma_control
                .active
                .get(output_name)
                .is_some_and(|entry| entry.control == *resource);
            if !active {
                return;
            }
            let (r, g, b) = match read_gamma_tables(fd, data.gamma_size) {
                Ok(tables) => tables,
                Err(message) => {
                    resource.post_error(control::Error::InvalidGamma, message);
                    return;
                }
            };
            if let Some(tty) = state.tty.as_mut()
                && !tty.set_gamma(output_name, &r, &g, &b)
            {
                resource.failed();
                if let Some(entry) = state.gamma_control.active.remove(output_name) {
                    restore_ramp(tty, output_name, entry.gamma_size, entry.original_ramp);
                }
            }
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &Control, data: &ControlData) {
        let Some(output_name) = data.output_name.as_deref() else {
            return;
        };
        let is_owner = state
            .gamma_control
            .active
            .get(output_name)
            .is_some_and(|entry| entry.control == *resource);
        if !is_owner {
            return;
        }
        if let Some(entry) = state.gamma_control.active.remove(output_name) {
            if let Some(tty) = state.tty.as_mut() {
                restore_ramp(tty, output_name, entry.gamma_size, entry.original_ramp);
            }
            state.request_repaint();
        }
    }
}

/// The CRTC behind an output is gone, and its ramp with it.
pub(crate) fn output_lost(state: &mut Villain, output_name: &str) {
    if let Some(entry) = state.gamma_control.active.remove(output_name)
        && entry.control.is_alive()
    {
        entry.control.failed();
    }
}

fn restore_ramp(
    tty: &mut crate::tty::Tty,
    output_name: &str,
    gamma_size: u32,
    original: Option<GammaRamp>,
) {
    if let Some((r, g, b)) = original {
        let _ = tty.set_gamma(output_name, &r, &g, &b);
    } else if gamma_size > 1 {
        let linear: Vec<u16> = (0..gamma_size)
            .map(|i| ((u64::from(i) * u64::from(u16::MAX)) / u64::from(gamma_size - 1)) as u16)
            .collect();
        let _ = tty.set_gamma(output_name, &linear, &linear, &linear);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    fn pipe_bytes(bytes: &[u8]) -> OwnedFd {
        let (mut writer, reader) = UnixStream::pair().unwrap();
        writer.write_all(bytes).unwrap();
        drop(writer);
        reader.into()
    }

    #[test]
    fn parses_exact_gamma_ramp_and_rejects_bad_lengths() {
        let mut raw = Vec::new();
        for v in [0u16, 100, 1, 200, 2, 300] {
            raw.extend_from_slice(&v.to_ne_bytes());
        }
        let (r, g, b) = read_gamma_tables(pipe_bytes(&raw), 2).unwrap();
        assert_eq!(r, vec![0, 100]);
        assert_eq!(g, vec![1, 200]);
        assert_eq!(b, vec![2, 300]);

        assert!(read_gamma_tables(pipe_bytes(&raw[..raw.len() - 1]), 2).is_err());
        let mut extra = raw.clone();
        extra.push(0);
        assert!(read_gamma_tables(pipe_bytes(&extra), 2).is_err());
        assert!(read_gamma_tables(pipe_bytes(&[]), 0).is_err());
    }
}
