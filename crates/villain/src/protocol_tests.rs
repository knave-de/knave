//! End-to-end Wayland protocol tests against a headless Villain instance.

use std::{
    collections::{HashMap, HashSet},
    os::unix::net::{UnixListener, UnixStream},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use smithay::{
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{calloop::EventLoop, wayland_server::Display},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalList, GlobalListContents, registry_queue_init},
    protocol::{wl_compositor, wl_output, wl_registry, wl_seat, wl_surface},
};
use wayland_protocols::{
    ext::workspace::v1::client::{
        ext_workspace_group_handle_v1, ext_workspace_handle_v1, ext_workspace_manager_v1,
    },
    wp::{
        alpha_modifier::v1::client::{wp_alpha_modifier_surface_v1, wp_alpha_modifier_v1},
        color_management::v1::client::{
            wp_color_management_output_v1, wp_color_management_surface_feedback_v1,
            wp_color_management_surface_v1, wp_color_manager_v1,
            wp_image_description_creator_icc_v1, wp_image_description_creator_params_v1,
            wp_image_description_info_v1, wp_image_description_v1,
        },
        commit_timing::v1::client::{wp_commit_timer_v1, wp_commit_timing_manager_v1},
        content_type::v1::client::{wp_content_type_manager_v1, wp_content_type_v1},
        fifo::v1::client::{wp_fifo_manager_v1, wp_fifo_v1},
        security_context::v1::client::{wp_security_context_manager_v1, wp_security_context_v1},
        tearing_control::v1::client::{wp_tearing_control_manager_v1, wp_tearing_control_v1},
        text_input::zv3::client::{zwp_text_input_manager_v3, zwp_text_input_v3},
    },
    xdg::{
        activation::v1::client::{xdg_activation_token_v1, xdg_activation_v1},
        dialog::v1::client::{xdg_dialog_v1, xdg_wm_dialog_v1},
        foreign::zv2::client::{
            zxdg_exported_v2, zxdg_exporter_v2, zxdg_imported_v2, zxdg_importer_v2,
        },
        shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
    },
};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_manager_v2, zwp_input_method_v2,
};
use wayland_protocols_wlr::{
    gamma_control::v1::client::{zwlr_gamma_control_manager_v1, zwlr_gamma_control_v1},
    output_management::v1::client::{
        zwlr_output_configuration_head_v1, zwlr_output_configuration_v1, zwlr_output_head_v1,
        zwlr_output_manager_v1, zwlr_output_mode_v1,
    },
    output_power_management::v1::client::{zwlr_output_power_manager_v1, zwlr_output_power_v1},
};

use crate::state::{ClientState, Villain};

type Inspect = Box<dyn FnOnce(&mut Villain) + Send>;

#[derive(Default)]
struct TestClient {
    exported_handle: Option<String>,
    activation_token: Option<String>,
    workspace_ids: HashMap<String, ext_workspace_handle_v1::ExtWorkspaceHandleV1>,
    workspace_active: HashMap<String, bool>,
    workspace_done: bool,
    output_serial: Option<u32>,
    output_heads: Vec<zwlr_output_head_v1::ZwlrOutputHeadV1>,
    output_modes: Vec<zwlr_output_mode_v1::ZwlrOutputModeV1>,
    config_result: Option<&'static str>,
    power_modes: Vec<u32>,
    gamma_failed: bool,
    ime_activated: usize,
    text_input_entered: usize,
    text_input_committed: Vec<String>,
    cm_done: bool,
    cm_features: Vec<wp_color_manager_v1::Feature>,
    cm_ready_ids: Vec<u32>,
    cm_failed: usize,
    cm_info_tf: Option<wp_color_manager_v1::TransferFunction>,
    cm_info_primaries: Option<wp_color_manager_v1::Primaries>,
    cm_info_done: bool,
    cm_info_max_cll: Option<u32>,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for TestClient {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for TestClient {
    fn event(
        _: &mut Self,
        base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for TestClient {
    fn event(
        _: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
        }
    }
}

impl Dispatch<zxdg_exported_v2::ZxdgExportedV2, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &zxdg_exported_v2::ZxdgExportedV2,
        event: zxdg_exported_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_exported_v2::Event::Handle { handle } = event {
            state.exported_handle = Some(handle);
        }
    }
}

impl Dispatch<xdg_activation_token_v1::XdgActivationTokenV1, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &xdg_activation_token_v1::XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            state.activation_token = Some(token);
        }
    }
}

impl Dispatch<ext_workspace_manager_v1::ExtWorkspaceManagerV1, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &ext_workspace_manager_v1::ExtWorkspaceManagerV1,
        event: ext_workspace_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_workspace_manager_v1::Event::Done = event {
            state.workspace_done = true;
        }
    }

    wayland_client::event_created_child!(TestClient, ext_workspace_manager_v1::ExtWorkspaceManagerV1, [
        ext_workspace_manager_v1::EVT_WORKSPACE_GROUP_OPCODE => (ext_workspace_group_handle_v1::ExtWorkspaceGroupHandleV1, ()),
        ext_workspace_manager_v1::EVT_WORKSPACE_OPCODE => (ext_workspace_handle_v1::ExtWorkspaceHandleV1, ()),
    ]);
}

