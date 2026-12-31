//! The state shared by every event-loop callback.

use std::{
    ffi::OsString,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use smithay::{
    desktop::{Space, Window},
    input::{SeatHandler, SeatState, keyboard::KeyboardHandle},
    reexports::{
        calloop::{
            EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction, RegistrationToken,
            generic::Generic,
            timer::{TimeoutAction, Timer},
        },
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            Display, DisplayHandle, Resource,
            backend::{ClientData, ClientId, DisconnectReason},
        },
    },
    wayland::{
        compositor::{CompositorClientState, CompositorState},
        cursor_shape::CursorShapeManagerState,
        fractional_scale::FractionalScaleManagerState,
        keyboard_shortcuts_inhibit::{
            KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitorSeat,
        },
        output::OutputManagerState,
        selection::{
            data_device::{DataDeviceState, set_data_device_focus},
            ext_data_control,
            primary_selection::{PrimarySelectionState, set_primary_focus},
            wlr_data_control,
        },
        shell::xdg::XdgShellState,
        shm::ShmState,
        socket::ListeningSocketSource,
        viewporter::ViewporterState,
        xwayland_shell::XWaylandShellState,
    },
    xwayland::X11Wm,
};

use crate::config::RuntimeConfig;
use crate::cursor::CursorState;
use crate::dispatch::Dispatch;
use crate::workspaces::Workspace;
use knave_desktop_api::XWaylandStatus;

/// All mutable compositor state lives here.
///
/// Keeping this in one ordinary struct is intentional. `calloop` passes a
/// mutable reference to it into callbacks, so the first version does not need
/// `Arc<Mutex<_>>` for its own state.
pub struct Villain {
    pub(crate) idle: crate::idle::Idle,
    pub(crate) session_lock: crate::session_lock::Lock,
    pub(crate) night_light: crate::night_light::NightLight,
    pub(crate) appearance_renderer: crate::appearance::render::EffectsRenderer,

    pub(crate) capture: crate::capture::CaptureState,
    pub(crate) gestures: crate::gestures::Gestures,
    pub(crate) workspace_motion: crate::workspace_motion::WorkspaceMotion,
    pub(crate) overview_motion: crate::overview_motion::OverviewMotion,
    pub(crate) screenshot: crate::screenshot::ScreenshotState,
    pub(crate) toplevel_managers: Vec<crate::foreign_toplevel::Subscription>,
    pub(crate) foreign_toplevel_state:
        smithay::wayland::foreign_toplevel_list::ForeignToplevelListState,
    pub(crate) ext_workspace: crate::ext_workspace::ExtWorkspaceState,
    pub(crate) output_mgmt: crate::output_management::OutputManagementState,
    pub(crate) output_power: crate::output_power::OutputPowerState,
    pub(crate) gamma_control: crate::gamma_control::GammaControlState,
    pub(crate) game_mode: crate::game_mode::GameModeState,
    pub(crate) tearing_control: crate::tearing_control::TearingControlState,
    pub(crate) color_mgmt: crate::color_management::ColorManagementState,
    pub(crate) color_pipeline: crate::color_pipeline::ColorPipeline,
    pub(crate) security_context: crate::security_context::SecurityContextTracker,
    pub(crate) input_method: crate::input_method::InputMethodState,
    pub(crate) xdg_foreign_state: smithay::wayland::xdg_foreign::XdgForeignState,
    pub(crate) xdg_activation_state: smithay::wayland::xdg_activation::XdgActivationState,
    #[allow(dead_code)]
    pub(crate) xdg_dialog_state: smithay::wayland::shell::xdg::dialog::XdgDialogState,
    #[allow(dead_code)]
    pub(crate) xdg_toplevel_icon_state: smithay::wayland::xdg_toplevel_icon::XdgToplevelIconManager,
    pub(crate) drm_syncobj_state: Option<smithay::wayland::drm_syncobj::DrmSyncobjState>,
    pub tty: Option<crate::tty::Tty>,
    pub winit: Option<crate::render::Winit>,
    pub dmabuf_state: smithay::wayland::dmabuf::DmabufState,
    pub display_handle: DisplayHandle,
    pub socket_name: OsString,
    pub start_time: Instant,
    pub loop_signal: LoopSignal,
    pub(crate) ipc_server: crate::ipc::IpcServer,
    pub(crate) desktop_state_dirty: bool,
    pub config: RuntimeConfig,
    pub(crate) global_keybinds: crate::keybinds::KeybindRegistry,

