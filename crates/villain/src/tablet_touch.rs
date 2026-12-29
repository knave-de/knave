//! Touch (`wl_touch`), graphics tablet (`zwp_tablet_manager_v2`), and switch
//! (`Lid`, `TabletMode`) policy shared across backends.

use std::collections::{HashMap, HashSet};

use smithay::{
    backend::input::{
        ButtonState, InputBackend, InputTime, ProximityState, Switch, SwitchState,
        TabletToolDescriptor, TabletToolEvent, TabletToolTipState, TouchSlot,
    },
    input::{
        tablet::{
            Tablet, TabletDescriptor, TabletSeatTrait,
            tool::{self, ProximityInEvent, ProximityOutEvent, TabletToolHandle},
        },
        touch::{self, TouchHandle},
    },
    output::Output,
    reexports::{drm::control::connector, wayland_server::DisplayHandle},
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
    wayland::tablet_manager::TabletManagerState,
};

use crate::{pointer_capture::SurfaceFocus, state::Villain};

/// Extended input and switch state owned by `Villain`.
pub(crate) struct InputExtState {
    pub(crate) lid_closed: bool,
    pub(crate) tablet_mode: bool,
    pub(crate) internal_outputs: HashSet<String>,
    active_touch_slots: HashMap<TouchSlot, Point<f64, Logical>>,
    touch_frame_pending: bool,
    _tablet_manager: TabletManagerState,
}

impl InputExtState {
    pub(crate) fn new(display_handle: &DisplayHandle) -> Self {
        Self {
            lid_closed: false,
            tablet_mode: false,
            internal_outputs: HashSet::new(),
            active_touch_slots: HashMap::new(),
            touch_frame_pending: false,
            _tablet_manager: TabletManagerState::new::<Villain>(display_handle),
        }
    }
}

/// Internal laptop panels connected via embedded display interfaces.
pub(crate) fn is_internal_connector(interface: connector::Interface) -> bool {
    matches!(
        interface,
        connector::Interface::EmbeddedDisplayPort
            | connector::Interface::LVDS
            | connector::Interface::DSI
    )
}

/// Extract updated tablet tool axes into a Smithay `AxisFrame`.
pub(crate) fn extract_tablet_axis_frame<B: InputBackend>(
    event: &impl TabletToolEvent<B>,
    include_pressure: bool,
) -> Option<tool::AxisFrame> {
    let mut frame = tool::AxisFrame::new();
    let mut changed = false;

    if include_pressure && event.pressure_has_changed() {
        frame = frame.pressure(event.pressure());
        changed = true;
    }
    if event.distance_has_changed() {
        frame = frame.distance(event.distance());
        changed = true;
    }
    if event.tilt_has_changed() {
        let (tilt_x, tilt_y) = event.tilt();
        frame = frame.tilt(tilt_x, tilt_y);
        changed = true;
    }
    if event.rotation_has_changed() {
        frame = frame.rotation(event.rotation());
        changed = true;
    }
    if event.slider_has_changed() {
        frame = frame.slider(event.slider_position());
        changed = true;
    }
    if event.wheel_has_changed() {
        frame = frame.wheel(event.wheel_delta(), event.wheel_delta_discrete());
        changed = true;
    }

    changed.then_some(frame)
}

fn has_non_pressure_axes(frame: &tool::AxisFrame) -> bool {
    frame.distance.is_some()
        || frame.tilt.is_some()
        || frame.rotation.is_some()
        || frame.slider.is_some()
        || frame.wheel.is_some()
}

impl Villain {
    pub(crate) fn mark_internal_output(&mut self, name: impl Into<String>) {
        self.input_ext.internal_outputs.insert(name.into());
    }

    pub(crate) fn is_internal_output(&self, output: &Output) -> bool {
        self.input_ext.internal_outputs.contains(&output.name())
    }

    pub(crate) fn has_external_output(&self) -> bool {
        if !self.input_ext.internal_outputs.is_empty() {
            self.space
                .outputs()
                .any(|output| !self.is_internal_output(output))
        } else {
            self.space.outputs().count() > 1
        }
    }

    pub(crate) fn is_output_disabled_by_lid(&self, output: &Output) -> bool {
        self.input_ext.lid_closed && self.is_internal_output(output) && self.has_external_output()
    }

    pub(crate) fn active_output_bounds(&self) -> Rectangle<i32, Logical> {
        self.space
            .outputs()
            .filter(|output| !self.is_output_disabled_by_lid(output))
            .filter_map(|output| self.space.output_geometry(output))
            .reduce(|bounds, geometry| bounds.merge(geometry))
            .unwrap_or_else(|| Rectangle::from_size(self.output_size))
    }

    pub(crate) fn map_absolute_input(
        &self,
        x: impl FnOnce(i32) -> f64,
        y: impl FnOnce(i32) -> f64,
    ) -> Point<f64, Logical> {
        let bounds = self.active_output_bounds();
        let raw = bounds.loc.to_f64() + Point::from((x(bounds.size.w), y(bounds.size.h)));
        self.clamp_to_outputs(raw)
    }

    pub(crate) fn ensure_touch(&mut self) -> TouchHandle<Self> {
        // Never call `add_touch` twice: Smithay tears down and re-advertises wl_touch.
        self.seat
            .get_touch()
            .unwrap_or_else(|| self.seat.add_touch())
    }

    pub(crate) fn sync_touch_capability(&mut self, has_touch_device: bool) {
        if has_touch_device {
            let _ = self.ensure_touch();
        } else if self.seat.get_touch().is_some() {
            self.cancel_touch();
            self.seat.remove_touch();
        }
    }

    pub(crate) fn cancel_touch(&mut self) {
        let Some(touch) = self.seat.get_touch() else {
            self.input_ext.active_touch_slots.clear();
            self.input_ext.touch_frame_pending = false;
            return;
        };
        let slots: Vec<(TouchSlot, Point<f64, Logical>)> =
            self.input_ext.active_touch_slots.drain().collect();
        let frame_pending = std::mem::take(&mut self.input_ext.touch_frame_pending);
        if !frame_pending && slots.is_empty() && !touch.is_grabbed() {
            return;
        }
        // Smithay skips `TouchInternal::cancel` when no un-framed event is pending,
        // so refresh active slots when cancelling after a committed touch frame.
        if !frame_pending && !slots.is_empty() {
            let time = InputTime::now();
            for (slot, location) in slots {
                touch.motion(
                    self,
                    None,
                    &touch::MotionEvent {
                        slot,
                        location,
                        time,
                    },
                );
            }
        }
        touch.cancel(self);
        if touch.is_grabbed() {
            touch.unset_grab(self);
        }
    }