impl Dispatch<ext_workspace_handle_v1::ExtWorkspaceHandleV1, ()> for TestClient {
    fn event(
        state: &mut Self,
        handle: &ext_workspace_handle_v1::ExtWorkspaceHandleV1,
        event: ext_workspace_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_workspace_handle_v1::Event::Id { id } => {
                state.workspace_ids.insert(id, handle.clone());
            }
            ext_workspace_handle_v1::Event::State { state: ws_state } => {
                let id = state
                    .workspace_ids
                    .iter()
                    .find(|(_, h)| *h == handle)
                    .map(|(k, _)| k.clone());
                if let Some(id) = id
                    && let WEnum::Value(bits) = ws_state
                {
                    let active = bits.contains(ext_workspace_handle_v1::State::Active);
                    state.workspace_active.insert(id, active);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<zwlr_output_manager_v1::ZwlrOutputManagerV1, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &zwlr_output_manager_v1::ZwlrOutputManagerV1,
        event: zwlr_output_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_manager_v1::Event::Head { head } => state.output_heads.push(head),
            zwlr_output_manager_v1::Event::Done { serial } => state.output_serial = Some(serial),
            _ => {}
        }
    }

    wayland_client::event_created_child!(TestClient, zwlr_output_manager_v1::ZwlrOutputManagerV1, [
        zwlr_output_manager_v1::EVT_HEAD_OPCODE => (zwlr_output_head_v1::ZwlrOutputHeadV1, ()),
    ]);
}

impl Dispatch<zwlr_output_head_v1::ZwlrOutputHeadV1, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &zwlr_output_head_v1::ZwlrOutputHeadV1,
        event: zwlr_output_head_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_output_head_v1::Event::Mode { mode } = event {
            state.output_modes.push(mode);
        }
    }

    wayland_client::event_created_child!(TestClient, zwlr_output_head_v1::ZwlrOutputHeadV1, [
        zwlr_output_head_v1::EVT_MODE_OPCODE => (zwlr_output_mode_v1::ZwlrOutputModeV1, ()),
    ]);
}

impl Dispatch<zwlr_output_configuration_v1::ZwlrOutputConfigurationV1, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &zwlr_output_configuration_v1::ZwlrOutputConfigurationV1,
        event: zwlr_output_configuration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.config_result = Some(match event {
            zwlr_output_configuration_v1::Event::Succeeded => "succeeded",
            zwlr_output_configuration_v1::Event::Failed => "failed",
            zwlr_output_configuration_v1::Event::Cancelled => "cancelled",
            _ => "other",
        });
    }
}

impl Dispatch<zwlr_output_power_v1::ZwlrOutputPowerV1, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &zwlr_output_power_v1::ZwlrOutputPowerV1,
        event: zwlr_output_power_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_output_power_v1::Event::Mode {
            mode: WEnum::Value(mode),
        } = event
        {
            state.power_modes.push(mode as u32);
        }
    }
}

impl Dispatch<zwlr_gamma_control_v1::ZwlrGammaControlV1, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &zwlr_gamma_control_v1::ZwlrGammaControlV1,
        event: zwlr_gamma_control_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_gamma_control_v1::Event::Failed = event {
            state.gamma_failed = true;
        }
    }
}

impl Dispatch<zwp_input_method_v2::ZwpInputMethodV2, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &zwp_input_method_v2::ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_input_method_v2::Event::Activate = event {
            state.ime_activated += 1;
        }
    }
}

impl Dispatch<zwp_text_input_v3::ZwpTextInputV3, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &zwp_text_input_v3::ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_text_input_v3::Event::Enter { .. } => state.text_input_entered += 1,
            zwp_text_input_v3::Event::CommitString { text: Some(text) } => {
                state.text_input_committed.push(text);
            }
            _ => {}
        }
    }
}

delegate_noop!(TestClient: ignore wl_compositor::WlCompositor);
delegate_noop!(TestClient: ignore wl_surface::WlSurface);
delegate_noop!(TestClient: ignore wl_seat::WlSeat);
delegate_noop!(TestClient: ignore wl_output::WlOutput);
delegate_noop!(TestClient: ignore xdg_toplevel::XdgToplevel);
delegate_noop!(TestClient: ignore xdg_wm_dialog_v1::XdgWmDialogV1);
delegate_noop!(TestClient: ignore xdg_dialog_v1::XdgDialogV1);
delegate_noop!(TestClient: ignore zxdg_exporter_v2::ZxdgExporterV2);
delegate_noop!(TestClient: ignore zxdg_importer_v2::ZxdgImporterV2);
delegate_noop!(TestClient: ignore zxdg_imported_v2::ZxdgImportedV2);
delegate_noop!(TestClient: ignore xdg_activation_v1::XdgActivationV1);
delegate_noop!(TestClient: ignore wp_security_context_manager_v1::WpSecurityContextManagerV1);
delegate_noop!(TestClient: ignore wp_security_context_v1::WpSecurityContextV1);
delegate_noop!(TestClient: ignore ext_workspace_group_handle_v1::ExtWorkspaceGroupHandleV1);
delegate_noop!(TestClient: ignore zwlr_output_mode_v1::ZwlrOutputModeV1);
delegate_noop!(TestClient: ignore zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1);
delegate_noop!(TestClient: ignore zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1);
delegate_noop!(TestClient: ignore zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1);
delegate_noop!(TestClient: ignore zwp_text_input_manager_v3::ZwpTextInputManagerV3);
delegate_noop!(TestClient: ignore zwp_input_method_manager_v2::ZwpInputMethodManagerV2);