    /// The desktop plane: windows are mapped here and later rendered here.
    pub space: Space<Window>,

    // Protocol state is kept separate because each Smithay handler owns one
    // protocol's bookkeeping and exposes it through a trait implementation.
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub xdg_decoration_state: smithay::wayland::shell::xdg::decoration::XdgDecorationState,
    pub layer_shell_state: smithay::wayland::shell::wlr_layer::WlrLayerShellState,
    pub shell_surfaces: Vec<crate::layer_shell::ShellSurface>,
    pub(crate) drag_marker_ids: [smithay::backend::renderer::element::Id; 2],
    pub overview_backdrop_id: smithay::backend::renderer::element::Id,
    pub(crate) pending_overview_panes: Option<Vec<knave_desktop_api::OverviewPane>>,
    pub overview_panes: Vec<knave_desktop_api::OverviewPane>,
    pub overview_visible: bool,
    pub(crate) overview_reopen_pending: bool,
    pub popups: smithay::desktop::PopupManager,
    pub xwayland_shell_state: XWaylandShellState,
    pub xwm: Option<X11Wm>,
    pub(crate) x_recovery: crate::xwayland::Recovery,
    pub xwayland_display: Option<u32>,
    pub xwayland_status: XWaylandStatus,
    pub owns_session: bool,
    pub(crate) activation: crate::session::ActivationWorker,
    pub shm_state: ShmState,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub wlr_data_control_state: wlr_data_control::DataControlState,
    pub ext_data_control_state: ext_data_control::DataControlState,
    pub keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState,
    pub virtual_keyboard_manager_state:
        smithay::wayland::virtual_keyboard::VirtualKeyboardManagerState,
    pub(crate) virtual_keyboard_allowed: Arc<AtomicBool>,
    pub(crate) virtual_keymap: crate::virtual_keyboard::VirtualKeymapState,
    pub virtual_pointer_manager_state:
        smithay::wayland::virtual_pointer::VirtualPointerManagerState,
    pub(crate) virtual_pointer_allowed: Arc<AtomicBool>,
    #[allow(dead_code)]
    pub cursor_shape_state: CursorShapeManagerState,
    #[allow(dead_code)]
    pub output_manager_state: OutputManagerState,
    pub fractional_scale_manager_state: FractionalScaleManagerState,
    pub viewporter_state: ViewporterState,
    pub fractional_scale_surfaces: Vec<
        smithay::reexports::wayland_server::Weak<
            smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
        >,
    >,