    pub(crate) fn handle_touch_down(
        &mut self,
        slot: TouchSlot,
        location: Point<f64, Logical>,
        time: InputTime,
    ) {
        self.finish_workspace_motion();
        if self.screenshot.intercepting_pointer() {
            return;
        }
        let touch = self.ensure_touch();
        if !touch.is_grabbed() {
            self.focus_window_at(location);
        }
        let focus = self.pointer_focus_at(location);
        let had_focus = focus.is_some();
        touch.down(
            self,
            focus,
            &touch::DownEvent {
                slot,
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        if had_focus {
            self.input_ext.active_touch_slots.insert(slot, location);
        }
        self.input_ext.touch_frame_pending = true;
        self.request_repaint();
    }

    pub(crate) fn handle_touch_motion(
        &mut self,
        slot: TouchSlot,
        location: Point<f64, Logical>,
        time: InputTime,
    ) {
        if self.screenshot.intercepting_pointer() {
            return;
        }
        let Some(touch) = self.seat.get_touch() else {
            return;
        };
        let focus = self.pointer_focus_at(location);
        touch.motion(
            self,
            focus,
            &touch::MotionEvent {
                slot,
                location,
                time,
            },
        );
        if let Some(prev) = self.input_ext.active_touch_slots.get_mut(&slot) {
            *prev = location;
        }
        self.input_ext.touch_frame_pending = true;
    }

    pub(crate) fn handle_touch_up(&mut self, slot: TouchSlot, time: InputTime) {
        let Some(touch) = self.seat.get_touch() else {
            return;
        };
        touch.up(
            self,
            &touch::UpEvent {
                slot,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        self.input_ext.active_touch_slots.remove(&slot);
        self.input_ext.touch_frame_pending = true;
    }

    pub(crate) fn handle_touch_frame(&mut self) {
        if let Some(touch) = self.seat.get_touch()
            && std::mem::take(&mut self.input_ext.touch_frame_pending)
        {
            touch.frame(self);
        }
    }

    pub(crate) fn handle_touch_cancel(&mut self) {
        self.cancel_touch();
    }

    fn ensure_wp_tablet(&mut self, desc: &TabletDescriptor) -> Tablet {
        let tablet_seat = self.seat.tablet_seat();
        tablet_seat
            .get_tablet(desc)
            .unwrap_or_else(|| tablet_seat.add_wp_tablet(&self.display_handle, desc))
    }

    fn ensure_wp_tool(&mut self, desc: &TabletToolDescriptor) -> TabletToolHandle<Self> {
        let tablet_seat = self.seat.tablet_seat();
        if let Some(tool) = tablet_seat.get_tool(desc) {
            return tool;
        }
        let dh = self.display_handle.clone();
        tablet_seat.add_wp_tool(self, &dh, desc)
    }

    pub(crate) fn add_tablet_device(&mut self, desc: &TabletDescriptor) {
        let _ = self.ensure_wp_tablet(desc);
    }

    pub(crate) fn remove_tablet_device(&mut self, desc: &TabletDescriptor) {
        let tablet_seat = self.seat.tablet_seat();
        let time = InputTime::now();
        for tool in tablet_seat.get_tools().into_values() {
            if tool
                .current_tablet()
                .as_ref()
                .is_some_and(|tablet| tablet.descriptor() == desc)
            {
                tool.proximity_out(
                    self,
                    &ProximityOutEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                );
                tool.frame(self, time);
            }
        }
        tablet_seat.remove_tablet(desc);
        if tablet_seat.count_tablets() == 0 {
            tablet_seat.clear_tools();
        }
    }

    pub(crate) fn cancel_tablet_tools(&mut self) {
        let tablet_seat = self.seat.tablet_seat();
        let time = InputTime::now();
        for tool in tablet_seat.get_tools().into_values() {
            if tool.current_tablet().is_some() {
                tool.proximity_out(
                    self,
                    &ProximityOutEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                );
                tool.frame(self, time);
            }
        }
    }

    fn tablet_focus_at(&self, location: Point<f64, Logical>) -> Option<SurfaceFocus> {
        if self.screenshot.intercepting_pointer() {
            return None;
        }
        self.pointer_focus_at(location)
    }

    fn ensure_tool_in_proximity(
        &mut self,
        tablet_desc: &TabletDescriptor,
        tool_desc: &TabletToolDescriptor,
        location: Point<f64, Logical>,
        axis: Option<tool::AxisFrame>,
        time: InputTime,
    ) -> TabletToolHandle<Self> {
        let tablet = self.ensure_wp_tablet(tablet_desc);
        let tool = self.ensure_wp_tool(tool_desc);
        if tool.current_tablet().is_none() {
            let focus = self.tablet_focus_at(location);
            tool.proximity_in(
                self,
                focus,
                tablet,
                &ProximityInEvent {
                    location,
                    axis,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
        }
        tool
    }

    pub(crate) fn handle_tablet_proximity(
        &mut self,
        tablet_desc: &TabletDescriptor,
        tool_desc: &TabletToolDescriptor,
        state: ProximityState,
        location: Point<f64, Logical>,
        axis: Option<tool::AxisFrame>,
        time: InputTime,
    ) {
        match state {
            ProximityState::In => {
                self.pointer_location = location;
                self.request_repaint();
                let tablet = self.ensure_wp_tablet(tablet_desc);
                let tool = self.ensure_wp_tool(tool_desc);
                let focus = self.tablet_focus_at(location);
                tool.proximity_in(
                    self,
                    focus,
                    tablet,
                    &ProximityInEvent {
                        location,
                        axis,
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                );
                tool.frame(self, time);
            }
            ProximityState::Out => {
                if let Some(tool) = self.seat.tablet_seat().get_tool(tool_desc)
                    && tool.current_tablet().is_some()
                {
                    tool.proximity_out(
                        self,
                        &ProximityOutEvent {
                            serial: SERIAL_COUNTER.next_serial(),
                            time,
                        },
                    );
                    tool.frame(self, time);
                }
            }
        }
    }

    pub(crate) fn handle_tablet_axis(
        &mut self,
        tablet_desc: &TabletDescriptor,
        tool_desc: &TabletToolDescriptor,
        location: Point<f64, Logical>,
        axis: Option<tool::AxisFrame>,
        time: InputTime,
    ) {
        self.pointer_location = location;
        self.request_repaint();
        let was_in_proximity = self
            .seat
            .tablet_seat()
            .get_tool(tool_desc)
            .is_some_and(|tool| tool.current_tablet().is_some());
        if !was_in_proximity {
            let tool = self.ensure_tool_in_proximity(tablet_desc, tool_desc, location, axis, time);
            tool.frame(self, time);
            return;
        }
        let tool = self.ensure_wp_tool(tool_desc);
        let focus = self.tablet_focus_at(location);
        tool.motion(
            self,
            focus,
            &tool::MotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        if let Some(frame) = axis {
            tool.axis(self, frame);
        }
        tool.frame(self, time);
    }

    pub(crate) fn handle_tablet_tip(
        &mut self,
        tablet_desc: &TabletDescriptor,
        tool_desc: &TabletToolDescriptor,
        tip_state: TabletToolTipState,
        location: Point<f64, Logical>,
        axis: Option<tool::AxisFrame>,
        time: InputTime,
    ) {
        self.pointer_location = location;
        self.request_repaint();
        let tool = self.ensure_tool_in_proximity(tablet_desc, tool_desc, location, None, time);
        match tip_state {
            TabletToolTipState::Down => {
                self.finish_workspace_motion();
                if !self.screenshot.intercepting_pointer() && !tool.is_grabbed() {
                    self.focus_window_at(location);
                }
                let focus = self.tablet_focus_at(location);
                tool.motion(
                    self,
                    focus,
                    &tool::MotionEvent {
                        location,
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                );
                if let Some(frame) = axis {
                    tool.axis(self, frame);
                }
                tool.down(
                    self,
                    &tool::DownEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                );
                tool.frame(self, time);
            }
            TabletToolTipState::Up => {
                let focus = self.tablet_focus_at(location);
                tool.motion(
                    self,
                    focus,
                    &tool::MotionEvent {
                        location,
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                );
                if let Some(mut frame) = axis {
                    // Smithay's `tool.up()` emits `pressure(0.0)` unconditionally.
                    frame.pressure = None;
                    if has_non_pressure_axes(&frame) {
                        tool.axis(self, frame);
                    }
                }
                tool.up(
                    self,
                    &tool::UpEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                );
                tool.frame(self, time);
            }
        }
    }

    pub(crate) fn handle_tablet_button(
        &mut self,
        tablet_desc: &TabletDescriptor,
        tool_desc: &TabletToolDescriptor,
        button: u32,
        state: ButtonState,
        location: Point<f64, Logical>,
        time: InputTime,
    ) {
        self.pointer_location = location;
        self.request_repaint();
        let tool = self.ensure_tool_in_proximity(tablet_desc, tool_desc, location, None, time);
        tool.button(
            self,
            &tool::ButtonEvent {
                serial: SERIAL_COUNTER.next_serial(),
                button,
                state,
                time,
            },
        );
        tool.frame(self, time);
    }

    pub(crate) fn handle_switch_toggle(&mut self, switch: Switch, state: SwitchState) {
        match switch {
            Switch::Lid => match state {
                SwitchState::On => self.handle_lid_closed(),
                SwitchState::Off => {
                    self.input_ext.lid_closed = false;
                    self.activity();
                    self.request_repaint();
                    tracing::info!("lid opened");
                }
            },
            Switch::TabletMode => {
                self.input_ext.tablet_mode = matches!(state, SwitchState::On);
                tracing::info!(
                    tablet_mode = self.input_ext.tablet_mode,
                    "tablet mode switch toggled"
                );
            }
            _ => {}
        }
    }

    fn handle_lid_closed(&mut self) {
        self.input_ext.lid_closed = true;
        self.cancel_swipe(0);
        self.cancel_workspace_motion();
        self.cancel_touch();
        self.cancel_tablet_tools();
        crate::screenshot::cancel(self, false);
        self.release_pointer_buttons();

        if self.has_external_output() {
            self.leave_internal_output();
            tracing::info!("lid closed with external output connected; entering clamshell mode");
        } else {
            if !self.session_lock.active
                && let Err(error) = self.launch_locker()
            {
                tracing::warn!(%error, "could not lock session on lid close");
            }
            tracing::info!("lid closed without external output; locking session");
        }
        self.request_repaint();
    }

    /// Move focus and the pointer off the panel a closed lid turns off.
    fn leave_internal_output(&mut self) {
        if !self.outputs_extended() {
            return;
        }
        let Some((external_output, external_workspace)) =
            self.output_layout.as_ref().and_then(|pair| {
                pair.displayed()
                    .find(|(output, _)| !self.is_internal_output(output))
                    .map(|(output, workspace)| (output.clone(), workspace))
            })
        else {
            return;
        };
        if self
            .output_for_workspace(self.active_workspace)
            .is_some_and(|output| self.is_internal_output(output))
        {
            self.switch_workspace_immediate(external_workspace);
        }
        if let Some(geometry) = self.space.output_geometry(&external_output)
            && !geometry.to_f64().contains(self.pointer_location)
        {
            self.pointer_location = (
                f64::from(geometry.loc.x) + f64::from(geometry.size.w) / 2.0,
                f64::from(geometry.loc.y) + f64::from(geometry.size.h) / 2.0,
            )
                .into();
        }
        self.refresh_pointer(0);
    }

    /// Apply the closed-lid policy again after displays changed.
    pub(crate) fn lid_outputs_changed(&mut self, had_external: bool) {
        if !self.input_ext.lid_closed {
            return;
        }
        if self.has_external_output() {
            self.leave_internal_output();
        } else if had_external
            && !self.session_lock.active
            && let Err(error) = self.launch_locker()
        {
            tracing::warn!(%error, "could not lock session after undocking with the lid closed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ClientState;
    use smithay::{
        backend::input::{
            AbsolutePositionEvent, Device, DeviceCapability, Event, TabletToolCapabilities,
            TabletToolType,
        },
        input::pointer::CursorImageStatus,
        output::{Mode, PhysicalProperties, Subpixel},
        reexports::{calloop::EventLoop, wayland_server::Display},
        utils::Transform,
    };
    use std::{
        os::unix::net::UnixStream,
        path::PathBuf,
        sync::{Arc, mpsc},
        time::Duration,
    };
    use wayland_client::{
        Connection, Dispatch, QueueHandle, delegate_noop,
        globals::registry_queue_init,
        protocol::{wl_compositor, wl_seat, wl_shm, wl_surface, wl_touch},
    };
    use wayland_protocols::{
        wp::tablet::zv2::client::{
            zwp_tablet_manager_v2, zwp_tablet_seat_v2, zwp_tablet_tool_v2, zwp_tablet_v2,
        },
        xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
    };

    #[derive(Clone, PartialEq, Eq, Hash)]
    struct FakeTabletDevice;

    impl Device for FakeTabletDevice {
        fn id(&self) -> String {
            "fake-tablet".into()
        }
        fn name(&self) -> String {
            "Fake Pen Tablet".into()
        }
        fn has_capability(&self, capability: DeviceCapability) -> bool {
            capability == DeviceCapability::TabletTool
        }
        fn usb_id(&self) -> Option<(u32, u32)> {
            None
        }
        fn syspath(&self) -> Option<PathBuf> {
            None
        }
    }

    struct FakeTabletBackend;
    impl InputBackend for FakeTabletBackend {
        type Device = FakeTabletDevice;
        type KeyboardKeyEvent = smithay::backend::input::UnusedEvent;
        type PointerAxisEvent = smithay::backend::input::UnusedEvent;
        type PointerButtonEvent = smithay::backend::input::UnusedEvent;
        type PointerMotionEvent = smithay::backend::input::UnusedEvent;
        type PointerMotionAbsoluteEvent = smithay::backend::input::UnusedEvent;
        type GestureSwipeBeginEvent = smithay::backend::input::UnusedEvent;
        type GestureSwipeUpdateEvent = smithay::backend::input::UnusedEvent;
        type GestureSwipeEndEvent = smithay::backend::input::UnusedEvent;
        type GesturePinchBeginEvent = smithay::backend::input::UnusedEvent;
        type GesturePinchUpdateEvent = smithay::backend::input::UnusedEvent;
        type GesturePinchEndEvent = smithay::backend::input::UnusedEvent;
        type GestureHoldBeginEvent = smithay::backend::input::UnusedEvent;
        type GestureHoldEndEvent = smithay::backend::input::UnusedEvent;
        type TouchDownEvent = smithay::backend::input::UnusedEvent;
        type TouchUpEvent = smithay::backend::input::UnusedEvent;
        type TouchMotionEvent = smithay::backend::input::UnusedEvent;
        type TouchCancelEvent = smithay::backend::input::UnusedEvent;
        type TouchFrameEvent = smithay::backend::input::UnusedEvent;
        type TabletToolAxisEvent = FakeTabletEvent;
        type TabletToolProximityEvent = smithay::backend::input::UnusedEvent;
        type TabletToolTipEvent = smithay::backend::input::UnusedEvent;
        type TabletToolButtonEvent = smithay::backend::input::UnusedEvent;
        type SwitchToggleEvent = smithay::backend::input::UnusedEvent;
        type SpecialEvent = smithay::backend::input::UnusedEvent;
    }

    impl smithay::backend::input::TabletToolAxisEvent<FakeTabletBackend> for FakeTabletEvent {}

    struct FakeTabletEvent {
        pressure_changed: bool,
        pressure: f64,
        tilt_changed: bool,
        tilt: (f64, f64),
        distance_changed: bool,
        distance: f64,
    }

    impl Event<FakeTabletBackend> for FakeTabletEvent {
        fn time(&self) -> InputTime {
            InputTime::from_millis(10)
        }
        fn device(&self) -> FakeTabletDevice {
            FakeTabletDevice
        }
    }

    impl AbsolutePositionEvent<FakeTabletBackend> for FakeTabletEvent {
        fn x(&self) -> f64 {
            100.0
        }
        fn y(&self) -> f64 {
            100.0
        }
        fn x_transformed(&self, _width: i32) -> f64 {
            100.0
        }
        fn y_transformed(&self, _height: i32) -> f64 {
            100.0
        }
    }

    impl TabletToolEvent<FakeTabletBackend> for FakeTabletEvent {
        fn tool(&self) -> TabletToolDescriptor {
            TabletToolDescriptor {
                tool_type: TabletToolType::Pen,
                hardware_serial: 42,
                hardware_id_wacom: 0x802,
                capabilities: TabletToolCapabilities::PRESSURE | TabletToolCapabilities::TILT,
            }
        }
        fn delta_x(&self) -> f64 {
            0.0
        }
        fn delta_y(&self) -> f64 {
            0.0
        }
        fn distance(&self) -> f64 {
            self.distance
        }
        fn distance_has_changed(&self) -> bool {
            self.distance_changed
        }
        fn pressure(&self) -> f64 {
            self.pressure
        }
        fn pressure_has_changed(&self) -> bool {
            self.pressure_changed
        }
        fn slider_position(&self) -> f64 {
            0.0
        }
        fn slider_has_changed(&self) -> bool {
            false
        }
        fn tilt_x(&self) -> f64 {
            self.tilt.0
        }
        fn tilt_x_has_changed(&self) -> bool {
            self.tilt_changed
        }
        fn tilt_y(&self) -> f64 {
            self.tilt.1
        }
        fn tilt_y_has_changed(&self) -> bool {
            self.tilt_changed
        }
        fn rotation(&self) -> f64 {
            0.0
        }
        fn rotation_has_changed(&self) -> bool {
            false
        }
        fn wheel_delta(&self) -> f64 {
            0.0
        }
        fn wheel_delta_discrete(&self) -> i32 {
            0
        }
        fn wheel_has_changed(&self) -> bool {
            false
        }
    }

    #[test]
    fn internal_connector_classification() {
        assert!(is_internal_connector(
            connector::Interface::EmbeddedDisplayPort
        ));
        assert!(is_internal_connector(connector::Interface::LVDS));
        assert!(is_internal_connector(connector::Interface::DSI));
        assert!(!is_internal_connector(connector::Interface::DisplayPort));
        assert!(!is_internal_connector(connector::Interface::HDMIA));
        assert!(!is_internal_connector(connector::Interface::VGA));
        assert!(!is_internal_connector(connector::Interface::Unknown));
    }

    #[test]
    fn tablet_axis_frame_extraction() {
        let unchanged = FakeTabletEvent {
            pressure_changed: false,
            pressure: 0.75,
            tilt_changed: false,
            tilt: (12.0, -4.0),
            distance_changed: false,
            distance: 0.2,
        };
        assert!(extract_tablet_axis_frame(&unchanged, true).is_none());

        let with_axes = FakeTabletEvent {
            pressure_changed: true,
            pressure: 0.5,
            tilt_changed: true,
            tilt: (15.0, -10.0),
            distance_changed: true,
            distance: 0.25,
        };
        let frame = extract_tablet_axis_frame(&with_axes, true).expect("axis frame");
        assert_eq!(frame.pressure, Some(0.5));
        assert_eq!(frame.tilt, Some((15.0, -10.0)));
        assert_eq!(frame.distance, Some(0.25));

        let pressure_masked = extract_tablet_axis_frame(&with_axes, false).expect("tilt/dist");
        assert!(pressure_masked.pressure.is_none());
        assert_eq!(pressure_masked.tilt, Some((15.0, -10.0)));
    }

    fn make_output(state: &mut Villain, name: &str, x: i32, w: i32, h: i32) -> Output {
        let output = Output::new(
            name.into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "test".into(),
                model: "test".into(),
                serial_number: String::new(),
            },
        );
        let mode = Mode {
            size: (w, h).into(),
            refresh: 60_000,
        };
        output.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            None,
            Some((x, 0).into()),
        );
        output.set_preferred(mode);
        state.space.map_output(&output, (x, 0));
        output
    }

    fn run_until(
        event_loop: &mut EventLoop<'static, Villain>,
        state: &mut Villain,
        done: &mpsc::Receiver<()>,
    ) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while done.try_recv().is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for Wayland client step"
            );
            event_loop
                .dispatch(Some(Duration::from_millis(5)), state)
                .unwrap();
            let _ = state.display_handle.flush_clients();
        }
    }

    #[derive(Default)]
    struct ProtocolTestClient {
        has_touch_cap: Option<bool>,
        configures: Vec<u32>,
        touch_events: Vec<String>,
        tablet_events: Vec<String>,
        tablet_names: Vec<String>,
        tool_caps: Vec<zwp_tablet_tool_v2::Capability>,
        proximity_serials: Vec<u32>,
        touch_obj: Option<wl_touch::WlTouch>,
        tablet_obj: Option<zwp_tablet_v2::ZwpTabletV2>,
        tool_obj: Option<zwp_tablet_tool_v2::ZwpTabletToolV2>,
        cursor_surface: Option<wl_surface::WlSurface>,
    }

    delegate_noop!(ProtocolTestClient: ignore wl_compositor::WlCompositor);
    delegate_noop!(ProtocolTestClient: ignore wl_surface::WlSurface);
    delegate_noop!(ProtocolTestClient: ignore wl_shm::WlShm);
    delegate_noop!(ProtocolTestClient: ignore wayland_client::protocol::wl_shm_pool::WlShmPool);
    delegate_noop!(ProtocolTestClient: ignore wayland_client::protocol::wl_buffer::WlBuffer);
    delegate_noop!(ProtocolTestClient: ignore zwp_tablet_manager_v2::ZwpTabletManagerV2);

    impl
        Dispatch<
            wayland_client::protocol::wl_registry::WlRegistry,
            wayland_client::globals::GlobalListContents,
        > for ProtocolTestClient
    {
        fn event(
            _: &mut Self,
            _: &wayland_client::protocol::wl_registry::WlRegistry,
            _: wayland_client::protocol::wl_registry::Event,
            _: &wayland_client::globals::GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<wl_seat::WlSeat, ()> for ProtocolTestClient {
        fn event(
            state: &mut Self,
            seat: &wl_seat::WlSeat,
            event: wl_seat::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_seat::Event::Capabilities {
                capabilities: wayland_client::WEnum::Value(caps),
            } = event
            {
                let has_touch = caps.contains(wl_seat::Capability::Touch);
                state.has_touch_cap = Some(has_touch);
                if has_touch && state.touch_obj.is_none() {
                    state.touch_obj = Some(seat.get_touch(qh, ()));
                }
            }
        }
    }

    impl Dispatch<wl_touch::WlTouch, ()> for ProtocolTestClient {
        fn event(
            state: &mut Self,
            _: &wl_touch::WlTouch,
            event: wl_touch::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let label = match event {
                wl_touch::Event::Down { id, x, y, .. } => {
                    format!("down:{id}:{x:.1},{y:.1}")
                }
                wl_touch::Event::Motion { id, x, y, .. } => {
                    format!("motion:{id}:{x:.1},{y:.1}")
                }
                wl_touch::Event::Up { id, .. } => format!("up:{id}"),
                wl_touch::Event::Frame => "frame".into(),
                wl_touch::Event::Cancel => "cancel".into(),
                _ => "other".into(),
            };
            state.touch_events.push(label);
        }
    }

    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for ProtocolTestClient {
        fn event(
            _: &mut Self,
            wm: &xdg_wm_base::XdgWmBase,
            event: xdg_wm_base::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm.pong(serial);
            }
        }
    }

    impl Dispatch<xdg_surface::XdgSurface, u32> for ProtocolTestClient {
        fn event(
            state: &mut Self,
            surface: &xdg_surface::XdgSurface,
            event: xdg_surface::Event,
            id: &u32,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                surface.ack_configure(serial);
                state.configures.push(*id);
            }
        }
    }

    impl Dispatch<xdg_toplevel::XdgToplevel, u32> for ProtocolTestClient {
        fn event(
            _: &mut Self,
            _: &xdg_toplevel::XdgToplevel,
            _: xdg_toplevel::Event,
            _: &u32,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<zwp_tablet_seat_v2::ZwpTabletSeatV2, ()> for ProtocolTestClient {
        fn event(
            state: &mut Self,
            _: &zwp_tablet_seat_v2::ZwpTabletSeatV2,
            event: zwp_tablet_seat_v2::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                zwp_tablet_seat_v2::Event::TabletAdded { id } => {
                    state.tablet_events.push("tablet_added".into());
                    state.tablet_obj = Some(id);
                }
                zwp_tablet_seat_v2::Event::ToolAdded { id } => {
                    state.tablet_events.push("tool_added".into());
                    state.tool_obj = Some(id);
                }
                _ => {}
            }
        }
        wayland_client::event_created_child!(ProtocolTestClient, zwp_tablet_seat_v2::ZwpTabletSeatV2, [
            zwp_tablet_seat_v2::EVT_TABLET_ADDED_OPCODE => (zwp_tablet_v2::ZwpTabletV2, ()),
            zwp_tablet_seat_v2::EVT_TOOL_ADDED_OPCODE => (zwp_tablet_tool_v2::ZwpTabletToolV2, ()),
        ]);
    }

    impl Dispatch<zwp_tablet_v2::ZwpTabletV2, ()> for ProtocolTestClient {
        fn event(
            state: &mut Self,
            _: &zwp_tablet_v2::ZwpTabletV2,
            event: zwp_tablet_v2::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                zwp_tablet_v2::Event::Name { name } => state.tablet_names.push(name),
                zwp_tablet_v2::Event::Done => state.tablet_events.push("tablet_done".into()),
                zwp_tablet_v2::Event::Removed => state.tablet_events.push("tablet_removed".into()),
                _ => {}
            }
        }
    }

    impl Dispatch<zwp_tablet_tool_v2::ZwpTabletToolV2, ()> for ProtocolTestClient {
        fn event(
            state: &mut Self,
            _: &zwp_tablet_tool_v2::ZwpTabletToolV2,
            event: zwp_tablet_tool_v2::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                zwp_tablet_tool_v2::Event::Type { tool_type } => {
                    state.tablet_events.push(format!("tool_type:{tool_type:?}"));
                }
                zwp_tablet_tool_v2::Event::Capability {
                    capability: wayland_client::WEnum::Value(cap),
                } => {
                    state.tool_caps.push(cap);
                }
                zwp_tablet_tool_v2::Event::Done => state.tablet_events.push("tool_done".into()),
                zwp_tablet_tool_v2::Event::Removed => {
                    state.tablet_events.push("tool_removed".into())
                }
                zwp_tablet_tool_v2::Event::ProximityIn { serial, .. } => {
                    state.proximity_serials.push(serial);
                    state.tablet_events.push("proximity_in".into());
                }
                zwp_tablet_tool_v2::Event::ProximityOut => {
                    state.tablet_events.push("proximity_out".into());
                }
                zwp_tablet_tool_v2::Event::Motion { x, y } => {
                    state.tablet_events.push(format!("motion:{x:.1},{y:.1}"));
                }
                zwp_tablet_tool_v2::Event::Pressure { pressure } => {
                    state.tablet_events.push(format!("pressure:{pressure}"));
                }
                zwp_tablet_tool_v2::Event::Tilt { tilt_x, tilt_y } => {
                    state
                        .tablet_events
                        .push(format!("tilt:{tilt_x:.1},{tilt_y:.1}"));
                }
                zwp_tablet_tool_v2::Event::Down { .. } => state.tablet_events.push("down".into()),
                zwp_tablet_tool_v2::Event::Up => state.tablet_events.push("up".into()),
                zwp_tablet_tool_v2::Event::Button {
                    button, state: bs, ..
                } => {
                    state.tablet_events.push(format!("button:{button}:{bs:?}"));
                }
                zwp_tablet_tool_v2::Event::Frame { .. } => state.tablet_events.push("frame".into()),
                _ => {}
            }
        }
    }

    type ClientAction = Box<
        dyn FnOnce(
                &mut wayland_client::EventQueue<ProtocolTestClient>,
                &mut ProtocolTestClient,
                &QueueHandle<ProtocolTestClient>,
            ) + Send,
    >;

    fn spawn_two_window_client(
        state: &mut Villain,
    ) -> (
        mpsc::Sender<ClientAction>,
        mpsc::Receiver<ProtocolTestClient>,
        std::thread::JoinHandle<()>,
    ) {
        use std::io::Write;
        use std::os::fd::AsFd;
        let (server, client) = UnixStream::pair().unwrap();
        state
            .display_handle
            .insert_client(server, Arc::new(ClientState::default()))
            .unwrap();
        let (cmd_tx, cmd_rx) = mpsc::channel::<ClientAction>();
        let (snap_tx, snap_rx) = mpsc::channel::<ProtocolTestClient>();
        let join = std::thread::spawn(move || {
            let conn = Connection::from_socket(client).unwrap();
            let (globals, mut queue) = registry_queue_init::<ProtocolTestClient>(&conn).unwrap();
            let qh = queue.handle();
            let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).unwrap();
            let wm: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
            let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
            let seat: wl_seat::WlSeat = globals.bind(&qh, 5..=9, ()).unwrap();
            let tablet_mgr: zwp_tablet_manager_v2::ZwpTabletManagerV2 =
                globals.bind(&qh, 1..=1, ()).unwrap();
            let _tablet_seat = tablet_mgr.get_tablet_seat(&seat, &qh, ());
            let mut client = ProtocolTestClient {
                cursor_surface: Some(compositor.create_surface(&qh, ())),
                ..Default::default()
            };

            let path =
                std::env::temp_dir().join(format!("villain-touch-test-{}", std::process::id()));
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
                .unwrap();
            std::fs::remove_file(path).unwrap();
            file.write_all(&0xff224466_u32.to_ne_bytes().repeat(800 * 600))
                .unwrap();
            let pool = shm.create_pool(file.as_fd(), 800 * 600 * 4, &qh, ());
            let buffer =
                pool.create_buffer(0, 400, 600, 400 * 4, wl_shm::Format::Argb8888, &qh, ());

            let make_win = |id: u32, name: &str| {
                let surface = compositor.create_surface(&qh, ());
                let xdg = wm.get_xdg_surface(&surface, &qh, id);
                let top = xdg.get_toplevel(&qh, id);
                top.set_app_id(name.into());
                surface.commit();
                (surface, xdg, top)
            };
            let (s1, x1, t1) = make_win(1, "win1");
            let (s2, x2, t2) = make_win(2, "win2");
            queue.roundtrip(&mut client).unwrap();
            queue.roundtrip(&mut client).unwrap();

            s1.attach(Some(&buffer), 0, 0);
            s1.commit();
            s2.attach(Some(&buffer), 0, 0);
            s2.commit();
            queue.roundtrip(&mut client).unwrap();
            queue.roundtrip(&mut client).unwrap();

            for cmd in cmd_rx {
                queue.roundtrip(&mut client).unwrap();
                cmd(&mut queue, &mut client, &qh);
                queue.roundtrip(&mut client).unwrap();
                queue.roundtrip(&mut client).unwrap();
                let snapshot = ProtocolTestClient {
                    has_touch_cap: client.has_touch_cap,
                    configures: client.configures.clone(),
                    touch_events: std::mem::take(&mut client.touch_events),
                    tablet_events: std::mem::take(&mut client.tablet_events),
                    tablet_names: std::mem::take(&mut client.tablet_names),
                    tool_caps: std::mem::take(&mut client.tool_caps),
                    proximity_serials: client.proximity_serials.clone(),
                    touch_obj: None,
                    tablet_obj: None,
                    tool_obj: None,
                    cursor_surface: None,
                };
                snap_tx.send(snapshot).unwrap();
            }
            drop((t1, x1, s1, t2, x2, s2, buffer, pool));
        });
        (cmd_tx, snap_rx, join)
    }

    fn step_client(
        event_loop: &mut EventLoop<'static, Villain>,
        state: &mut Villain,
        cmd_tx: &mpsc::Sender<ClientAction>,
        snap_rx: &mpsc::Receiver<ProtocolTestClient>,
        f: impl FnOnce(
            &mut wayland_client::EventQueue<ProtocolTestClient>,
            &mut ProtocolTestClient,
            &QueueHandle<ProtocolTestClient>,
        ) + Send
        + 'static,
    ) -> ProtocolTestClient {
        cmd_tx.send(Box::new(f)).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(snap) = snap_rx.try_recv() {
                return snap;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for client roundtrip"
            );
            event_loop
                .dispatch(Some(Duration::from_millis(5)), state)
                .unwrap();
            state.space.refresh();
            let _ = state.display_handle.flush_clients();
        }
    }

    #[test]
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn touch_protocol_delivers_events_switches_focus_and_cancels() {
        let mut event_loop = EventLoop::try_new().unwrap();
        let mut config = crate::config::RuntimeConfig::load().unwrap();
        config.appearance = Default::default();
        let mut state = Villain::new(&mut event_loop, Display::new().unwrap(), config);
        make_output(&mut state, "eDP-1", 0, 800, 600);
        state.output_size = (800, 600).into();
        state.sync_touch_capability(true);

        let (cmd_tx, snap_rx, join) = spawn_two_window_client(&mut state);
        let init_snap = step_client(&mut event_loop, &mut state, &cmd_tx, &snap_rx, |_, _, _| {});
        assert_eq!(init_snap.has_touch_cap, Some(true));
        let mut windows: Vec<_> = state.space.elements().cloned().collect();
        windows.sort_by_key(|w| state.space.element_geometry(w).map_or(0, |g| g.loc.x));
        assert_eq!(windows.len(), 2);

        let win1_rect = state.space.element_geometry(&windows[0]).unwrap();
        let win2_rect = state.space.element_geometry(&windows[1]).unwrap();
        let win1_center: Point<f64, Logical> = (
            f64::from(win1_rect.loc.x) + f64::from(win1_rect.size.w) / 2.0,
            f64::from(win1_rect.loc.y) + f64::from(win1_rect.size.h) / 2.0,
        )
            .into();
        let win2_center: Point<f64, Logical> = (
            f64::from(win2_rect.loc.x) + f64::from(win2_rect.size.w) / 2.0,
            f64::from(win2_rect.loc.y) + f64::from(win2_rect.size.h) / 2.0,
        )
            .into();
        let win1_surface = Villain::window_surface(&windows[0]).unwrap();
        let win2_surface = Villain::window_surface(&windows[1]).unwrap();

        // Tap window 2 first, then tap window 1 to verify focus transfers on touch_down.
        let time = InputTime::from_millis(100);
        let slot0 = TouchSlot::from(Some(0));
        state.handle_touch_down(slot0, win2_center, time);
        state.handle_touch_frame();
        state.handle_touch_up(slot0, time);
        state.handle_touch_frame();
        assert_eq!(
            state
                .keyboard
                .current_focus()
                .and_then(|f| smithay::wayland::seat::WaylandFocus::wl_surface(&f)
                    .map(|s| s.into_owned())),
            Some(win2_surface)
        );

        state.handle_touch_down(slot0, win1_center, time);
        state.handle_touch_motion(
            slot0,
            (win1_center.x + 15.0, win1_center.y + 15.0).into(),
            time,
        );
        state.handle_touch_frame();
        assert_eq!(
            state
                .keyboard
                .current_focus()
                .and_then(|f| smithay::wayland::seat::WaylandFocus::wl_surface(&f)
                    .map(|s| s.into_owned())),
            Some(win1_surface)
        );
        state.handle_touch_up(slot0, time);
        state.handle_touch_frame();

        let snap = step_client(&mut event_loop, &mut state, &cmd_tx, &snap_rx, |_, _, _| {});
        assert!(snap.touch_events.iter().any(|e| e.starts_with("down:0:")));
        assert!(snap.touch_events.iter().any(|e| e.starts_with("motion:0:")));
        assert!(snap.touch_events.iter().any(|e| e == "up:0"));
        assert!(snap.touch_events.iter().any(|e| e == "frame"));

        // Hold finger down across a committed frame, then cancel cleanly (session lock/lid close).
        state.handle_touch_down(slot0, (150.0, 160.0).into(), time);
        state.handle_touch_frame();
        state.cancel_touch();
        let cancel_snap = step_client(&mut event_loop, &mut state, &cmd_tx, &snap_rx, |_, _, _| {});
        assert!(cancel_snap.touch_events.iter().any(|e| e == "cancel"));

        state.sync_touch_capability(false);
        let removed_snap =
            step_client(&mut event_loop, &mut state, &cmd_tx, &snap_rx, |_, _, _| {});
        assert_eq!(removed_snap.has_touch_cap, Some(false));

        drop((cmd_tx, snap_rx));
        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = join.join();
            let _ = done_tx.send(());
        });
        run_until(&mut event_loop, &mut state, &done_rx);
    }

    #[test]
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn tablet_v2_protocol_delivers_events_cursor_and_removal() {
        let mut event_loop = EventLoop::try_new().unwrap();
        let mut config = crate::config::RuntimeConfig::load().unwrap();
        config.appearance = Default::default();
        let mut state = Villain::new(&mut event_loop, Display::new().unwrap(), config);
        make_output(&mut state, "eDP-1", 0, 800, 600);
        state.output_size = (800, 600).into();

        let (cmd_tx, snap_rx, join) = spawn_two_window_client(&mut state);
        let _ = step_client(&mut event_loop, &mut state, &cmd_tx, &snap_rx, |_, _, _| {});

        let tablet_desc = TabletDescriptor {
            name: "Wacom Intuos Test".into(),
            usb_id: Some((0x056a, 0x0357)),
            syspath: None,
        };
        let tool_desc = TabletToolDescriptor {
            tool_type: TabletToolType::Pen,
            hardware_serial: 0x1234_5678,
            hardware_id_wacom: 0x802,
            capabilities: TabletToolCapabilities::PRESSURE | TabletToolCapabilities::TILT,
        };
        state.add_tablet_device(&tablet_desc);

        let time = InputTime::from_millis(200);
        state.handle_tablet_proximity(
            &tablet_desc,
            &tool_desc,
            ProximityState::In,
            (100.0, 150.0).into(),
            Some(tool::AxisFrame::new().pressure(0.25).tilt(5.0, -3.0)),
            time,
        );
        state.handle_tablet_axis(
            &tablet_desc,
            &tool_desc,
            (160.0, 210.0).into(),
            Some(tool::AxisFrame::new().pressure(0.6).tilt(8.0, -4.0)),
            time,
        );
        state.handle_tablet_tip(
            &tablet_desc,
            &tool_desc,
            TabletToolTipState::Down,
            (550.0, 220.0).into(),
            Some(tool::AxisFrame::new().pressure(0.8)),
            time,
        );
        state.handle_tablet_button(
            &tablet_desc,
            &tool_desc,
            0x14b,
            ButtonState::Pressed,
            (550.0, 220.0).into(),
            time,
        );
        state.handle_tablet_tip(
            &tablet_desc,
            &tool_desc,
            TabletToolTipState::Up,
            (550.0, 220.0).into(),
            None,
            time,
        );

        let snap = step_client(
            &mut event_loop,
            &mut state,
            &cmd_tx,
            &snap_rx,
            |_, client, _| {
                if let (Some(tool), Some(serial), Some(surf)) = (
                    &client.tool_obj,
                    client.proximity_serials.last().copied(),
                    &client.cursor_surface,
                ) {
                    tool.set_cursor(serial, Some(surf), 4, 4);
                }
            },
        );
        assert_eq!(snap.tablet_names, vec!["Wacom Intuos Test"]);
        assert!(
            snap.tool_caps
                .contains(&zwp_tablet_tool_v2::Capability::Pressure)
        );
        assert!(
            snap.tool_caps
                .contains(&zwp_tablet_tool_v2::Capability::Tilt)
        );
        for expected in [
            "tablet_added",
            "tablet_done",
            "tool_added",
            "tool_done",
            "proximity_in",
            "down",
            "up",
            "frame",
        ] {
            assert!(
                snap.tablet_events.iter().any(|e| e == expected),
                "missing tablet event {expected:?} in {:?}",
                snap.tablet_events
            );
        }
        assert!(
            snap.tablet_events
                .iter()
                .any(|e| e.starts_with("pressure:"))
        );
        assert!(snap.tablet_events.iter().any(|e| e.starts_with("tilt:")));
        assert!(
            snap.tablet_events
                .iter()
                .any(|e| e.starts_with("button:331:"))
        );
        assert!(matches!(
            state.cursor.image(),
            CursorImageStatus::Surface(_)
        ));

        // Cancelling tools emits proximity_out; device removal emits tablet/tool removed.
        state.cancel_tablet_tools();
        let prox_out_snap =
            step_client(&mut event_loop, &mut state, &cmd_tx, &snap_rx, |_, _, _| {});
        assert!(
            prox_out_snap
                .tablet_events
                .iter()
                .any(|e| e == "proximity_out")
        );

        state.remove_tablet_device(&tablet_desc);
        let removed_snap =
            step_client(&mut event_loop, &mut state, &cmd_tx, &snap_rx, |_, _, _| {});
        assert!(
            removed_snap
                .tablet_events
                .iter()
                .any(|e| e == "tablet_removed")
        );
        assert!(
            removed_snap
                .tablet_events
                .iter()
                .any(|e| e == "tool_removed")
        );

        drop((cmd_tx, snap_rx));
        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = join.join();
            let _ = done_tx.send(());
        });
        run_until(&mut event_loop, &mut state, &done_rx);
    }

    #[test]
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn lid_switch_clamshell_vs_standalone_and_tablet_mode() {
        let mut event_loop = EventLoop::try_new().unwrap();
        let mut config = crate::config::RuntimeConfig::load().unwrap();
        config.appearance = Default::default();
        let mut state = Villain::new(&mut event_loop, Display::new().unwrap(), config);

        // Two outputs: internal primary + external secondary -> clamshell mode on lid close.
        let internal = make_output(&mut state, "eDP-1", 0, 800, 600);
        let external = make_output(&mut state, "DP-1", 800, 1000, 600);
        state.output_layout = Some(crate::output_layout::OutputLayout::new(
            internal.clone(),
            external.clone(),
        ));
        state.output_size = (800, 600).into();
        state.mark_internal_output("eDP-1");
        state.pointer_location = (200.0, 200.0).into();
        state.active_workspace = 0;

        assert!(state.has_external_output());
        state.handle_switch_toggle(Switch::Lid, SwitchState::On);
        assert!(state.input_ext.lid_closed);
        assert!(!state.session_lock.active);
        assert_eq!(state.active_workspace, 1);
        assert!(state.pointer_location.x >= 800.0);

        // Clamping excludes the disabled internal panel while lid is closed in clamshell mode.
        let clamped = state.clamp_to_outputs((100.0, 100.0).into());
        assert!(clamped.x >= 800.0);

        state.handle_switch_toggle(Switch::Lid, SwitchState::Off);
        assert!(!state.input_ext.lid_closed);
        assert_eq!(state.clamp_to_outputs((100.0, 100.0).into()).x, 100.0);

        // TabletMode switch records state cleanly.
        state.handle_switch_toggle(Switch::TabletMode, SwitchState::On);
        assert!(state.input_ext.tablet_mode);
        state.handle_switch_toggle(Switch::TabletMode, SwitchState::Off);
        assert!(!state.input_ext.tablet_mode);

        // Standalone laptop (single internal output) attempts lock on lid close.
        state.output_layout = None;
        state.space.unmap_output(&external);
        state.active_workspace = 0;
        assert!(!state.has_external_output());
        state.handle_switch_toggle(Switch::Lid, SwitchState::On);
        assert!(state.input_ext.lid_closed);
        // Clean up the locker and marker created by this direct compositor probe.
        if state.session_lock.active {
            state.session_lock.active = false;
            state.session_lock.pid = None;
            if let Ok(rt) = std::env::var("XDG_RUNTIME_DIR") {
                let _ = std::fs::remove_file(
                    std::path::Path::new(&rt)
                        .join("knave")
                        .join(format!("locked-{}", std::process::id())),
                );
            }
            for (_, mut child) in state.children.drain(..) {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        state.handle_switch_toggle(Switch::Lid, SwitchState::Off);
        assert!(!state.input_ext.lid_closed);
    }
}