fn run_with_villain<F>(f: F)
where
    F: FnOnce(UnixStream, UnixStream, mpsc::Sender<Inspect>) + Send + 'static,
{
    let mut event_loop = EventLoop::try_new().unwrap();
    let cfg_path = std::env::temp_dir().join(format!(
        "villain-protocol-test-{}-{}.toml",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::write(&cfg_path, "").unwrap();
    let config = crate::config::RuntimeConfig::load_from(cfg_path.clone()).unwrap();
    let _ = std::fs::remove_file(&cfg_path);
    let mut state = Villain::new(&mut event_loop, Display::new().unwrap(), config);
    let output = Output::new(
        "TEST-1".into(),
        PhysicalProperties {
            size: (300, 200).into(),
            subpixel: Subpixel::Unknown,
            make: "Test".into(),
            model: "Headless".into(),
            serial_number: "001".into(),
        },
    );
    let mode = Mode {
        size: (800, 600).into(),
        refresh: 60_000,
    };
    output.change_current_state(
        Some(mode),
        Some(smithay::utils::Transform::Normal),
        Some(Scale::Fractional(1.0)),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);
    output.create_global::<Villain>(&state.display_handle);
    state.space.map_output(&output, (0, 0));
    state.output_size = (800, 600).into();

    let (server_a, client_a) = UnixStream::pair().unwrap();
    let (server_b, client_b) = UnixStream::pair().unwrap();
    state
        .display_handle
        .insert_client(server_a, Arc::new(ClientState::default()))
        .unwrap();
    state
        .display_handle
        .insert_client(server_b, Arc::new(ClientState::default()))
        .unwrap();

    let (sender, requests) = mpsc::channel::<Inspect>();
    let worker = std::thread::spawn(move || f(client_a, client_b, sender));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !worker.is_finished() {
        assert!(Instant::now() < deadline, "protocol test timed out");
        event_loop
            .dispatch(Duration::from_millis(5), &mut state)
            .unwrap();
        while let Ok(task) = requests.try_recv() {
            task(&mut state);
        }
        state.space.refresh();
        state.publish_desktop_state();
        let _ = state.display_handle.flush_clients();
    }
    worker.join().unwrap();
}

fn inspect(sender: &mpsc::Sender<Inspect>, f: impl FnOnce(&mut Villain) + Send + 'static) {
    let (done_tx, done_rx) = mpsc::channel();
    sender
        .send(Box::new(move |state| {
            f(state);
            let _ = done_tx.send(());
        }))
        .unwrap();
    done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
}

fn global_names(globals: &GlobalList) -> HashSet<String> {
    globals
        .contents()
        .with_list(|list| list.iter().map(|g| g.interface.clone()).collect())
}

fn connect(stream: UnixStream) -> (GlobalList, EventQueue<TestClient>, QueueHandle<TestClient>) {
    let conn = Connection::from_socket(stream).unwrap();
    let (globals, queue) = registry_queue_init::<TestClient>(&conn).unwrap();
    let qh = queue.handle();
    (globals, queue, qh)
}

#[test]
fn security_context_blocks_privileged_globals_for_sandboxed_clients() {
    run_with_villain(|client_a, _, sender| {
        let (globals_trusted, mut queue_trusted, qh_trusted) = connect(client_a);
        let mut trusted = TestClient::default();
        let trusted_names = global_names(&globals_trusted);

        for privileged in [
            "wp_security_context_manager_v1",
            "zwlr_data_control_manager_v1",
            "ext_data_control_manager_v1",
            "zwlr_layer_shell_v1",
            "zwlr_foreign_toplevel_manager_v1",
            "ext_foreign_toplevel_list_v1",
            "ext_image_copy_capture_manager_v1",
            "zwlr_output_manager_v1",
            "zwlr_output_power_manager_v1",
            "zwlr_gamma_control_manager_v1",
            "ext_workspace_manager_v1",
            "zwp_input_method_manager_v2",
        ] {
            assert!(
                trusted_names.contains(privileged),
                "trusted client missing {privileged}"
            );
        }

        let sec_mgr: wp_security_context_manager_v1::WpSecurityContextManagerV1 =
            globals_trusted.bind(&qh_trusted, 1..=1, ()).unwrap();
        let dir = std::env::temp_dir().join(format!("villain-secctx-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock_path = dir.join("sandbox.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        let (close_server, _close_client) = UnixStream::pair().unwrap();

        let sec_ctx = sec_mgr.create_listener(
            std::os::fd::AsFd::as_fd(&listener),
            std::os::fd::AsFd::as_fd(&close_server),
            &qh_trusted,
            (),
        );
        sec_ctx.set_sandbox_engine("test-sandbox".into());
        sec_ctx.set_app_id("org.example.Sandboxed".into());
        sec_ctx.commit();
        queue_trusted.roundtrip(&mut trusted).unwrap();
        // Give the event loop a tick to register the new listener source.
        inspect(&sender, |_| {});

        let sandbox_stream = UnixStream::connect(&sock_path).unwrap();
        let (globals_sandbox, _, _) = connect(sandbox_stream);
        let sandbox_names = global_names(&globals_sandbox);

        // Normal app protocols remain visible.
        for normal in [
            "wl_compositor",
            "xdg_wm_base",
            "xdg_wm_dialog_v1",
            "xdg_activation_v1",
            "zxdg_exporter_v2",
            "zxdg_importer_v2",
            "zwp_text_input_manager_v3",
            "xdg_toplevel_icon_manager_v1",
        ] {
            assert!(
                sandbox_names.contains(normal),
                "sandboxed client missing normal protocol {normal}"
            );
        }

        // Privileged globals are strictly hidden.
        for blocked in [
            "wp_security_context_manager_v1",
            "zwlr_data_control_manager_v1",
            "ext_data_control_manager_v1",
            "zwp_virtual_keyboard_manager_v1",
            "zwlr_virtual_pointer_manager_v1",
            "zwp_input_method_manager_v2",
            "zwlr_layer_shell_v1",
            "zwlr_foreign_toplevel_manager_v1",
            "ext_foreign_toplevel_list_v1",
            "ext_output_image_capture_source_manager_v1",
            "ext_foreign_toplevel_image_capture_source_manager_v1",
            "ext_image_copy_capture_manager_v1",
            "knave_workspace_capture_manager_v1",
            "zwlr_output_manager_v1",
            "zwlr_output_power_manager_v1",
            "zwlr_gamma_control_manager_v1",
            "ext_workspace_manager_v1",
            "ext_session_lock_manager_v1",
        ] {
            assert!(
                !sandbox_names.contains(blocked),
                "sandboxed client must not see {blocked}"
            );
        }

        drop(_close_client);
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn xdg_dialog_foreign_and_activation_manage_windows_correctly() {
    run_with_villain(|client_a, client_b, sender| {
        let (globals_a, mut queue_a, qh_a) = connect(client_a);
        let (globals_b, mut queue_b, qh_b) = connect(client_b);
        let mut a = TestClient::default();
        let mut b = TestClient::default();

        let comp_a: wl_compositor::WlCompositor = globals_a.bind(&qh_a, 1..=4, ()).unwrap();
        let wm_a: xdg_wm_base::XdgWmBase = globals_a.bind(&qh_a, 1..=6, ()).unwrap();
        let dialog_mgr_a: xdg_wm_dialog_v1::XdgWmDialogV1 =
            globals_a.bind(&qh_a, 1..=1, ()).unwrap();
        let exporter_a: zxdg_exporter_v2::ZxdgExporterV2 =
            globals_a.bind(&qh_a, 1..=1, ()).unwrap();
        let activation_a: xdg_activation_v1::XdgActivationV1 =
            globals_a.bind(&qh_a, 1..=1, ()).unwrap();

        let surf_a = comp_a.create_surface(&qh_a, ());
        let xdg_a = wm_a.get_xdg_surface(&surf_a, &qh_a, ());
        let top_a = xdg_a.get_toplevel(&qh_a, ());
        top_a.set_app_id("app-a".into());
        surf_a.commit();

        // Second toplevel on client A with xdg-dialog-v1 but no parent or modal hint
        // (matching what GTK 4 sends for normal windows) must stay tiled.
        let dlg_surf = comp_a.create_surface(&qh_a, ());
        let dlg_xdg = wm_a.get_xdg_surface(&dlg_surf, &qh_a, ());
        let dlg_top = dlg_xdg.get_toplevel(&qh_a, ());
        dlg_top.set_app_id("app-dialog".into());
        let dlg = dialog_mgr_a.get_xdg_dialog(&dlg_top, &qh_a, ());
        dlg_surf.commit();
        queue_a.roundtrip(&mut a).unwrap();

        inspect(&sender, |state| {
            let windows = state.window_info();
            let dialog = windows.iter().find(|w| w.app_id == "app-dialog").unwrap();
            assert!(
                !dialog.floating,
                "parentless non-modal xdg-dialog-v1 must stay tiled"
            );
        });

        dlg.unset_modal();
        queue_a.roundtrip(&mut a).unwrap();
        inspect(&sender, |state| {
            let windows = state.window_info();
            let dialog = windows.iter().find(|w| w.app_id == "app-dialog").unwrap();
            assert!(
                !dialog.floating,
                "parentless unset_modal xdg-dialog-v1 must stay tiled"
            );
        });

        // Setting modal floats the dialog; unset_modal returns it to tiled.
        dlg.set_modal();
        queue_a.roundtrip(&mut a).unwrap();
        inspect(&sender, |state| {
            let windows = state.window_info();
            let dialog = windows.iter().find(|w| w.app_id == "app-dialog").unwrap();
            assert!(dialog.floating, "xdg-dialog-v1 modal must float");
        });

        dlg.unset_modal();
        queue_a.roundtrip(&mut a).unwrap();
        inspect(&sender, |state| {
            let windows = state.window_info();
            let dialog = windows.iter().find(|w| w.app_id == "app-dialog").unwrap();
            assert!(
                !dialog.floating,
                "unset_modal on parentless xdg-dialog-v1 should unfloat"
            );
        });

        // Re-enabling modal floats again; destroying xdg_dialog_v1 returns to tiled.
        dlg.set_modal();
        queue_a.roundtrip(&mut a).unwrap();
        inspect(&sender, |state| {
            let windows = state.window_info();
            let dialog = windows.iter().find(|w| w.app_id == "app-dialog").unwrap();
            assert!(dialog.floating, "xdg-dialog-v1 modal must float again");
        });

        dlg.destroy();
        queue_a.roundtrip(&mut a).unwrap();
        inspect(&sender, |state| {
            let windows = state.window_info();
            let dialog = windows.iter().find(|w| w.app_id == "app-dialog").unwrap();
            assert!(!dialog.floating, "destroying xdg-dialog-v1 should unfloat");
        });

        // Parented non-modal xdg-dialog-v1 still floats via parent.is_some().
        let parented_surf = comp_a.create_surface(&qh_a, ());
        let parented_xdg = wm_a.get_xdg_surface(&parented_surf, &qh_a, ());
        let parented_top = parented_xdg.get_toplevel(&qh_a, ());
        parented_top.set_app_id("app-parented-dialog".into());
        parented_top.set_parent(Some(&top_a));
        let parented_dlg = dialog_mgr_a.get_xdg_dialog(&parented_top, &qh_a, ());
        parented_dlg.unset_modal();
        parented_surf.commit();
        queue_a.roundtrip(&mut a).unwrap();
        inspect(&sender, |state| {
            let windows = state.window_info();
            let dialog = windows
                .iter()
                .find(|w| w.app_id == "app-parented-dialog")
                .unwrap();
            assert!(dialog.floating, "parented non-modal dialog must float");
        });
        parented_dlg.destroy();
        queue_a.roundtrip(&mut a).unwrap();
        inspect(&sender, |state| {
            let windows = state.window_info();
            let dialog = windows
                .iter()
                .find(|w| w.app_id == "app-parented-dialog")
                .unwrap();
            assert!(
                dialog.floating,
                "parented dialog must stay floating after destroying xdg-dialog-v1"
            );
        });

        // xdg-foreign v2: export A, import in B, attach B's child to A.
        let _exported = exporter_a.export_toplevel(&surf_a, &qh_a, ());
        queue_a.roundtrip(&mut a).unwrap();
        let handle = a.exported_handle.clone().expect("exported handle");

        let comp_b: wl_compositor::WlCompositor = globals_b.bind(&qh_b, 1..=4, ()).unwrap();
        let wm_b: xdg_wm_base::XdgWmBase = globals_b.bind(&qh_b, 1..=6, ()).unwrap();
        let importer_b: zxdg_importer_v2::ZxdgImporterV2 =
            globals_b.bind(&qh_b, 1..=1, ()).unwrap();
        let surf_b = comp_b.create_surface(&qh_b, ());
        let xdg_b = wm_b.get_xdg_surface(&surf_b, &qh_b, ());
        let top_b = xdg_b.get_toplevel(&qh_b, ());
        top_b.set_app_id("portal-child".into());
        surf_b.commit();
        let imported = importer_b.import_toplevel(handle, &qh_b, ());
        imported.set_parent_of(&surf_b);
        queue_b.roundtrip(&mut b).unwrap();

        inspect(&sender, |state| {
            let windows = state.window_info();
            let child = windows.iter().find(|w| w.app_id == "portal-child").unwrap();
            assert!(
                child.floating,
                "xdg-foreign child must float attached to exported parent"
            );
        });

        // xdg-activation-v1: token from focused surface activates app-a.
        let token_obj = activation_a.get_activation_token(&qh_a, ());
        token_obj.set_surface(&surf_a);
        token_obj.commit();
        queue_a.roundtrip(&mut a).unwrap();
        let token = a.activation_token.clone().expect("activation token");
        activation_a.activate(token, &surf_a);
        queue_a.roundtrip(&mut a).unwrap();
        inspect(&sender, |state| {
            let windows = state.window_info();
            let target = windows.iter().find(|w| w.app_id == "app-a").unwrap();
            assert!(target.focused, "xdg-activation-v1 should focus target");
        });
    });
}

#[test]
fn ext_workspace_output_management_power_gamma_and_ime() {
    run_with_villain(|client_a, client_b, sender| {
        let (globals_a, mut queue_a, qh_a) = connect(client_a);
        let (globals_b, mut queue_b, qh_b) = connect(client_b);
        let mut a = TestClient::default();
        let mut b = TestClient::default();

        // ext_workspace_v1: discover workspaces and activate ws-2.
        let ws_mgr: ext_workspace_manager_v1::ExtWorkspaceManagerV1 =
            globals_a.bind(&qh_a, 1..=1, ()).unwrap();
        queue_a.roundtrip(&mut a).unwrap();
        assert!(a.workspace_done);
        assert!(a.workspace_ids.contains_key("ws-1"));
        assert!(a.workspace_ids.contains_key("ws-2"));
        a.workspace_ids["ws-2"].activate();
        ws_mgr.commit();
        queue_a.roundtrip(&mut a).unwrap();
        inspect(&sender, |state| assert_eq!(state.active_workspace, 1));

        // zwlr_output_management_v1: stale serial cancels, valid apply updates scale in memory.
        let out_mgr: zwlr_output_manager_v1::ZwlrOutputManagerV1 =
            globals_a.bind(&qh_a, 1..=4, ()).unwrap();
        queue_a.roundtrip(&mut a).unwrap();
        let serial = a.output_serial.expect("output manager serial");
        assert_eq!(a.output_heads.len(), 1);
        let stale = out_mgr.create_configuration(serial.wrapping_add(99), &qh_a, ());
        stale.test();
        queue_a.roundtrip(&mut a).unwrap();
        assert_eq!(a.config_result, Some("cancelled"));

        a.config_result = None;
        let cfg = out_mgr.create_configuration(serial, &qh_a, ());
        let head_cfg = cfg.enable_head(&a.output_heads[0], &qh_a, ());
        head_cfg.set_scale(2.0);
        head_cfg.set_position(100, 50);
        cfg.apply();
        queue_a.roundtrip(&mut a).unwrap();
        assert_eq!(a.config_result, Some("succeeded"));
        inspect(&sender, |state| {
            let output = state.space.outputs().next().unwrap();
            assert!((state.output_scale_for(output) - 2.0).abs() < f64::EPSILON);
            assert_eq!(
                state.space.output_geometry(output).unwrap().loc,
                (100, 50).into()
            );
        });

        // zwlr_output_power_management_v1: Off then On updates mode.
        let wl_out: wl_output::WlOutput = globals_a.bind(&qh_a, 1..=4, ()).unwrap();
        let power_mgr: zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1 =
            globals_a.bind(&qh_a, 1..=1, ()).unwrap();
        let power = power_mgr.get_output_power(&wl_out, &qh_a, ());
        queue_a.roundtrip(&mut a).unwrap();
        power.set_mode(zwlr_output_power_v1::Mode::Off);
        queue_a.roundtrip(&mut a).unwrap();
        inspect(&sender, |state| {
            assert!(state.output_power.is_powered_off("TEST-1"));
        });
        power.set_mode(zwlr_output_power_v1::Mode::On);
        queue_a.roundtrip(&mut a).unwrap();
        inspect(&sender, |state| {
            assert!(!state.output_power.is_powered_off("TEST-1"));
        });

        // zwlr_gamma_control_manager_v1: headless output has no DRM CRTC -> fails cleanly.
        let gamma_mgr: zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1 =
            globals_a.bind(&qh_a, 1..=1, ()).unwrap();
        let _gamma = gamma_mgr.get_gamma_control(&wl_out, &qh_a, ());
        queue_a.roundtrip(&mut a).unwrap();
        assert!(a.gamma_failed);

        // zwp_text_input_v3 + zwp_input_method_v2: entering focused surface notifies IME.
        let seat_a: wl_seat::WlSeat = globals_a.bind(&qh_a, 1..=7, ()).unwrap();
        let seat_b: wl_seat::WlSeat = globals_b.bind(&qh_b, 1..=7, ()).unwrap();
        let ime_mgr: zwp_input_method_manager_v2::ZwpInputMethodManagerV2 =
            globals_b.bind(&qh_b, 1..=1, ()).unwrap();
        let _ime = ime_mgr.get_input_method(&seat_b, &qh_b, ());
        queue_b.roundtrip(&mut b).unwrap();

        let comp_a: wl_compositor::WlCompositor = globals_a.bind(&qh_a, 1..=4, ()).unwrap();
        let wm_a: xdg_wm_base::XdgWmBase = globals_a.bind(&qh_a, 1..=6, ()).unwrap();
        let ti_mgr: zwp_text_input_manager_v3::ZwpTextInputManagerV3 =
            globals_a.bind(&qh_a, 1..=1, ()).unwrap();
        let ti = ti_mgr.get_text_input(&seat_a, &qh_a, ());
        let surf_a = comp_a.create_surface(&qh_a, ());
        let xdg_a = wm_a.get_xdg_surface(&surf_a, &qh_a, ());
        let top_a = xdg_a.get_toplevel(&qh_a, ());
        top_a.set_app_id("ime-client".into());
        surf_a.commit();
        queue_a.roundtrip(&mut a).unwrap();
        assert!(a.text_input_entered >= 1);
        ti.enable();
        ti.commit();
        queue_a.roundtrip(&mut a).unwrap();
        queue_b.roundtrip(&mut b).unwrap();
        assert!(b.ime_activated >= 1);
    });
}

impl Dispatch<wp_color_manager_v1::WpColorManagerV1, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &wp_color_manager_v1::WpColorManagerV1,
        event: wp_color_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_color_manager_v1::Event::SupportedFeature {
                feature: WEnum::Value(f),
            } => {
                state.cm_features.push(f);
            }
            wp_color_manager_v1::Event::Done => state.cm_done = true,
            _ => {}
        }
    }
}

impl Dispatch<wp_image_description_v1::WpImageDescriptionV1, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &wp_image_description_v1::WpImageDescriptionV1,
        event: wp_image_description_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_image_description_v1::Event::Ready { identity } => state.cm_ready_ids.push(identity),
            wp_image_description_v1::Event::Failed { .. } => state.cm_failed += 1,
            _ => {}
        }
    }
}

impl Dispatch<wp_image_description_info_v1::WpImageDescriptionInfoV1, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &wp_image_description_info_v1::WpImageDescriptionInfoV1,
        event: wp_image_description_info_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_image_description_info_v1::Event::TfNamed {
                tf: WEnum::Value(v),
            } => {
                state.cm_info_tf = Some(v);
            }
            wp_image_description_info_v1::Event::PrimariesNamed {
                primaries: WEnum::Value(v),
            } => {
                state.cm_info_primaries = Some(v);
            }
            wp_image_description_info_v1::Event::TargetMaxCll { max_cll } => {
                state.cm_info_max_cll = Some(max_cll);
            }
            wp_image_description_info_v1::Event::Done => state.cm_info_done = true,
            _ => {}
        }
    }
}