    // XDG shell dispatch needs to know what a compositor considers a seat,
    // even before Villain creates real keyboard or pointer devices.
    pub seat_state: SeatState<Self>,
    pub seat: smithay::input::Seat<Self>,
    pub keyboard: KeyboardHandle<Self>,
    pub pointer: smithay::input::pointer::PointerHandle<Self>,
    pub(crate) last_pointer_motion_focus: Option<crate::pointer_capture::SurfaceFocus>,
    pub(crate) input_ext: crate::tablet_touch::InputExtState,
    pub pointer_location: smithay::utils::Point<f64, smithay::utils::Logical>,
    pub cursor: CursorState,
    pub workspaces: Vec<Workspace>,
    pub unmanaged_x11_windows: Vec<crate::xwayland::UnmanagedWindow>,
    pub active_workspace: usize,
    pub(crate) output_layout: Option<crate::output_layout::OutputLayout>,
    pub(crate) last_workspace: Option<usize>,
    pub next_window_id: u64,
    pub output_size: smithay::utils::Size<i32, smithay::utils::Logical>,
    pub children: Vec<(usize, std::process::Child)>,
    pub suppressed_keys: std::collections::HashSet<smithay::input::keyboard::Keycode>,
    pub pending_modifier: Option<(smithay::backend::input::Keycode, Dispatch)>,
    pub active_global_shortcuts:
        std::collections::HashMap<smithay::input::keyboard::Keycode, (String, String, String)>,
    pub host_focused: bool,
    pub split_drag_active: bool,
    pub(crate) interaction: Option<crate::window_grab::Interaction>,
    pub(crate) interaction_cleanup_pending: bool,
    pub(crate) swallowed_buttons: std::collections::HashSet<u32>,
    pub pressed_buttons: std::collections::HashSet<u32>,
    pub(crate) titlebar_click: Option<(
        knave_desktop_api::WindowId,
        u32,
        smithay::utils::Point<f64, smithay::utils::Logical>,
    )>,
    pub repaint_needed: bool,
    pub frame_clock: crate::frame_clock::FrameClock,
    cursor_timer_token: Option<RegistrationToken>,
    heap_trim_timer_token: Option<RegistrationToken>,
    pub(crate) loop_handle: LoopHandle<'static, Self>,
}

