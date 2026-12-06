//! Native Wayland pointer-lock probe driven by the virtual-pointer protocol.
use super::*;
use std::sync::Mutex;
use wayland_protocols::wp::{
    pointer_constraints::zv1::client::{
        zwp_confined_pointer_v1, zwp_locked_pointer_v1, zwp_pointer_constraints_v1,
    },
    relative_pointer::zv1::client::{zwp_relative_pointer_manager_v1, zwp_relative_pointer_v1},
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1, zwlr_virtual_pointer_v1,
};

delegate_noop!(Client: ignore zwp_pointer_constraints_v1::ZwpPointerConstraintsV1);
delegate_noop!(Client: ignore zwp_confined_pointer_v1::ZwpConfinedPointerV1);
delegate_noop!(Client: ignore zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1);
delegate_noop!(Client: ignore zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1);
delegate_noop!(Client: ignore zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1);

type Deltas = Arc<Mutex<Vec<(f64, f64, f64, f64)>>>;

impl Dispatch<zwp_relative_pointer_v1::ZwpRelativePointerV1, Deltas> for Client {
    fn event(
        _: &mut Self,
        _: &zwp_relative_pointer_v1::ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        deltas: &Deltas,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let zwp_relative_pointer_v1::Event::RelativeMotion {
            dx,
            dy,
            dx_unaccel,
            dy_unaccel,
            ..
        } = event
        else {
            return;
        };
        deltas
            .lock()
            .unwrap()
            .push((dx, dy, dx_unaccel, dy_unaccel));
    }
}

impl Dispatch<zwp_locked_pointer_v1::ZwpLockedPointerV1, Arc<Mutex<bool>>> for Client {
    fn event(
        _: &mut Self,
        _: &zwp_locked_pointer_v1::ZwpLockedPointerV1,
        event: zwp_locked_pointer_v1::Event,
        locked: &Arc<Mutex<bool>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        *locked.lock().unwrap() = matches!(event, zwp_locked_pointer_v1::Event::Locked);
    }
}

