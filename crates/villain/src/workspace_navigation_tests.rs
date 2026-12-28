//! Real managed windows exercise the shared navigation and swipe target contract.
use super::*;
use crate::{dispatch::Dispatch as Action, workspace_navigation::Direction};

#[test]
#[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
fn sparse_navigation_and_preview_lifecycle() {
    let mut event_loop = EventLoop::try_new().unwrap();
    let mut state = Villain::new(
        &mut event_loop,
        Display::new().unwrap(),
        crate::config::RuntimeConfig::load().unwrap(),
    );
    let (server, client) = UnixStream::pair().unwrap();
    state
        .display_handle
        .insert_client(server, Arc::new(crate::state::ClientState::default()))
        .unwrap();
    let (sender, requests) = mpsc::channel::<Inspect>();
    let thread = std::thread::spawn(move || {
        let conn = Connection::from_socket(client).unwrap();
        let (globals, mut queue) = registry_queue_init::<Client>(&conn).unwrap();
        let qh = queue.handle();
        let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).unwrap();
        let wm: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
        let mut client = Client::default();
        let mut windows = Vec::new();
        for (index, workspace) in [0, 3, 6].into_iter().enumerate() {
            inspect(&sender, move |state| state.switch_workspace(workspace));
            let surface = compositor.create_surface(&qh, ());
            let xdg = wm.get_xdg_surface(&surface, &qh, ());
            let top = xdg.get_toplevel(&qh, index);
            top.set_app_id(format!("sparse-{workspace}"));
            surface.commit();
            queue.roundtrip(&mut client).unwrap();
            queue.roundtrip(&mut client).unwrap();
            windows.push((surface, xdg, top));
        }
        inspect(&sender, |state| {
            state.switch_workspace(0);
            state.config.workspace.skip_empty = false;
            state.dispatch(Action::NextWorkspace).unwrap();
            assert_eq!(state.active_workspace, 1, "default visits empty slots");
            state.config.workspace.skip_empty = true;
            state.dispatch(Action::NextWorkspace).unwrap();
            assert_eq!(state.active_workspace, 3, "escape an empty source");
            state.dispatch(Action::NextWorkspace).unwrap();
            assert_eq!(state.active_workspace, 6);
            state.dispatch(Action::NextWorkspace).unwrap();
            assert_eq!(state.active_workspace, 7, "advance to the dynamic tail");
            state.dispatch(Action::PreviousWorkspace).unwrap();
            assert_eq!(state.active_workspace, 6);
            state.dispatch(Action::FocusWorkspace(3)).unwrap();
            assert_eq!(
                state.active_workspace, 2,
                "direct selection reaches empty workspace"
            );
            state.switch_workspace(0);
        });
        windows[1].2.set_minimized();
        queue.roundtrip(&mut client).unwrap();
        inspect(&sender, |state| {
            assert!(find(state, "sparse-3").minimized);
            assert_eq!(
                state.workspace_target(0, Direction::Next),
                Some(3),
                "minimized-only workspace remains occupied"
            );
            state.dispatch(Action::NextWorkspace).unwrap();
            assert_eq!(state.active_workspace, 3);
            assert!(state.restore_window(find(state, "sparse-3").id));
            state.switch_workspace(0);
            state.swipe_begin("pad".into(), 3, 1);
            state.swipe_update("pad", -100.0, 0.0, 2);
            let preview = state.gestures.transition.as_ref().unwrap();
            assert_eq!((preview.target, preview.direction), (3, Direction::Next));
            // Place a real managed window into an intervening inactive slot without
            // explicitly switching workspaces (which intentionally cancels a swipe).
            let entry = state.workspaces[6].windows.pop().unwrap();
            state.workspaces[1].windows.push(entry);
            assert_eq!(state.workspace_target(0, Direction::Next), Some(1));
            state.swipe_update("pad", -10.0, 0.0, 3);
            assert_eq!(
                state.gestures.transition.as_ref().unwrap().target,
                3,
                "preview does not retarget to a newly occupied slot"
            );
            state.swipe_end("pad", false, 4);
            assert_eq!(
                state.active_workspace, 3,
                "release commits the previewed target"
            );
            let entry = state.workspaces[1].windows.pop().unwrap();
            state.workspaces[6].windows.push(entry);
            state.switch_workspace(0);
            state.swipe_begin("pad".into(), 3, 5);
            state.swipe_update("pad", -100.0, 0.0, 6);
            state.swipe_update("pad", 210.0, 0.0, 7);
            let preview = state.gestures.transition.as_ref().unwrap();
            assert_eq!(
                (preview.target, preview.direction),
                (6, Direction::Previous)
            );
            state.swipe_end("pad", false, 8);
            assert_eq!(
                state.active_workspace, 6,
                "reversal commits the opposite sparse target"
            );
            state.switch_workspace(0);
            state.swipe_begin("pad".into(), 3, 9);
            state.swipe_update("pad", -100.0, 0.0, 10);
        });
        // Destroy the previewed target through the real Wayland lifecycle.
        let (surface, xdg, top) = &windows[1];
        top.destroy();
        xdg.destroy();
        surface.destroy();
        queue.roundtrip(&mut client).unwrap();
        inspect(&sender, |state| {
            state.maintain_swipe();
            assert!(!state.workspace_occupied(3));
            assert!(state.gestures.transition.is_none());
            state.swipe_update("pad", -100.0, 0.0, 11);
            state.swipe_end("pad", false, 12);
            assert_eq!(
                state.active_workspace, 0,
                "target destruction cancels rather than retargets"
            );
        });
        let (surface, xdg, top) = &windows[2];
        top.destroy();
        xdg.destroy();
        surface.destroy();
        queue.roundtrip(&mut client).unwrap();
        inspect(&sender, |state| {
            state.dispatch(Action::NextWorkspace).unwrap();
            state.dispatch(Action::PreviousWorkspace).unwrap();
            state.swipe_begin("pad".into(), 3, 13);
            state.swipe_update("pad", -200.0, 0.0, 14);
            assert!(state.gestures.transition.is_none());
            state.swipe_end("pad", false, 15);
            assert_eq!(
                state.active_workspace, 0,
                "only occupied workspace stays put"
            );
        });
        let (surface, xdg, top) = &windows[0];
        top.destroy();
        xdg.destroy();
        surface.destroy();
        queue.roundtrip(&mut client).unwrap();
        inspect(&sender, |state| {
            assert_eq!(
                state.active_workspace, 0,
                "closing last window never auto-leaves"
            );
            state.dispatch(Action::FocusWorkspace(5)).unwrap();
            assert_eq!(
                state.active_workspace, 0,
                "number shortcut cannot select beyond the materialized tail"
            );
            state.dispatch(Action::NextWorkspace).unwrap();
            state.dispatch(Action::PreviousWorkspace).unwrap();
            assert_eq!(
                state.active_workspace, 0,
                "all empty navigation stays on the first workspace"
            );
        });
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    while !thread.is_finished() {
        assert!(
            Instant::now() < deadline,
            "sparse navigation test timed out"
        );
        event_loop
            .dispatch(Duration::from_millis(2), &mut state)
            .unwrap();
        while let Ok(inspect) = requests.try_recv() {
            inspect(&mut state);
        }
        state.maintain_swipe();
        state.space.refresh();
        state.display_handle.flush_clients().unwrap();
    }
    thread.join().unwrap();
}

#[test]
#[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
fn last_workspace_tracks_successful_switches_and_toggles() {
    let mut event_loop = EventLoop::try_new().unwrap();
    let mut state = Villain::new(
        &mut event_loop,
        Display::new().unwrap(),
        crate::config::RuntimeConfig::load().unwrap(),
    );
    state.dispatch(Action::LastWorkspace).unwrap();
    assert_eq!(state.active_workspace, 0, "no history at startup");
    assert_eq!(state.last_workspace, None);
    for _ in 0..6 {
        state.dispatch(Action::NextWorkspace).unwrap();
    }
    assert_eq!(state.workspaces.len(), 8);
    state.dispatch(Action::FocusWorkspace(7)).unwrap();
    state.dispatch(Action::FocusWorkspace(7)).unwrap();
    state.switch_workspace(10);
    assert!(state.dispatch(Action::FocusWorkspace(0)).is_err());
    assert_eq!(
        state.last_workspace,
        Some(6),
        "no-op/invalid switches preserve history"
    );
    state.config.workspace.skip_empty = true;
    state.dispatch(Action::LastWorkspace).unwrap();
    assert_eq!(
        state.active_workspace, 6,
        "history includes empty workspaces"
    );
    state.dispatch(Action::LastWorkspace).unwrap();
    assert_eq!(state.active_workspace, 10, "repeated use toggles");
    state.config.workspace.skip_empty = false;
    state.dispatch(Action::PreviousWorkspace).unwrap();
    state.dispatch(Action::LastWorkspace).unwrap();
    assert_eq!(
        state.active_workspace, 10,
        "directional switches update history"
    );
    state.swipe_begin("pad".into(), 3, 1);
    state.swipe_update("pad", -100.0, 0.0, 2);
    state.swipe_end("pad", false, 3);
    assert_eq!(state.active_workspace, 11);
    state.dispatch(Action::LastWorkspace).unwrap();
    assert_eq!(
        state.active_workspace, 10,
        "committed swipes update history"
    );
    state.swipe_begin("pad".into(), 3, 4);
    state.swipe_update("pad", -100.0, 0.0, 5);
    state.swipe_end("pad", true, 6);
    state.dispatch(Action::LastWorkspace).unwrap();
    assert_eq!(
        state.active_workspace, 11,
        "cancelled swipes preserve history"
    );
}

#[test]
#[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
fn move_workspace_keyboard_preserves_family_and_focus() {
    let mut event_loop = EventLoop::try_new().unwrap();
    let mut state = Villain::new(
        &mut event_loop,
        Display::new().unwrap(),
        crate::config::RuntimeConfig::load().unwrap(),
    );
    let (server, client) = UnixStream::pair().unwrap();
    state
        .display_handle
        .insert_client(server, Arc::new(crate::state::ClientState::default()))
        .unwrap();
    let (sender, requests) = mpsc::channel::<Inspect>();
    let thread = std::thread::spawn(move || {
        let conn = Connection::from_socket(client).unwrap();
        let (globals, mut queue) = registry_queue_init::<Client>(&conn).unwrap();
        let qh = queue.handle();
        let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).unwrap();
        let wm: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
        let mut client = Client::default();
        let mut windows: Vec<(
            wl_surface::WlSurface,
            xdg_surface::XdgSurface,
            xdg_toplevel::XdgToplevel,
        )> = Vec::new();
        for (index, app) in ["remaining", "parent", "dialog"].into_iter().enumerate() {
            let surface = compositor.create_surface(&qh, ());
            let xdg = wm.get_xdg_surface(&surface, &qh, ());
            let top = xdg.get_toplevel(&qh, index);
            top.set_app_id(app.into());
            if index == 2 {
                top.set_parent(Some(&windows[1].2));
            }
            surface.commit();
            queue.roundtrip(&mut client).unwrap();
            queue.roundtrip(&mut client).unwrap();
            windows.push((surface, xdg, top));
        }
        inspect(&sender, |state| {
            use crate::keybinds::handle_keyboard_key;
            use smithay::{
                backend::input::KeyState::{Pressed, Released},
                input::keyboard::Keycode,
            };
            let parent = find(state, "parent").id;
            let dialog = find(state, "dialog").id;
            assert!(state.focus_window(parent).unwrap());
            state.maximize_focused_window(Some(true));
            assert!(state.focus_window(dialog).unwrap());
            let history = state.last_workspace;
            assert!(state.dispatch(Action::MoveFocusedToWorkspace(0)).is_err());
            assert!(state.dispatch(Action::MoveFocusedToWorkspace(11)).is_err());
            state.dispatch(Action::MoveFocusedToWorkspace(1)).unwrap();
            assert!(find(state, "dialog").focused);
            handle_keyboard_key(state, Keycode::new(133), Pressed, 1);
            handle_keyboard_key(state, Keycode::new(50), Pressed, 2);
            handle_keyboard_key(state, Keycode::new(11), Pressed, 3); // 2, with Shift held
            handle_keyboard_key(state, Keycode::new(11), Released, 4);
            handle_keyboard_key(state, Keycode::new(50), Released, 5);
            handle_keyboard_key(state, Keycode::new(133), Released, 6);
            assert_eq!(state.active_workspace, 0);
            assert_eq!(state.last_workspace, history);
            assert!(find(state, "remaining").focused);
            for app in ["parent", "dialog"] {
                assert_eq!(find(state, app).workspace.0, 2);
                assert!(!mapped(state, app));
            }
            assert!(
                state.workspaces[0]
                    .focus_history
                    .iter()
                    .all(|id| *id != parent && *id != dialog)
            );
            assert!(find(state, "parent").maximized);
            assert!(find(state, "dialog").floating);
            state.switch_workspace(1);
            assert!(mapped(state, "parent") && mapped(state, "dialog"));
            assert!(find(state, "dialog").focused);
            state.dispatch(Action::MoveFocusedToWorkspace(10)).unwrap();
            assert!(state.focused_window().is_none());
            assert!(state.workspaces[1].is_empty());
            assert!(state.dispatch(Action::MoveFocusedToWorkspace(3)).is_err());
            assert!(state.focus_window(parent).unwrap());
            assert_eq!(state.active_workspace, 9);
            assert!(mapped(state, "parent"));
            assert!(state.focus_window(dialog).unwrap());
            state.minimize_focused_window();
            assert!(state.focus_window(parent).unwrap());
            let window = state.focused_window().unwrap();
            state.set_window_fullscreen(&window, true);
            state.dispatch(Action::MoveFocusedToWorkspace(1)).unwrap();
            assert!(state.workspaces[9].is_empty());
            assert!(state.workspaces[9].minimized_history.is_empty());
            assert!(find(state, "parent").fullscreen);
            assert!(find(state, "dialog").minimized);
            state.switch_workspace(0);
            assert!(find(state, "parent").focused);
            assert!(mapped(state, "parent"));
            assert!(!mapped(state, "dialog"));
            assert!(state.restore_last_minimized_window());
            assert!(!find(state, "dialog").minimized);
            assert!(mapped(state, "dialog"));
        });
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    while !thread.is_finished() {
        assert!(
            Instant::now() < deadline,
            "sparse navigation test timed out"
        );
        event_loop
            .dispatch(Duration::from_millis(2), &mut state)
            .unwrap();
        while let Ok(inspect) = requests.try_recv() {
            inspect(&mut state);
        }
        state.maintain_swipe();
        state.space.refresh();
        state.display_handle.flush_clients().unwrap();
    }
    thread.join().unwrap();
}

#[test]
#[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
fn overview_drop_moves_exact_window_family_and_rejects_stale_requests() {
    use knave_desktop_api::WorkspaceId;
    let mut event_loop = EventLoop::try_new().unwrap();
    let mut state = Villain::new(
        &mut event_loop,
        Display::new().unwrap(),
        crate::config::RuntimeConfig::load().unwrap(),
    );
    let (server, client) = UnixStream::pair().unwrap();
    state
        .display_handle
        .insert_client(server, Arc::new(crate::state::ClientState::default()))
        .unwrap();
    let (sender, requests) = mpsc::channel::<Inspect>();
    let thread = std::thread::spawn(move || {
        let conn = Connection::from_socket(client).unwrap();
        let (globals, mut queue) = registry_queue_init::<Client>(&conn).unwrap();
        let qh = queue.handle();
        let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).unwrap();
        let wm: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
        let mut client = Client::default();
        let mut windows: Vec<(
            wl_surface::WlSurface,
            xdg_surface::XdgSurface,
            xdg_toplevel::XdgToplevel,
        )> = Vec::new();
        for (index, app) in ["remaining", "parent", "dialog", "hidden"]
            .into_iter()
            .enumerate()
        {
            let surface = compositor.create_surface(&qh, ());
            let xdg = wm.get_xdg_surface(&surface, &qh, ());
            let top = xdg.get_toplevel(&qh, index);
            top.set_app_id(app.into());
            if index == 2 {
                top.set_parent(Some(&windows[1].2));
            }
            surface.commit();
            queue.roundtrip(&mut client).unwrap();
            queue.roundtrip(&mut client).unwrap();
            windows.push((surface, xdg, top));
        }
        inspect(&sender, |state| {
            let parent = find(state, "parent").id;
            let dialog = find(state, "dialog").id;
            let hidden = find(state, "hidden").id;
            let remaining = find(state, "remaining").id;
            assert!(state.focus_window(hidden).unwrap());
            state.minimize_focused_window();
            assert!(state.focus_window(remaining).unwrap());
            let drop = |window, source, destination| Action::MoveOverviewWindowToWorkspace {
                window,
                source: WorkspaceId(source),
                destination: WorkspaceId(destination),
            };
            assert!(
                state.dispatch(drop(dialog, 1, 2)).is_err(),
                "overview closed"
            );
            state.overview_visible = true;
            let history = state.last_workspace;
            let count = state.workspaces.len() as u32;
            for (window, source, destination) in [
                (dialog, 2, 3),         // stale source workspace
                (dialog, 1, 0),         // invalid destination
                (dialog, 1, count + 1), // destination does not exist
                (dialog, 1, 1),         // already there
                (hidden, 1, 2),         // not drawn in the preview
                (knave_desktop_api::WindowId(u64::MAX), 1, 2),
            ] {
                assert!(state.dispatch(drop(window, source, destination)).is_err());
            }
            assert_eq!(state.workspaces.len() as u32, count);
            assert_eq!(find(state, "dialog").workspace.0, 1);
            state.dispatch(drop(dialog, 1, 2)).unwrap();
            assert!(state.overview_visible, "dropping keeps Overview open");
            assert_eq!(state.active_workspace, 0);
            assert_eq!(state.last_workspace, history);
            for app in ["parent", "dialog"] {
                assert_eq!(find(state, app).workspace.0, 2);
                assert!(!mapped(state, app));
            }
            for app in ["remaining", "hidden"] {
                assert_eq!(find(state, app).workspace.0, 1);
            }
            assert!(find(state, "remaining").focused);
            assert!(
                state.workspaces[0]
                    .focus_history
                    .iter()
                    .all(|id| *id != parent && *id != dialog)
            );
            let layout = state.overview_layout();
            assert!(
                layout
                    .windows
                    .iter()
                    .all(|w| w.id != parent && w.id != dialog)
            );
        });
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    while !thread.is_finished() {
        assert!(Instant::now() < deadline, "overview drop test timed out");
        event_loop
            .dispatch(Duration::from_millis(2), &mut state)
            .unwrap();
        while let Ok(inspect) = requests.try_recv() {
            inspect(&mut state);
        }
        state.maintain_swipe();
        state.space.refresh();
        state.display_handle.flush_clients().unwrap();
    }
    thread.join().unwrap();
}

#[test]
#[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
fn move_focused_to_monitor_follows_focus_family_and_overlays() {
    use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};

    let mut event_loop = EventLoop::try_new().unwrap();
    let mut state = Villain::new(
        &mut event_loop,
        Display::new().unwrap(),
        crate::config::RuntimeConfig::load().unwrap(),
    );
    let make_output = |state: &mut Villain, name: &str, size: (i32, i32), loc: (i32, i32)| {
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
        output.change_current_state(
            Some(Mode {
                size: size.into(),
                refresh: 60_000,
            }),
            None,
            Some(Scale::Integer(1)),
            Some(loc.into()),
        );
        state.space.map_output(&output, loc);
        output
    };
    let primary = make_output(&mut state, "eDP-1", (1280, 800), (0, 0));
    state.output_size = (1280, 800).into();

    // No focused window returns an error even without a second monitor.
    assert!(matches!(
        state.dispatch(Action::MoveFocusedToNextMonitor),
        Err(crate::dispatch::DispatchError::NoFocusedWindow)
    ));
    assert!(matches!(
        state.dispatch(Action::MoveFocusedToPreviousMonitor),
        Err(crate::dispatch::DispatchError::NoFocusedWindow)
    ));

    let (server, client) = UnixStream::pair().unwrap();
    state
        .display_handle
        .insert_client(server, Arc::new(crate::state::ClientState::default()))
        .unwrap();
    let (sender, requests) = mpsc::channel::<Inspect>();
    let primary_for_test = primary.clone();
    let thread = std::thread::spawn(move || {
        let conn = Connection::from_socket(client).unwrap();
        let (globals, mut queue) = registry_queue_init::<Client>(&conn).unwrap();
        let qh = queue.handle();
        let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).unwrap();
        let wm: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
        let mut client = Client::default();
        let mut windows: Vec<(
            wl_surface::WlSurface,
            xdg_surface::XdgSurface,
            xdg_toplevel::XdgToplevel,
        )> = Vec::new();
        for (index, app) in ["left-stay", "parent", "dialog", "min-child", "floater"]
            .into_iter()
            .enumerate()
        {
            let surface = compositor.create_surface(&qh, ());
            let xdg = wm.get_xdg_surface(&surface, &qh, ());
            let top = xdg.get_toplevel(&qh, index);
            top.set_app_id(app.into());
            if index == 2 || index == 3 {
                top.set_parent(Some(&windows[1].2));
            }
            surface.commit();
            queue.roundtrip(&mut client).unwrap();
            queue.roundtrip(&mut client).unwrap();
            windows.push((surface, xdg, top));
        }

        // Single monitor: both dispatches are safe no-ops and preserve focus.
        inspect(&sender, |state| {
            let floater = find(state, "floater").id;
            assert!(state.focus_window(floater).unwrap());
            state.dispatch(Action::MoveFocusedToNextMonitor).unwrap();
            state
                .dispatch(Action::MoveFocusedToPreviousMonitor)
                .unwrap();
            assert_eq!(state.active_workspace, 0);
            assert_eq!(find(state, "floater").workspace.0, 1);
            assert!(find(state, "floater").focused);
        });

        // Attach a smaller secondary output (960x600 at x=1280) displaying workspace 2.
        inspect(&sender, move |state| {
            let secondary = Output::new(
                "HDMI-A-1".into(),
                PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: "test".into(),
                    model: "test".into(),
                    serial_number: String::new(),
                },
            );
            secondary.change_current_state(
                Some(Mode {
                    size: (960, 600).into(),
                    refresh: 60_000,
                }),
                None,
                Some(Scale::Integer(1)),
                Some((1280, 0).into()),
            );
            state.space.map_output(&secondary, (1280, 0));
            state.output_layout = Some(crate::output_layout::OutputLayout::new(
                primary_for_test.clone(),
                secondary,
            ));
            state.relayout_active_workspace();
        });

        // Open a window on the secondary monitor (workspace 2).
        inspect(&sender, |state| state.switch_workspace_immediate(1));
        let surface = compositor.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surface, &qh, ());
        let top = xdg.get_toplevel(&qh, 99);
        top.set_app_id("right-other".into());
        surface.commit();
        queue.roundtrip(&mut client).unwrap();
        queue.roundtrip(&mut client).unwrap();
        windows.push((surface, xdg, top));

        inspect(&sender, |state| {
            let parent = find(state, "parent").id;
            let dialog = find(state, "dialog").id;
            let min_child = find(state, "min-child").id;
            let floater = find(state, "floater").id;
            let right_other = find(state, "right-other").id;
            let left_stay = find(state, "left-stay").id;
            let placement = |state: &Villain, app: &str| {
                let info = find(state, app);
                let index = info.workspace.0 as usize - 1;
                let (window, rect, ..) = state
                    .workspace_layout(index)
                    .into_iter()
                    .find(|(window, ..)| {
                        state.workspaces[index]
                            .windows
                            .iter()
                            .any(|entry| entry.id == info.id && entry.window == *window)
                    })
                    .unwrap();
                let loc = state.space.element_location(&window).unwrap();
                (rect, loc)
            };

            // Session lock rejects monitor move dispatches.
            state.session_lock.active = true;
            assert!(state.dispatch(Action::MoveFocusedToNextMonitor).is_err());
            assert!(
                state
                    .dispatch(Action::MoveFocusedToPreviousMonitor)
                    .is_err()
            );
            state.session_lock.active = false;

            // Move a normal window from left -> right and back, verifying wrapping and last_workspace.
            assert!(state.focus_window(left_stay).unwrap());
            state.last_workspace = Some(4);
            state.overview_visible = true;
            state.dispatch(Action::MoveFocusedToNextMonitor).unwrap();
            assert!(
                !state.overview_visible,
                "moving across monitors closes overview"
            );
            assert_eq!(state.active_workspace, 1);
            assert_eq!(
                state.last_workspace,
                Some(4),
                "output switch preserves last_workspace"
            );
            let moved = find(state, "left-stay");
            assert_eq!(moved.workspace.0, 2);
            assert!(moved.focused);
            assert!(mapped(state, "left-stay"));
            let (rect, loc) = placement(state, "left-stay");
            assert!(
                rect.loc.x >= 1280 && loc.x >= 1280,
                "moved window should be placed on right output: rect={rect:?} loc={loc:?}"
            );

            // Wrap forward from right -> left.
            state.dispatch(Action::MoveFocusedToNextMonitor).unwrap();
            assert_eq!(state.active_workspace, 0);
            let returned = find(state, "left-stay");
            assert_eq!(returned.workspace.0, 1);
            assert!(returned.focused);
            let (rect, loc) = placement(state, "left-stay");
            assert!(
                rect.loc.x < 1280 && loc.x < 1280,
                "returned window should be placed on left output: rect={rect:?} loc={loc:?}"
            );

            // Wrap backward from left -> right, then back with previous.
            state
                .dispatch(Action::MoveFocusedToPreviousMonitor)
                .unwrap();
            assert_eq!(state.active_workspace, 1);
            assert_eq!(find(state, "left-stay").workspace.0, 2);
            assert!(find(state, "left-stay").focused);
            state
                .dispatch(Action::MoveFocusedToPreviousMonitor)
                .unwrap();
            assert_eq!(state.active_workspace, 0);
            assert_eq!(find(state, "left-stay").workspace.0, 1);
            assert!(find(state, "left-stay").focused);

            // Moving a normal window onto a monitor with a maximized window clears that overlay.
            assert!(state.focus_window(right_other).unwrap());
            state.maximize_focused_window(Some(true));
            assert!(find(state, "right-other").maximized);
            assert!(state.focus_window(left_stay).unwrap());
            state.dispatch(Action::MoveFocusedToNextMonitor).unwrap();
            assert_eq!(state.active_workspace, 1);
            assert!(!find(state, "right-other").maximized);
            assert!(mapped(state, "right-other") && mapped(state, "left-stay"));
            assert!(find(state, "left-stay").focused);
            state
                .dispatch(Action::MoveFocusedToPreviousMonitor)
                .unwrap();

            // Moving a maximized window onto a monitor with a fullscreen window clears fullscreen
            // while preserving the moved window's own maximized state.
            assert!(state.focus_window(right_other).unwrap());
            let right_win = state.focused_window().unwrap();
            state.set_window_fullscreen(&right_win, true);
            assert!(find(state, "right-other").fullscreen);
            assert!(state.focus_window(left_stay).unwrap());
            state.maximize_focused_window(Some(true));
            state.dispatch(Action::MoveFocusedToNextMonitor).unwrap();
            assert_eq!(state.active_workspace, 1);
            assert!(!find(state, "right-other").fullscreen);
            assert!(find(state, "left-stay").maximized);
            assert!(find(state, "left-stay").focused);
            assert!(mapped(state, "left-stay"));
            state.maximize_focused_window(Some(false));
            state
                .dispatch(Action::MoveFocusedToPreviousMonitor)
                .unwrap();

            // Transient family (maximized parent + focused dialog + minimized child) moves together.
            assert!(state.focus_window(min_child).unwrap());
            state.minimize_focused_window();
            assert!(state.focus_window(parent).unwrap());
            state.maximize_focused_window(Some(true));
            assert!(state.focus_window(dialog).unwrap());
            state.dispatch(Action::MoveFocusedToNextMonitor).unwrap();
            assert_eq!(state.active_workspace, 1);
            for app in ["parent", "dialog", "min-child"] {
                assert_eq!(find(state, app).workspace.0, 2);
            }
            assert!(find(state, "parent").maximized);
            assert!(find(state, "dialog").floating);
            assert!(find(state, "dialog").focused);
            assert!(find(state, "min-child").minimized);
            assert!(state.workspaces[0].minimized_history.is_empty());
            assert_eq!(state.workspaces[1].minimized_history.len(), 1);
            assert!(mapped(state, "parent") && mapped(state, "dialog"));
            assert!(!mapped(state, "min-child"));
            assert!(mapped(state, "left-stay"));
            assert!(state.dispatch(Action::RestoreLastMinimized).is_ok());
            assert!(!find(state, "min-child").minimized);

            // Floating window is clamped to the smaller right output (960x600 at x=1280).
            assert!(state.focus_window(floater).unwrap());
            state.dispatch(Action::ToggleFloatingFocused).unwrap();
            if let Some(entry) = state.workspaces[0]
                .windows
                .iter_mut()
                .find(|entry| entry.id == floater)
            {
                entry.floating = Some(smithay::utils::Rectangle::new(
                    (1000, 700).into(),
                    (500, 400).into(),
                ));
            }
            state.relayout_active_workspace();
            state.dispatch(Action::MoveFocusedToNextMonitor).unwrap();
            let moved_floater = find(state, "floater");
            assert_eq!(moved_floater.workspace.0, 2);
            assert!(moved_floater.focused);
            let (geom, loc) = placement(state, "floater");
            assert!(
                geom.loc.x >= 1280 && loc.x >= 1280,
                "floater x={} loc.x={} should be on right output",
                geom.loc.x,
                loc.x
            );
            assert!(
                geom.loc.x + geom.size.w <= 1280 + 960,
                "floater right edge {} exceeds right output",
                geom.loc.x + geom.size.w
            );
            assert!(
                geom.loc.y + geom.size.h <= 600,
                "floater bottom edge {} exceeds right output",
                geom.loc.y + geom.size.h
            );

            // Closed lid disabling the internal output makes monitor moves safe no-ops.
            state.mark_internal_output("eDP-1");
            state.input_ext.lid_closed = true;
            assert!(state.adjacent_monitor_workspace(true).is_none());
            assert!(state.adjacent_monitor_workspace(false).is_none());
            state
                .dispatch(Action::MoveFocusedToPreviousMonitor)
                .unwrap();
            assert_eq!(find(state, "floater").workspace.0, 2);
            state.input_ext.lid_closed = false;

            // Keep `parent` referenced so rustc knows we checked it.
            assert_eq!(find(state, "parent").id, parent);
            assert_eq!(find(state, "min-child").id, min_child);
        });
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    while !thread.is_finished() {
        assert!(
            Instant::now() < deadline,
            "move_focused_to_monitor test timed out"
        );
        event_loop
            .dispatch(Duration::from_millis(2), &mut state)
            .unwrap();
        while let Ok(inspect) = requests.try_recv() {
            inspect(&mut state);
        }
        state.maintain_swipe();
        state.space.refresh();
        state.display_handle.flush_clients().unwrap();
    }
    thread.join().unwrap();
}

#[test]
#[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
fn focus_monitor_switches_focus_and_moves_cursor() {
    use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};

    let mut event_loop = EventLoop::try_new().unwrap();
    let mut state = Villain::new(
        &mut event_loop,
        Display::new().unwrap(),
        crate::config::RuntimeConfig::load().unwrap(),
    );
    let make_output = |state: &mut Villain, name: &str, size: (i32, i32), loc: (i32, i32)| {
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
        output.change_current_state(
            Some(Mode {
                size: size.into(),
                refresh: 60_000,
            }),
            None,
            Some(Scale::Integer(1)),
            Some(loc.into()),
        );
        state.space.map_output(&output, loc);
        output
    };
    let primary = make_output(&mut state, "eDP-1", (1280, 800), (0, 0));
    state.output_size = (1280, 800).into();
    state.pointer_location = (100.0, 120.0).into();

    // Single monitor: no-op and cursor stays put.
    state.dispatch(Action::FocusNextMonitor).unwrap();
    state.dispatch(Action::FocusPreviousMonitor).unwrap();
    assert_eq!(state.active_workspace, 0);
    assert_eq!(state.pointer_location, (100.0, 120.0).into());

    let (server, client) = UnixStream::pair().unwrap();
    state
        .display_handle
        .insert_client(server, Arc::new(crate::state::ClientState::default()))
        .unwrap();
    let (sender, requests) = mpsc::channel::<Inspect>();
    let primary_for_test = primary.clone();
    let thread = std::thread::spawn(move || {
        let conn = Connection::from_socket(client).unwrap();
        let (globals, mut queue) = registry_queue_init::<Client>(&conn).unwrap();
        let qh = queue.handle();
        let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).unwrap();
        let wm: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
        let mut client = Client::default();
        let mut windows = Vec::new();

        // Create one window on primary (ws 1).
        let s1 = compositor.create_surface(&qh, ());
        let x1 = wm.get_xdg_surface(&s1, &qh, ());
        let t1 = x1.get_toplevel(&qh, 1);
        t1.set_app_id("left-win".into());
        s1.commit();
        queue.roundtrip(&mut client).unwrap();
        queue.roundtrip(&mut client).unwrap();
        windows.push((s1, x1, t1));

        // Attach secondary (960x600 at x=1280) displaying empty ws 2.
        inspect(&sender, move |state| {
            let secondary = Output::new(
                "HDMI-A-1".into(),
                PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: "test".into(),
                    model: "test".into(),
                    serial_number: String::new(),
                },
            );
            secondary.change_current_state(
                Some(Mode {
                    size: (960, 600).into(),
                    refresh: 60_000,
                }),
                None,
                Some(Scale::Integer(1)),
                Some((1280, 0).into()),
            );
            state.space.map_output(&secondary, (1280, 0));
            state.output_layout = Some(crate::output_layout::OutputLayout::new(
                primary_for_test.clone(),
                secondary,
            ));
            state.relayout_active_workspace();
        });

        // Empty target monitor: cursor moves to target output center, keyboard focus clears.
        inspect(&sender, |state| {
            state.last_workspace = Some(5);
            state.overview_visible = true;
            state.session_lock.active = true;
            assert!(state.dispatch(Action::FocusNextMonitor).is_err());
            assert!(state.dispatch(Action::FocusPreviousMonitor).is_err());
            state.session_lock.active = false;

            state.dispatch(Action::FocusNextMonitor).unwrap();
            assert!(
                !state.overview_visible,
                "focusing another monitor closes overview"
            );
            assert_eq!(state.active_workspace, 1);
            assert_eq!(state.last_workspace, Some(5));
            assert!(state.focused_window().is_none());
            assert_eq!(state.pointer_location, (1760.0, 300.0).into());
            assert_eq!(state.pointer.current_location(), (1760.0, 300.0).into());
        });

        // Create a window on secondary (ws 2) while ws 2 is active.
        let s2 = compositor.create_surface(&qh, ());
        let x2 = wm.get_xdg_surface(&s2, &qh, ());
        let t2 = x2.get_toplevel(&qh, 2);
        t2.set_app_id("right-win".into());
        s2.commit();
        queue.roundtrip(&mut client).unwrap();
        queue.roundtrip(&mut client).unwrap();
        windows.push((s2, x2, t2));

        inspect(&sender, |state| {
            let center_of = |state: &Villain, app: &str| {
                let info = find(state, app);
                let index = info.workspace.0 as usize - 1;
                let (_, rect, ..) = state
                    .workspace_layout(index)
                    .into_iter()
                    .find(|(window, ..)| {
                        state.workspaces[index]
                            .windows
                            .iter()
                            .any(|entry| entry.id == info.id && entry.window == *window)
                    })
                    .unwrap();
                smithay::utils::Point::<f64, smithay::utils::Logical>::from((
                    f64::from(rect.loc.x) + f64::from(rect.size.w) / 2.0,
                    f64::from(rect.loc.y) + f64::from(rect.size.h) / 2.0,
                ))
            };

            let left_center = center_of(state, "left-win");
            let right_center = center_of(state, "right-win");

            // Wrap next from right -> left: window stays put, focus + cursor move to left-win.
            state.dispatch(Action::FocusNextMonitor).unwrap();
            assert_eq!(state.active_workspace, 0);
            assert!(find(state, "left-win").focused);
            assert_eq!(find(state, "left-win").workspace.0, 1);
            assert_eq!(find(state, "right-win").workspace.0, 2);
            assert_eq!(state.pointer_location, left_center);
            assert_eq!(state.pointer.current_location(), left_center);

            // Wrap previous from left -> right: focus + cursor move to right-win.
            state.dispatch(Action::FocusPreviousMonitor).unwrap();
            assert_eq!(state.active_workspace, 1);
            assert!(find(state, "right-win").focused);
            assert_eq!(state.pointer_location, right_center);
            assert_eq!(state.pointer.current_location(), right_center);

            // Previous from right -> left.
            state.dispatch(Action::FocusPreviousMonitor).unwrap();
            assert_eq!(state.active_workspace, 0);
            assert!(find(state, "left-win").focused);
            assert_eq!(state.pointer_location, left_center);

            // Next from left -> right.
            state.dispatch(Action::FocusNextMonitor).unwrap();
            assert_eq!(state.active_workspace, 1);
            assert!(find(state, "right-win").focused);
            assert_eq!(state.pointer_location, right_center);

            // Closed lid disabling internal output turns focus-monitor into a no-op.
            state.mark_internal_output("eDP-1");
            state.input_ext.lid_closed = true;
            state.dispatch(Action::FocusNextMonitor).unwrap();
            state.dispatch(Action::FocusPreviousMonitor).unwrap();
            assert_eq!(state.active_workspace, 1);
            assert_eq!(state.pointer_location, right_center);
            state.input_ext.lid_closed = false;
        });
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    while !thread.is_finished() {
        assert!(Instant::now() < deadline, "focus_monitor test timed out");
        event_loop
            .dispatch(Duration::from_millis(2), &mut state)
            .unwrap();
        while let Ok(inspect) = requests.try_recv() {
            inspect(&mut state);
        }
        state.maintain_swipe();
        state.space.refresh();
        state.display_handle.flush_clients().unwrap();
    }
    thread.join().unwrap();
}