impl Villain {
    /// Create compositor state and register its Wayland globals from the runtime config.
    pub fn new(
        event_loop: &mut EventLoop<'static, Self>,
        display: Display<Self>,
        config: RuntimeConfig,
    ) -> Self {
        let display_handle = display.handle();
        let socket_name = init_wayland_listener(display, event_loop);
        let ipc_server = crate::ipc::init(event_loop, &socket_name).expect("initialize IPC server");
        // GTK only exposes a default GdkSeat after it has both wl_seat and
        // wl_data_device_manager. Advertise the selection manager first so
        // clients can construct a complete seat as globals arrive.
        let data_device_state = DataDeviceState::new::<Self>(&display_handle);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&display_handle);
        let wlr_data_control_state = wlr_data_control::DataControlState::new::<Self, _>(
            &display_handle,
            Some(&primary_selection_state),
            crate::security_context::is_untrusted_allowed,
        );
        let ext_data_control_state = ext_data_control::DataControlState::new::<Self, _>(
            &display_handle,
            Some(&primary_selection_state),
            crate::security_context::is_untrusted_allowed,
        );
        let virtual_keyboard_allowed =
            Arc::new(AtomicBool::new(config.input.allow_virtual_keyboard));
        let virtual_keyboard_policy = Arc::clone(&virtual_keyboard_allowed);
        let virtual_keyboard_manager_state =
            smithay::wayland::virtual_keyboard::VirtualKeyboardManagerState::new::<Self, _>(
                &display_handle,
                move |client| {
                    crate::security_context::is_untrusted_allowed(client)
                        && virtual_keyboard_policy.load(Ordering::Relaxed)
                },
            );
        let virtual_pointer_allowed = Arc::new(AtomicBool::new(config.input.allow_virtual_pointer));
        let virtual_pointer_policy = Arc::clone(&virtual_pointer_allowed);
        let virtual_pointer_manager_state =
            smithay::wayland::virtual_pointer::VirtualPointerManagerState::new::<Self, _>(
                &display_handle,
                move |client| {
                    crate::security_context::is_untrusted_allowed(client)
                        && virtual_pointer_policy.load(Ordering::Relaxed)
                },
            );
        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&display_handle, "villain");
        let keyboard = seat
            .add_keyboard(Default::default(), 200, 25)
            .expect("initialize keyboard");
        let pointer = seat.add_pointer();
        let initial_workspace_count = (config.workspace.predefined as usize + 1).max(2);

        crate::foreign_toplevel::init(&display_handle);
        crate::capture::init(&display_handle);
        smithay::wayland::pointer_gestures::PointerGesturesState::new::<Self>(&display_handle);
        smithay::wayland::relative_pointer::RelativePointerManagerState::new::<Self>(
            &display_handle,
        );
        smithay::wayland::pointer_constraints::PointerConstraintsState::new::<Self>(
            &display_handle,
        );
        let input_ext = crate::tablet_touch::InputExtState::new(&display_handle);
        Self {
            idle: crate::idle::Idle::new(&display_handle, event_loop.handle()),
            session_lock: crate::session_lock::Lock::new(&display_handle),
            toplevel_managers: Vec::new(),
            foreign_toplevel_state:
                smithay::wayland::foreign_toplevel_list::ForeignToplevelListState::new_with_filter::<
                    Self,
                >(
                    &display_handle,
                    crate::security_context::is_untrusted_allowed,
                ),
            ext_workspace: crate::ext_workspace::ExtWorkspaceState::new(&display_handle),
            output_mgmt: crate::output_management::OutputManagementState::new(&display_handle),
            output_power: crate::output_power::OutputPowerState::new(&display_handle),
            gamma_control: crate::gamma_control::GammaControlState::new(&display_handle),
            game_mode: crate::game_mode::GameModeState::new(&display_handle),
            tearing_control: crate::tearing_control::TearingControlState::new(&display_handle),
            color_mgmt: crate::color_management::ColorManagementState::new(&display_handle),
            color_pipeline: Default::default(),
            security_context: crate::security_context::SecurityContextTracker::new(&display_handle),
            input_method: crate::input_method::InputMethodState::new(&display_handle),
            xdg_foreign_state: crate::xdg_foreign::init(&display_handle),
            xdg_activation_state: crate::xdg_activation::init(&display_handle),
            xdg_dialog_state: crate::xdg_dialog::init(&display_handle),
            xdg_toplevel_icon_state: crate::xdg_toplevel_icon::init(&display_handle),
            drm_syncobj_state: None,
            appearance_renderer: Default::default(),
            night_light: Default::default(),

            capture: crate::capture::CaptureState::default(),
            screenshot: crate::screenshot::ScreenshotState::default(),
            gestures: Default::default(),
            workspace_motion: Default::default(),
            overview_motion: Default::default(),
            tty: None,
            winit: None,
            dmabuf_state: smithay::wayland::dmabuf::DmabufState::new(),
            display_handle: display_handle.clone(),
            socket_name,
            start_time: Instant::now(),
            loop_signal: event_loop.get_signal(),
            ipc_server,
            desktop_state_dirty: true,
            config,
            global_keybinds: crate::keybinds::KeybindRegistry::empty(),
            space: Space::default(),
            compositor_state: CompositorState::new::<Self>(&display_handle),
            layer_shell_state:
                smithay::wayland::shell::wlr_layer::WlrLayerShellState::new_with_filter::<Self, _>(
                    &display_handle,
                    crate::security_context::is_untrusted_allowed,
                ),
            shell_surfaces: Vec::new(),
            drag_marker_ids: std::array::from_fn(|_| {
                smithay::backend::renderer::element::Id::new()
            }),
            overview_backdrop_id: smithay::backend::renderer::element::Id::new(),
            pending_overview_panes: None,
            overview_panes: Vec::new(),
            overview_visible: false,
            overview_reopen_pending: false,
            popups: Default::default(),
            // Advertise only policy that Villain currently implements. Close
            // is a compositor-to-client event, not a WM capability.
            xdg_shell_state: XdgShellState::new_with_capabilities::<Self>(
                &display_handle,
                [
                    xdg_toplevel::WmCapabilities::Minimize,
                    xdg_toplevel::WmCapabilities::Maximize,
                    xdg_toplevel::WmCapabilities::Fullscreen,
                ],
            ),
            xdg_decoration_state: smithay::wayland::shell::xdg::decoration::XdgDecorationState::new::<
                Self,
            >(&display_handle),
            xwayland_shell_state: XWaylandShellState::new::<Self>(&display_handle),
            xwm: None,
            x_recovery: Default::default(),
            xwayland_display: None,
            xwayland_status: XWaylandStatus::Starting,
            owns_session: false,
            activation: crate::session::ActivationWorker::new(),
            shm_state: ShmState::new::<Self>(
                &display_handle,
                vec![smithay::reexports::wayland_server::protocol::wl_shm::Format::Abgr8888],
            ),
            data_device_state,
            primary_selection_state,
            wlr_data_control_state,
            ext_data_control_state,
            keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState::new::<Self>(
                &display_handle,
            ),
            virtual_keyboard_manager_state,
            virtual_keyboard_allowed,
            virtual_keymap: Default::default(),
            virtual_pointer_manager_state,
            virtual_pointer_allowed,
            cursor_shape_state: CursorShapeManagerState::new::<Self>(&display_handle),
            output_manager_state: OutputManagerState::new_with_xdg_output::<Self>(&display_handle),
            fractional_scale_manager_state: FractionalScaleManagerState::new::<Self>(
                &display_handle,
            ),
            viewporter_state: ViewporterState::new::<Self>(&display_handle),
            fractional_scale_surfaces: Vec::new(),
            seat_state,
            seat,
            keyboard,
            pointer,
            last_pointer_motion_focus: None,
            input_ext,
            pointer_location: (0.0, 0.0).into(),
            cursor: CursorState::new(),
            workspaces: std::iter::repeat_with(Workspace::default)
                .take(initial_workspace_count)
                .collect(),
            unmanaged_x11_windows: Vec::new(),
            active_workspace: 0,
            output_layout: None,
            last_workspace: None,
            next_window_id: 1,
            output_size: (800, 600).into(),
            children: Vec::new(),
            suppressed_keys: Default::default(),
            pending_modifier: None,
            active_global_shortcuts: Default::default(),
            host_focused: true,
            split_drag_active: false,
            interaction: None,
            interaction_cleanup_pending: false,
            swallowed_buttons: Default::default(),
            pressed_buttons: Default::default(),
            titlebar_click: None,
            repaint_needed: true,
            frame_clock: Default::default(),
            cursor_timer_token: None,
            heap_trim_timer_token: None,
            loop_handle: event_loop.handle(),
        }
    }

    pub fn request_repaint(&mut self) {
        self.repaint_needed = true;
    }

    pub fn output_scale_for(&self, output: &smithay::output::Output) -> f64 {
        let scale = output.current_scale().fractional_scale();
        if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            self.config.output_scale
        }
    }

    pub fn workspace_output_scale(&self, workspace: usize) -> f64 {
        self.output_for_workspace(workspace)
            .map_or(self.config.output_scale, |output| {
                self.output_scale_for(output)
            })
    }

    pub fn output_scale_for_surface(
        &self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) -> f64 {
        if let Some(window) = self.window_for_surface(surface)
            && let Some(workspace) = self.workspace_for_window(&window)
        {
            return self.workspace_output_scale(workspace);
        }
        if let Some(entry) = self
            .shell_surfaces
            .iter()
            .find(|entry| entry.layer.wl_surface() == surface)
        {
            return self.output_scale_for(&entry.output);
        }
        self.space
            .outputs()
            .next()
            .map_or(self.config.output_scale, |output| {
                self.output_scale_for(output)
            })
    }

    pub fn apply_output_config(&mut self) {
        self.output_mgmt.clear_overrides();
        let scale = self.config.output_scale;
        let output_config = self.config.output.clone();
        let logical_size = if let Some(winit) = self.winit.as_mut() {
            Some(winit.set_layout(
                scale,
                &output_config,
                self.output_layout.as_ref(),
                &mut self.space,
            ))
        } else if let Some(tty) = self.tty.as_mut() {
            tty.set_layout(scale, &output_config, &mut self.space)
        } else {
            None
        };
        if let Some(size) = logical_size {
            let previous_size = self.output_size;
            if previous_size.w > 0 && previous_size.h > 0 && size.w > 0 && size.h > 0 {
                self.pointer_location = (
                    self.pointer_location.x * f64::from(size.w) / f64::from(previous_size.w),
                    self.pointer_location.y * f64::from(size.h) / f64::from(previous_size.h),
                )
                    .into();
            }
            self.output_size = size;
            self.pointer_location = self.clamp_to_outputs(self.pointer_location);
            self.relayout_active_workspace();
            crate::screenshot::cancel(self, true);
            self.overview_panes.clear();
            self.pending_overview_panes = None;
            self.publish_output_scale();
            crate::output_management::notify_changed(self);
            self.request_repaint();
        }
    }

    pub(crate) fn publish_output_scale(&mut self) {
        let scales: Vec<_> = self
            .fractional_scale_surfaces
            .iter()
            .filter_map(|weak| {
                let surface = weak.upgrade().ok()?;
                Some((surface.clone(), self.output_scale_for_surface(&surface)))
            })
            .collect();
        self.fractional_scale_surfaces
            .retain(|weak| weak.upgrade().is_ok());
        for (surface, scale) in scales {
            smithay::wayland::compositor::with_states(&surface, |states| {
                smithay::wayland::fractional_scale::with_fractional_scale(states, |fractional| {
                    fractional.set_preferred_scale(scale);
                });
            });
        }
    }

    /// Schedule exactly one future wake-up for an animated server cursor.
    /// Removes any pending timer instead of letting superseded timers wake the loop.
    pub fn schedule_cursor_frame(&mut self, delay: Option<std::time::Duration>) {
        if let Some(token) = self.cursor_timer_token.take() {
            self.loop_handle.remove(token);
        }
        let Some(delay) = delay else {
            return;
        };
        match self
            .loop_handle
            .insert_source(Timer::from_duration(delay), move |_, _, state| {
                state.cursor_timer_token = None;
                state.request_repaint();
                TimeoutAction::Drop
            }) {
            Ok(token) => self.cursor_timer_token = Some(token),
            Err(error) => tracing::warn!(%error, "could not schedule cursor animation frame"),
        }
    }

    /// Returns memory freed by closing windows once their buffers have been
    /// dropped. Newer requests replace older timers, so closing several
    /// windows trims once. Overview hides do not trim: a reopen would fault
    /// the freed pages back in while building its first frame.
    pub(crate) fn schedule_heap_trim(&mut self) {
        if let Some(token) = self.heap_trim_timer_token.take() {
            self.loop_handle.remove(token);
        }
        match self.loop_handle.insert_source(
            Timer::from_duration(std::time::Duration::from_secs(1)),
            move |_, _, state| {
                state.heap_trim_timer_token = None;
                crate::heap::trim();
                TimeoutAction::Drop
            },
        ) {
            Ok(token) => self.heap_trim_timer_token = Some(token),
            Err(error) => tracing::debug!(%error, "could not schedule heap trim"),
        }
    }

    pub(crate) fn apply_keyboard(
        &mut self,
        next: &knave_config::KeyboardConfig,
    ) -> Result<(), String> {
        let old = &self.config.keyboard;
        let keyboard = self.keyboard.clone();
        if old.layout != next.layout || old.variant != next.variant || old.options != next.options {
            crate::virtual_keyboard::restore_seat_keymap(self);
            keyboard
                .set_xkb_config(
                    self,
                    smithay::input::keyboard::XkbConfig {
                        layout: &next.layout,
                        variant: &next.variant,
                        options: (!next.options.is_empty()).then(|| next.options.clone()),
                        ..Default::default()
                    },
                )
                .map_err(|e| format!("invalid keyboard map: {e}"))?;
        }
        keyboard.change_repeat_info(next.repeat_rate.into(), next.repeat_delay_ms.into());
        Ok(())
    }

    /// Called after each batch of input, Wayland, IPC, DRM, or timer events.
    pub fn render_if_needed(&mut self) {
        // DRM outputs keep per-CRTC damage beyond the shared repaint flag.
        if self.tty.is_some() {
            crate::tty::render_if_needed(self);
            return;
        }
        if !self.repaint_needed {
            return;
        }
        if let Some(winit) = self.winit.as_mut() {
            winit.request_redraw();
        }
    }
}

