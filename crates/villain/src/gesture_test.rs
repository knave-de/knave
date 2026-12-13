//! Explicitly enabled, Winit-only synthetic input for the isolated desktop harness.
use crate::state::Villain;
use smithay::reexports::calloop::{Interest, Mode, PostAction, generic::Generic};
use std::{
    os::unix::{fs::PermissionsExt, net::UnixDatagram},
    path::PathBuf,
};

pub(crate) struct TestSocket(PathBuf);
impl Drop for TestSocket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
pub(crate) fn install(
    state: &mut Villain,
) -> Result<Option<TestSocket>, Box<dyn std::error::Error>> {
    if std::env::var_os("VILLAIN_GESTURE_TEST").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return Ok(None);
    }
    let runtime =
        PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").ok_or("missing runtime directory")?);
    let path = runtime.join("villain-gesture-test.sock");
    // Never replace an existing socket/file; the harness owns a fresh runtime directory.
    let socket = UnixDatagram::bind(&path)?;
    let cleanup = TestSocket(path.clone());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    socket.set_nonblocking(true)?;
    state.loop_handle.insert_source(
        Generic::new(socket, Interest::READ, Mode::Level),
        |_, socket, state| {
            // One bounded datagram per dispatch keeps synthetic traffic from monopolizing the loop.
            let mut buffer = [0; 512];
            match socket.recv_from(&mut buffer) {
                Ok((size, address)) => {
                    let request = serde_json::from_slice::<serde_json::Value>(&buffer[..size]);
                    let response = request
                        .map_err(|error| error.to_string())
                        .and_then(|request| apply(state, &request));
                    let response = match response {
                        Ok(value) => value,
                        Err(error) => serde_json::json!({"error": error}),
                    };
                    if let Some(path) = address.as_pathname() {
                        let _ = socket.send_to(response.to_string().as_bytes(), path);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => tracing::warn!(%error, "gesture test socket receive failed"),
            }
            Ok(PostAction::Continue)
        },
    )?;
    Ok(Some(cleanup))
}
fn synthetic_tablet(request: &serde_json::Value) -> smithay::input::tablet::TabletDescriptor {
    let name = request
        .get("name")
        .and_then(|value| value.as_str())
        .unwrap_or("Harness Tablet");
    smithay::input::tablet::TabletDescriptor {
        name: name.into(),
        usb_id: Some((0x056a, 0x0357)),
        syspath: None,
    }
}

fn synthetic_tool() -> smithay::backend::input::TabletToolDescriptor {
    smithay::backend::input::TabletToolDescriptor {
        tool_type: smithay::backend::input::TabletToolType::Pen,
        hardware_serial: 0x1001,
        hardware_id_wacom: 0x802,
        capabilities: smithay::backend::input::TabletToolCapabilities::PRESSURE
            | smithay::backend::input::TabletToolCapabilities::TILT,
    }
}

fn synthetic_axis(request: &serde_json::Value) -> Option<smithay::input::tablet::tool::AxisFrame> {
    let mut frame = smithay::input::tablet::tool::AxisFrame::new();
    let mut changed = false;
    if let Some(pressure) = request.get("pressure").and_then(|value| value.as_f64()) {
        frame = frame.pressure(pressure.clamp(0.0, 1.0));
        changed = true;
    }
    if let (Some(tx), Some(ty)) = (
        request.get("tilt_x").and_then(|value| value.as_f64()),
        request.get("tilt_y").and_then(|value| value.as_f64()),
    ) {
        frame = frame.tilt(tx, ty);
        changed = true;
    }
    changed.then_some(frame)
}

fn required_point(
    request: &serde_json::Value,
) -> Result<smithay::utils::Point<f64, smithay::utils::Logical>, String> {
    let x = request
        .get("x")
        .and_then(|value| value.as_f64())
        .filter(|value| value.is_finite())
        .ok_or("invalid x")?;
    let y = request
        .get("y")
        .and_then(|value| value.as_f64())
        .filter(|value| value.is_finite())
        .ok_or("invalid y")?;
    Ok((x, y).into())
}

fn touch_slot(request: &serde_json::Value) -> Result<smithay::backend::input::TouchSlot, String> {
    let slot = request
        .get("slot")
        .and_then(|value| value.as_u64())
        .and_then(|value| u32::try_from(value).ok())
        .ok_or("invalid touch slot")?;
    Ok(smithay::backend::input::TouchSlot::from(Some(slot)))
}

fn apply(state: &mut Villain, request: &serde_json::Value) -> Result<serde_json::Value, String> {
    use smithay::{
        backend::input::{
            ButtonState, InputTime, ProximityState, Switch, SwitchState, TabletToolTipState,
        },
        input::tablet::TabletSeatTrait,
    };

    let device = request
        .get("device")
        .and_then(|value| value.as_str())
        .unwrap_or("harness");
    if device.len() > 64 {
        return Err("device ID too long".into());
    }
    let now = InputTime::from_millis(state.start_time.elapsed().as_millis() as u32);
    match request.get("op").and_then(|value| value.as_str()) {
        Some("begin") => {
            let fingers = request
                .get("fingers")
                .and_then(|value| value.as_u64())
                .and_then(|value| u32::try_from(value).ok())
                .filter(|value| *value > 0)
                .ok_or("invalid finger count")?;
            state.swipe_begin(device.into(), fingers, 0);
        }
        Some("update") => {
            let point = required_point(request)?;
            state.swipe_update(device, point.x, point.y, 0);
        }
        Some("end") => state.swipe_end(
            device,
            request
                .get("cancelled")
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
            0,
        ),
        Some("remove") => state.swipe_device_removed(device),
        Some("touch_down") => {
            if !state.session_lock.active {
                state.activity();
                state.handle_touch_down(touch_slot(request)?, required_point(request)?, now);
            }
        }
        Some("touch_motion") => {
            if !state.session_lock.active {
                state.activity();
                state.handle_touch_motion(touch_slot(request)?, required_point(request)?, now);
            }
        }
        Some("touch_up") => {
            if !state.session_lock.active {
                state.activity();
                state.handle_touch_up(touch_slot(request)?, now);
            }
        }
        Some("touch_frame") => {
            if !state.session_lock.active {
                state.handle_touch_frame();
            }
        }
        Some("touch_cancel") => {
            if !state.session_lock.active {
                state.handle_touch_cancel();
            }
        }
        Some("tablet_add") => state.add_tablet_device(&synthetic_tablet(request)),
        Some("tablet_remove") => state.remove_tablet_device(&synthetic_tablet(request)),
        Some("tablet_proximity") => {
            if !state.session_lock.active {
                state.activity();
                let prox = if request
                    .get("in")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(true)
                {
                    ProximityState::In
                } else {
                    ProximityState::Out
                };
                let location = required_point(request).unwrap_or(state.pointer_location);
                state.handle_tablet_proximity(
                    &synthetic_tablet(request),
                    &synthetic_tool(),
                    prox,
                    location,
                    synthetic_axis(request),
                    now,
                );
            }
        }
        Some("tablet_axis") => {
            if !state.session_lock.active {
                state.activity();
                state.handle_tablet_axis(
                    &synthetic_tablet(request),
                    &synthetic_tool(),
                    required_point(request)?,
                    synthetic_axis(request),
                    now,
                );
            }
        }
        Some("tablet_tip") => {
            if !state.session_lock.active {
                state.activity();
                let tip = if request
                    .get("down")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(true)
                {
                    TabletToolTipState::Down
                } else {
                    TabletToolTipState::Up
                };
                state.handle_tablet_tip(
                    &synthetic_tablet(request),
                    &synthetic_tool(),
                    tip,
                    required_point(request)?,
                    synthetic_axis(request),
                    now,
                );
            }
        }
        Some("tablet_button") => {
            if !state.session_lock.active {
                state.activity();
                let button = request
                    .get("button")
                    .and_then(|value| value.as_u64())
                    .and_then(|value| u32::try_from(value).ok())
                    .unwrap_or(0x14b);
                let bs = if request
                    .get("pressed")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(true)
                {
                    ButtonState::Pressed
                } else {
                    ButtonState::Released
                };
                let location = required_point(request).unwrap_or(state.pointer_location);
                state.handle_tablet_button(
                    &synthetic_tablet(request),
                    &synthetic_tool(),
                    button,
                    bs,
                    location,
                    now,
                );
            }
        }
        Some("mark_internal_output") => {
            let name = request
                .get("name")
                .and_then(|value| value.as_str())
                .ok_or("missing output name")?;
            state.mark_internal_output(name);
        }
        Some("switch_lid") => {
            let closed = request
                .get("closed")
                .and_then(|value| value.as_bool())
                .ok_or("missing closed flag")?;
            state.handle_switch_toggle(
                Switch::Lid,
                if closed {
                    SwitchState::On
                } else {
                    SwitchState::Off
                },
            );
        }
        Some("switch_tablet_mode") => {
            let enabled = request
                .get("enabled")
                .and_then(|value| value.as_bool())
                .ok_or("missing enabled flag")?;
            state.handle_switch_toggle(
                Switch::TabletMode,
                if enabled {
                    SwitchState::On
                } else {
                    SwitchState::Off
                },
            );
        }
        Some("query") => {}
        _ => return Err("unsupported gesture test op".into()),
    }
    Ok(serde_json::json!({
        "active_workspace": state.active_workspace + 1,
        "motion": state.workspace_motion.scenes(std::time::Instant::now()).into_iter()
            .map(|(workspace, x)| serde_json::json!({"workspace": workspace + 1, "x": x})).collect::<Vec<_>>(),
        "motion_timer": state.workspace_motion.timer.is_some(),
        "offset": state.gestures.transition.as_ref().map(|transition| transition.offset),
        "source": state.gestures.transition.as_ref().map(|transition| transition.source + 1),
        "target": state.gestures.transition.as_ref().map(|transition| transition.target + 1),
        "output": state
            .gestures
            .transition
            .as_ref()
            .and_then(|transition| transition.output.as_ref())
            .or_else(|| state.workspace_motion.output())
            .map(smithay::output::Output::name),
        "lid_closed": state.input_ext.lid_closed,
        "tablet_mode": state.input_ext.tablet_mode,
        "session_lock_active": state.session_lock.active,
        "touch_capability": state.seat.get_touch().is_some(),
        "tablet_count": state.seat.tablet_seat().count_tablets(),
        "pointer_location": [state.pointer_location.x, state.pointer_location.y],
    }))
}