#[test]
#[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
fn per_monitor_vrr_follows_fullscreen_overview_lock_and_monitor_moves() {
    use knave_config::{DisplayConfig, VrrMode};
    use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};

    let mut event_loop = EventLoop::try_new().unwrap();
    let mut state = Villain::new(
        &mut event_loop,
        Display::new().unwrap(),
        crate::config::RuntimeConfig::load().unwrap(),
    );
    let make_output = |state: &mut Villain, name: &str, size: (i32, i32), loc: (i32, i32)| {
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
        output.change_current_state(
            Some(Mode {
                size: size.into(),
                refresh: 144_000,
            }),
            None,
            Some(Scale::Integer(1)),
            Some(loc.into()),
        );
        state.space.map_output(&output, loc);
        output
    };
    let primary = make_output(&mut state, "eDP-1", (1280, 800), (0, 0));
    let secondary = make_output(&mut state, "DP-1", (1920, 1080), (1280, 0));
    state.output_size = (1280, 800).into();
    state.output_layout = Some(crate::output_layout::OutputLayout::new(
        primary.clone(),
        secondary.clone(),
    ));
    state.config.output.display = vec![DisplayConfig {
        name: "eDP-1".into(),
        mode: None,
        vrr: Some(VrrMode::Fullscreen),
        hdr: None,
        sdr_brightness: None,
        color_management: None,
        transform: None,
        scale: None,
        position: None,
        workspaces: None,
    }];

    let (server, client) = UnixStream::pair().unwrap();
    state
        .display_handle
        .insert_client(server, Arc::new(crate::state::ClientState::default()))
        .unwrap();
    let (sender, requests) = mpsc::channel::<Inspect>();
    let thread = std::thread::spawn(move || {
        let conn = Connection::from_socket(client).unwrap();
        let (globals, mut queue) = registry_queue_init::<Client>(&conn).unwrap();
        let qh = queue.handle();
        let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).unwrap();
        let wm: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
        let mut client = Client::default();

        let surface = compositor.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surface, &qh, ());
        let top = xdg.get_toplevel(&qh, 0);
        top.set_app_id("vrr-game".into());
        surface.commit();
        queue.roundtrip(&mut client).unwrap();
        queue.roundtrip(&mut client).unwrap();

        let primary_check = primary.clone();
        let secondary_check = secondary.clone();
        inspect(&sender, move |state| {
            assert!(!state.desired_vrr(&primary_check));
            assert!(!state.desired_vrr(&secondary_check));
        });

        top.set_fullscreen(None);
        surface.commit();
        queue.roundtrip(&mut client).unwrap();

        let p = primary.clone();
        let s = secondary.clone();
        inspect(&sender, move |state| {
            assert!(state.desired_vrr(&p), "fullscreen enables VRR on eDP-1");
            assert!(!state.desired_vrr(&s), "DP-1 remains off");

            state.overview_visible = true;
            assert!(!state.desired_vrr(&p), "overview pauses fullscreen VRR");
            state.overview_visible = false;
            assert!(state.desired_vrr(&p));

            state.session_lock.active = true;
            assert!(!state.desired_vrr(&p), "session lock pauses fullscreen VRR");
            state.session_lock.active = false;
            assert!(state.desired_vrr(&p));

            state.dispatch(Action::MinimizeFocused).unwrap();
            assert!(!state.desired_vrr(&p), "minimizing disables fullscreen VRR");
            state.dispatch(Action::RestoreLastMinimized).unwrap();
            assert!(state.desired_vrr(&p));

            // Switching eDP-1 to a hidden empty workspace disables fullscreen VRR on eDP-1.
            state.switch_workspace_immediate(2);
            assert!(!state.desired_vrr(&p));
            state.switch_workspace_immediate(0);
            assert!(state.desired_vrr(&p));

            // Moving fullscreen window to DP-1 clears eDP-1; DP-1 stays off until configured.
            state.dispatch(Action::MoveFocusedToNextMonitor).unwrap();
            assert!(!state.desired_vrr(&p));
            assert!(!state.desired_vrr(&s));

            // Enabling fullscreen VRR on DP-1 and always-on VRR on eDP-1 acts per output.
            state.config.output.display = vec![
                DisplayConfig {
                    name: "eDP-1".into(),
                    mode: None,
                    vrr: Some(VrrMode::On),
                    hdr: None,
                    sdr_brightness: None,
                    color_management: None,
                    transform: None,
                    scale: None,
                    position: None,
                    workspaces: None,
                },
                DisplayConfig {
                    name: "DP-1".into(),
                    mode: None,
                    vrr: Some(VrrMode::Fullscreen),
                    hdr: None,
                    sdr_brightness: None,
                    color_management: None,
                    transform: None,
                    scale: None,
                    position: None,
                    workspaces: None,
                },
            ];
            assert!(state.desired_vrr(&p));
            assert!(state.desired_vrr(&s));
        });

        top.unset_fullscreen();
        surface.commit();
        queue.roundtrip(&mut client).unwrap();

        let p = primary.clone();
        let s = secondary.clone();
        inspect(&sender, move |state| {
            assert!(state.desired_vrr(&p), "always-on VRR stays enabled");
            assert!(!state.desired_vrr(&s), "unfullscreen disables DP-1 VRR");
        });

        drop((top, xdg, surface));
        queue.roundtrip(&mut client).unwrap();
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    while !thread.is_finished() {
        assert!(Instant::now() < deadline, "per_monitor_vrr test timed out");
        event_loop
            .dispatch(Duration::from_millis(2), &mut state)
            .unwrap();
        while let Ok(inspect) = requests.try_recv() {
            inspect(&mut state);
        }
        state.maintain_swipe();
        state.space.refresh();
        state.display_handle.flush_clients().unwrap();
    }
    thread.join().unwrap();
}