impl SeatHandler for Villain {
    type KeyboardFocus = crate::focus::KeyboardFocus;
    type PointerFocus = smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
    type TouchFocus = smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn led_state_changed(
        &mut self,
        _seat: &smithay::input::Seat<Self>,
        led_state: smithay::input::keyboard::LedState,
    ) {
        if let Some(tty) = self.tty.as_mut() {
            tty.update_keyboard_leds(smithay::reexports::input::Led::from(led_state));
        }
    }

    fn cursor_image(
        &mut self,
        _seat: &smithay::input::Seat<Self>,
        image: smithay::input::pointer::CursorImageStatus,
    ) {
        self.cursor.set_image(image, self.start_time.elapsed());
        self.request_repaint();
    }

    fn focus_changed(
        &mut self,
        seat: &smithay::input::Seat<Self>,
        focused: Option<&Self::KeyboardFocus>,
    ) {
        self.desktop_state_dirty = true;
        self.request_repaint();
        let client = focused.and_then(|focus| {
            smithay::wayland::seat::WaylandFocus::wl_surface(focus)
                .and_then(|surface| surface.client())
        });
        set_data_device_focus(&self.display_handle, seat, client.clone());
        set_primary_focus(&self.display_handle, seat, client);

        // Keyboard-shortcuts inhibitors activate once, when their surface
        // first takes keyboard focus. The protocol reserves the `inactive`
        // event for the compositor explicitly disabling an inhibitor: focus
        // loss, unmapping and destruction only make inhibition temporarily
        // irrelevant, so Villain never emits `inactive` across focus changes
        // and gates key interception on the focused surface instead
        // (keybinds::shortcuts_inhibited).
        let surface = focused
            .and_then(smithay::wayland::seat::WaylandFocus::wl_surface)
            .and_then(|surface| seat.keyboard_shortcuts_inhibitor_for_surface(&surface));
        if let Some(inhibitor) = surface
            && !inhibitor.is_active()
        {
            inhibitor.activate();
        }
    }
}