delegate_noop!(TestClient: ignore wp_fifo_manager_v1::WpFifoManagerV1);
delegate_noop!(TestClient: ignore wp_fifo_v1::WpFifoV1);
delegate_noop!(TestClient: ignore wp_commit_timing_manager_v1::WpCommitTimingManagerV1);
delegate_noop!(TestClient: ignore wp_commit_timer_v1::WpCommitTimerV1);
delegate_noop!(TestClient: ignore wp_content_type_manager_v1::WpContentTypeManagerV1);
delegate_noop!(TestClient: ignore wp_content_type_v1::WpContentTypeV1);
delegate_noop!(TestClient: ignore wp_alpha_modifier_v1::WpAlphaModifierV1);
delegate_noop!(TestClient: ignore wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1);
delegate_noop!(TestClient: ignore wp_tearing_control_manager_v1::WpTearingControlManagerV1);
delegate_noop!(TestClient: ignore wp_tearing_control_v1::WpTearingControlV1);
delegate_noop!(TestClient: ignore wp_color_management_output_v1::WpColorManagementOutputV1);
delegate_noop!(TestClient: ignore wp_color_management_surface_v1::WpColorManagementSurfaceV1);
delegate_noop!(TestClient: ignore wp_color_management_surface_feedback_v1::WpColorManagementSurfaceFeedbackV1);
delegate_noop!(TestClient: ignore wp_image_description_creator_icc_v1::WpImageDescriptionCreatorIccV1);
delegate_noop!(TestClient: ignore wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1);