#[test]
#[ignore = "manual pointer-lock regression probe; requires isolated XDG_RUNTIME_DIR"]
fn native_wayland_pointer_lock_probe() {
    let mut event_loop = EventLoop::try_new().unwrap();
    let mut config = crate::config::RuntimeConfig::load().unwrap();
    config.input.allow_virtual_pointer = true;
    config.output_scale = 1.0;
    let mut state = Villain::new(&mut event_loop, Display::new().unwrap(), config);
    let (server, client) = UnixStream::pair().unwrap();
    state
        .display_handle
        .insert_client(server, Arc::new(crate::state::ClientState::default()))
        .unwrap();
    let (sender, requests) = mpsc::channel::<Inspect>();
    let thread = std::thread::spawn(move || {
        let connection = Connection::from_socket(client).unwrap();
        let (globals, mut queue) = registry_queue_init::<Client>(&connection).unwrap();
        let qh = queue.handle();
        let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).unwrap();
        let wm: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
        let virtual_manager: zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1 =
            globals.bind(&qh, 1..=1, ()).unwrap();
        let input = virtual_manager.create_virtual_pointer(Some(&seat), &qh, ());
        let pointer = seat.get_pointer(&qh, ());
        let surface = compositor.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surface, &qh, ());
        let top = xdg.get_toplevel(&qh, 1);
        top.set_title("Knave pointer-lock probe".into());
        surface.commit();
        let mut client = Client::default();
        queue.roundtrip(&mut client).unwrap();
        assert!(client.configures.contains_key(&1));

        let path =
            std::env::temp_dir().join(format!("villain-pointer-lock-{}", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        std::fs::remove_file(path).unwrap();
        const WIDTH: i32 = 640;
        const HEIGHT: i32 = 480;
        const STRIDE: i32 = WIDTH * 4;
        file.set_len((STRIDE * HEIGHT) as u64).unwrap();
        let pool = shm.create_pool(file.as_fd(), STRIDE * HEIGHT, &qh, ());
        let buffer =
            pool.create_buffer(0, WIDTH, HEIGHT, STRIDE, wl_shm::Format::Xrgb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        queue.roundtrip(&mut client).unwrap();

        let (position, receive) = mpsc::channel();
        inspect(&sender, move |state| {
            let (_, rect, ..) = state.workspace_layout(0).remove(0);
            let center = rect.loc + smithay::utils::Point::from((rect.size.w / 2, rect.size.h / 2));
            position.send((center, state.output_size)).unwrap();
        });
        let (center, output) = receive.recv().unwrap();
        input.motion_absolute(
            1,
            center.x as u32,
            center.y as u32,
            output.w as u32,
            output.h as u32,
        );
        input.frame();
        queue.roundtrip(&mut client).unwrap();
        let &initial_local = client
            .pointer_positions
            .last()
            .expect("pointer entered the probe");
        eprintln!("Pointer entered the probe at surface coordinates {initial_local:?}");

        input.motion(2, 3.0, -2.0);
        input.frame();
        queue.roundtrip(&mut client).unwrap();
        assert_eq!(
            client.pointer_positions.last().copied(),
            Some((initial_local.0 + 3.0, initial_local.1 - 2.0)),
            "unlocked relative input should move the pointer"
        );
        eprintln!("Unlocked virtual relative input reached the probe as pointer position");
        input.motion(3, -3.0, 2.0);
        input.frame();
        queue.roundtrip(&mut client).unwrap();

        let missing: Vec<_> = [
            "zwp_relative_pointer_manager_v1",
            "zwp_pointer_constraints_v1",
        ]
        .into_iter()
        .filter(|interface| !has_global(&globals, interface))
        .collect();
        assert!(
            missing.is_empty(),
            "missing Wayland globals: {}",
            missing.join(", ")
        );

        let relative_manager: zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1 =
            globals.bind(&qh, 1..=1, ()).unwrap();
        let constraints: zwp_pointer_constraints_v1::ZwpPointerConstraintsV1 =
            globals.bind(&qh, 1..=1, ()).unwrap();
        let deltas: Deltas = Arc::default();
        let _relative = relative_manager.get_relative_pointer(&pointer, &qh, deltas.clone());
        let locked = Arc::new(Mutex::new(false));
        let lock = constraints.lock_pointer(
            &surface,
            &pointer,
            None,
            zwp_pointer_constraints_v1::Lifetime::Persistent,
            &qh,
            locked.clone(),
        );
        queue.roundtrip(&mut client).unwrap();
        assert!(
            *locked.lock().unwrap(),
            "focused pointer lock must activate"
        );

        client.pointer_positions.clear();
        for (time, dx, dy) in [(4, 9.0, -4.0), (5, -3.0, 7.0), (6, 5.0, 2.0)] {
            input.motion(time, dx, dy);
            input.frame();
        }
        queue.roundtrip(&mut client).unwrap();
        let observed = std::mem::take(&mut *deltas.lock().unwrap());
        eprintln!("Relative deltas while locked {observed:?}");
        assert_eq!(
            observed,
            [
                (9.0, -4.0, 9.0, -4.0),
                (-3.0, 7.0, -3.0, 7.0),
                (5.0, 2.0, 5.0, 2.0)
            ]
        );
        assert!(
            client.pointer_positions.is_empty(),
            "position events while locked"
        );
        inspect(&sender, move |state| {
            assert_eq!(state.pointer_location, center.to_f64())
        });

        inspect(&sender, |state| state.release_pointer_buttons());
        queue.roundtrip(&mut client).unwrap();
        assert!(
            *locked.lock().unwrap(),
            "idle button cleanup dropped pointer lock"
        );
        assert!(
            client.pointer_positions.is_empty(),
            "idle cleanup sent position events"
        );

        inspect(&sender, |state| state.switch_workspace_immediate(1));
        queue.roundtrip(&mut client).unwrap();
        assert!(
            !*locked.lock().unwrap(),
            "leaving the workspace must unlock"
        );
        inspect(&sender, |state| state.switch_workspace_immediate(0));
        queue.roundtrip(&mut client).unwrap();
        assert!(
            *locked.lock().unwrap(),
            "returning must reactivate the persistent lock"
        );
        client.pointer_positions.clear();
        input.motion(7, -4.0, 3.0);
        input.frame();
        queue.roundtrip(&mut client).unwrap();
        assert_eq!(
            std::mem::take(&mut *deltas.lock().unwrap()),
            [(-4.0, 3.0, -4.0, 3.0)]
        );
        assert!(
            client.pointer_positions.is_empty(),
            "position events after relock"
        );

        let hint = (initial_local.0 + 16.0, initial_local.1 + 8.0);
        let hinted_position = center.to_f64() + smithay::utils::Point::from((16.0, 8.0));
        lock.set_cursor_position_hint(hint.0, hint.1);
        surface.commit();
        queue.roundtrip(&mut client).unwrap();
        inspect(&sender, move |state| {
            assert_eq!(state.pointer_location, center.to_f64())
        });
        lock.destroy();
        queue.roundtrip(&mut client).unwrap();
        inspect(&sender, move |state| {
            assert_eq!(state.pointer_location, hinted_position)
        });
        assert!(
            deltas
                .lock()
                .unwrap()
                .iter()
                .all(|&delta| delta == (0.0, 0.0, 0.0, 0.0)),
            "unlock warp produced a nonzero relative delta"
        );

        client.pointer_positions.clear();
        input.motion(8, 2.0, -1.0);
        input.frame();
        queue.roundtrip(&mut client).unwrap();
        assert_eq!(client.pointer_positions, [(hint.0 + 2.0, hint.1 - 1.0)]);

        client.pointer_positions.clear();
        for _ in 0..5 {
            surface.damage(0, 0, WIDTH, HEIGHT);
            surface.commit();
            queue.roundtrip(&mut client).unwrap();
        }
        assert!(
            client.pointer_positions.is_empty(),
            "stationary client commits emitted absolute pointer motion"
        );
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    while !thread.is_finished() {
        assert!(Instant::now() < deadline, "pointer-lock probe timed out");
        event_loop
            .dispatch(Duration::from_millis(2), &mut state)
            .unwrap();
        while let Ok(inspect) = requests.try_recv() {
            inspect(&mut state);
        }
        state.space.refresh();
        state.display_handle.flush_clients().unwrap();
    }
    if let Err(panic) = thread.join() {
        std::panic::resume_unwind(panic);
    }
}