impl smithay::input::tablet::TabletSeatHandler for Villain {
    type ToolFocus = smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

    fn tablet_tool_image(
        &mut self,
        _tool: &smithay::backend::input::TabletToolDescriptor,
        image: smithay::input::pointer::CursorImageStatus,
    ) {
        self.cursor.set_image(image, self.start_time.elapsed());
        self.request_repaint();
    }
}

/// Data attached to each connected client.
///
/// Smithay needs this because compositor state is associated with a client,
/// not only with the global compositor state.
#[derive(Default)]
pub struct ClientState {
    pub(crate) locker: bool,
    pub(crate) security_context: Option<smithay::wayland::security_context::SecurityContext>,
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}

    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

fn init_wayland_listener(
    display: Display<Villain>,
    event_loop: &mut EventLoop<Villain>,
) -> OsString {
    let listening_socket = ListeningSocketSource::new_auto().expect("create Wayland socket");
    let socket_name = listening_socket.socket_name().to_os_string();
    let loop_handle = event_loop.handle();

    loop_handle
        .insert_source(listening_socket, move |client_stream, _, state| {
            if let Err(error) = state
                .display_handle
                .insert_client(client_stream, Arc::new(ClientState::default()))
            {
                tracing::warn!(%error, "could not accept Wayland client");
            }
        })
        .expect("register Wayland socket");

    loop_handle
        .insert_source(
            Generic::new(display, Interest::READ, Mode::Level),
            move |_, display, state| {
                // The Display is owned by this event source for the lifetime
                // of the event loop. calloop gives us a mutable source value.
                unsafe { display.get_mut().dispatch_clients(state) }?;
                Ok(PostAction::Continue)
            },
        )
        .expect("register Wayland display");

    socket_name
}