#[test]
fn game_mode_tearing_and_color_management_protocols() {
    use std::io::Write;
    use std::os::fd::AsFd;

    run_with_villain(|stream_a, _stream_b, sender| {
        let (globals, mut queue, qh) = connect(stream_a);
        let mut client = TestClient::default();

        let comp: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).unwrap();
        let wm: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
        let wl_out: wl_output::WlOutput = globals.bind(&qh, 1..=4, ()).unwrap();

        // Bind all four Game Mode frame protocols.
        let fifo_mgr: wp_fifo_manager_v1::WpFifoManagerV1 = globals.bind(&qh, 1..=1, ()).unwrap();
        let ct_mgr: wp_commit_timing_manager_v1::WpCommitTimingManagerV1 =
            globals.bind(&qh, 1..=1, ()).unwrap();
        let content_mgr: wp_content_type_manager_v1::WpContentTypeManagerV1 =
            globals.bind(&qh, 1..=1, ()).unwrap();
        let alpha_mgr: wp_alpha_modifier_v1::WpAlphaModifierV1 =
            globals.bind(&qh, 1..=1, ()).unwrap();
        let tear_mgr: wp_tearing_control_manager_v1::WpTearingControlManagerV1 =
            globals.bind(&qh, 1..=1, ()).unwrap();
        let cm: wp_color_manager_v1::WpColorManagerV1 = globals.bind(&qh, 1..=1, ()).unwrap();

        queue.roundtrip(&mut client).unwrap();
        assert!(client.cm_done);
        assert!(
            client
                .cm_features
                .contains(&wp_color_manager_v1::Feature::Parametric)
        );
        assert!(
            client
                .cm_features
                .contains(&wp_color_manager_v1::Feature::IccV2V4)
        );
        assert!(
            client
                .cm_features
                .contains(&wp_color_manager_v1::Feature::WindowsScrgb)
        );

        let surf = comp.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surf, &qh, ());
        let top = xdg.get_toplevel(&qh, ());
        top.set_app_id("hdr-game".into());

        let _fifo = fifo_mgr.get_fifo(&surf, &qh, ());
        let _timer = ct_mgr.get_timer(&surf, &qh, ());
        let content = content_mgr.get_surface_content_type(&surf, &qh, ());
        content.set_content_type(wp_content_type_v1::Type::Game);
        let alpha = alpha_mgr.get_surface(&surf, &qh, ());
        alpha.set_multiplier(u32::MAX / 2);
        let tearing = tear_mgr.get_tearing_control(&surf, &qh, ());
        tearing.set_presentation_hint(wp_tearing_control_v1::PresentationHint::Async);

        // Parametric BT.2020 + ST 2084 PQ description with mastering metadata.
        let params = cm.create_parametric_creator(&qh, ());
        params.set_primaries_named(wp_color_manager_v1::Primaries::Bt2020);
        params.set_tf_named(wp_color_manager_v1::TransferFunction::St2084Pq);
        params.set_mastering_luminance(50, 1000);
        params.set_max_cll(1000);
        params.set_max_fall(400);
        let hdr_desc = params.create(&qh, ());
        let cm_surf = cm.get_surface(&surf, &qh, ());
        let _cm_out = cm.get_output(&wl_out, &qh, ());
        let _cm_fb = cm.get_surface_feedback(&surf, &qh, ());
        queue.roundtrip(&mut client).unwrap();
        assert_eq!(client.cm_ready_ids.len(), 1);

        let _info = hdr_desc.get_information(&qh, ());
        cm_surf.set_image_description(&hdr_desc, wp_color_manager_v1::RenderIntent::Perceptual);
        top.set_fullscreen(None);
        surf.commit();
        queue.roundtrip(&mut client).unwrap();
        // `info.done` is sent in an idle callback after `get_information` returns.
        queue.roundtrip(&mut client).unwrap();
        assert!(client.cm_info_done);
        assert_eq!(
            client.cm_info_tf,
            Some(wp_color_manager_v1::TransferFunction::St2084Pq)
        );
        assert_eq!(
            client.cm_info_primaries,
            Some(wp_color_manager_v1::Primaries::Bt2020)
        );
        assert_eq!(client.cm_info_max_cll, Some(1000));

        // Verify Game Mode auto activation, tearing hint, and active source color desc.
        inspect(&sender, |state| {
            let output = state.space.outputs().next().unwrap().clone();
            assert!(state.output_has_fullscreen_game(&output));
            assert!(state.game_mode_active_on_output(&output));
            assert!(state.output_requests_tearing(&output));
            assert!(
                !state.should_allow_tearing(&output),
                "async flips remain disabled without DRM_MODE_PAGE_FLIP_ASYNC"
            );
            assert!(
                state.desired_vrr(&output),
                "auto_vrr activates for fullscreen game"
            );
            let src = state
                .active_source_color_description(&output)
                .expect("HDR source description attached");
            assert!(src.is_hdr());
            assert_eq!(src.max_cll, Some(1000));

            // Runtime override turns Game Mode off immediately.
            state.set_game_mode(Some(false));
            assert!(!state.game_mode_active_on_output(&output));
            assert!(!state.desired_vrr(&output));
            state.set_game_mode(None);
            assert!(state.game_mode_active_on_output(&output));
        });

        // Destroying tearing control reverts pending hint to vsync on next commit.
        tearing.destroy();
        surf.commit();
        queue.roundtrip(&mut client).unwrap();
        inspect(&sender, |state| {
            let output = state.space.outputs().next().unwrap().clone();
            assert!(!state.output_requests_tearing(&output));
        });

        // windows_scrgb creates a ready linear image description.
        let _scrgb = cm.create_windows_scrgb(&qh, ());
        queue.roundtrip(&mut client).unwrap();
        assert_eq!(client.cm_ready_ids.len(), 2);

        // Invalid ICC payload emits failed rather than ready.
        let mut bad_file = std::env::temp_dir();
        bad_file.push(format!("villain-bad-icc-{}.icc", std::process::id()));
        {
            let mut f = std::fs::File::create(&bad_file).unwrap();
            f.write_all(&[0xde, 0xad, 0xbe, 0xef, 0x00, 0x01, 0x02, 0x03])
                .unwrap();
        }
        let read_bad = std::fs::File::open(&bad_file).unwrap();
        let icc_creator = cm.create_icc_creator(&qh, ());
        icc_creator.set_icc_file(read_bad.as_fd(), 0, 8);
        let _bad_desc = icc_creator.create(&qh, ());
        queue.roundtrip(&mut client).unwrap();
        let _ = std::fs::remove_file(&bad_file);
        assert_eq!(client.cm_failed, 1);

        // Sandboxed clients still see Game Mode, tearing, and color management globals.
        let sec_mgr: wp_security_context_manager_v1::WpSecurityContextManagerV1 =
            globals.bind(&qh, 1..=1, ()).unwrap();
        let listener = UnixListener::bind(
            std::env::temp_dir().join(format!("villain-gm-sec-{}.sock", std::process::id())),
        )
        .unwrap();
        let sock_path = listener
            .local_addr()
            .unwrap()
            .as_pathname()
            .unwrap()
            .to_owned();
        let (close_r, close_w) = UnixStream::pair().unwrap();
        let ctx = sec_mgr.create_listener(listener.as_fd(), close_r.as_fd(), &qh, ());
        ctx.set_sandbox_engine("flatpak".into());
        ctx.set_app_id("org.example.Game".into());
        ctx.commit();
        queue.roundtrip(&mut client).unwrap();

        let sandboxed_conn =
            Connection::from_socket(UnixStream::connect(&sock_path).unwrap()).unwrap();
        let (sb_globals, _) = registry_queue_init::<TestClient>(&sandboxed_conn).unwrap();
        let names: HashSet<String> = sb_globals
            .contents()
            .clone_list()
            .into_iter()
            .map(|g| g.interface)
            .collect();
        for required in [
            "wp_fifo_manager_v1",
            "wp_commit_timing_manager_v1",
            "wp_content_type_manager_v1",
            "wp_alpha_modifier_v1",
            "wp_tearing_control_manager_v1",
            "wp_color_manager_v1",
        ] {
            assert!(
                names.contains(required),
                "sandboxed client missing {required}"
            );
        }
        drop(close_w);
        drop(listener);
        let _ = std::fs::remove_file(sock_path);
    });
}
