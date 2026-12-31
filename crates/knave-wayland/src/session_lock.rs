//! Wayland `ext-session-lock-v1` runtime for `knave lock`.
//!
//! Uses a private Wayland connection (`WAYLAND_SOCKET` from Villain) and reuses
//! `GpuContext` + `WgpuPainter` so the lock screen matches Knave's typography,
//! theming, and rendering stack without sharing a process with the shell host.

use std::{
    collections::HashMap,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::Arc,
    time::Duration,
};

use knave_renderer::WgpuPainter;
use knave_ui::{
    DisplayList,
    toolkit::{Input, KeyModifiers},
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    protocol::{
        wl_compositor::WlCompositor,
        wl_keyboard::{self, WlKeyboard},
        wl_output::{self, WlOutput},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_surface::WlSurface,
    },
};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
    ext_session_lock_v1::{self, ExtSessionLockV1},
};
use xkbcommon::xkb;

use crate::{WaylandError, application, gpu::GpuContext};

/// Thread-safe wake handle shared with authentication workers.
#[derive(Clone)]
pub struct SessionLockWaker(Arc<OwnedFd>);

impl SessionLockWaker {
    pub fn wake(&self) {
        let count = 1u64.to_ne_bytes();
        // A saturated eventfd already has a pending wake.
        unsafe {
            libc::write(self.0.as_raw_fd(), count.as_ptr().cast(), count.len());
        }
    }
}

fn wake_event() -> Result<SessionLockWaker, WaylandError> {
    let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
    if fd < 0 {
        return Err(WaylandError::Dispatch(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    Ok(SessionLockWaker(Arc::new(unsafe {
        OwnedFd::from_raw_fd(fd)
    })))
}

/// Application contract implemented by `knave-shell::lock`.
pub trait SessionLockApp {
    fn set_waker(&mut self, waker: SessionLockWaker);
    fn locked(&mut self) {}
    /// Called on wake, after input, or at the update deadline.
    /// Returning `true` requests a redraw on all outputs.
    fn update(&mut self) -> bool {
        false
    }
    fn update_delay(&self) -> Duration;
    fn input(&mut self, event: Input);
    fn frame(&mut self, size: [f32; 2]) -> DisplayList;
    fn should_unlock(&self) -> bool {
        false
    }
}

struct LockSurfaceState {
    output_name: u32,
    wl_output: WlOutput,
    wl_surface: WlSurface,
    lock_surface: Option<ExtSessionLockSurfaceV1>,
    gpu_surface: Option<wgpu::Surface<'static>>,
    configured_size: Option<(u32, u32)>,
    width: u32,
    height: u32,
    scale: i32,
    configured: bool,
    dirty: bool,
}

struct LockRuntime {
    compositor: Option<WlCompositor>,
    lock_manager: Option<ExtSessionLockManagerV1>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    lock: Option<ExtSessionLockV1>,
    outputs: HashMap<u32, WlOutput>,
    output_scales: HashMap<u32, i32>,
    surfaces: Vec<LockSurfaceState>,
    focused_surface: Option<u32>,
    xkb_context: xkb::Context,
    xkb_keymap: Option<xkb::Keymap>,
    xkb_state: Option<xkb::State>,
    modifiers: KeyModifiers,
    gpu: Option<GpuContext>,
    finished: bool,
    locked: bool,
    dirty_all: bool,
    app: Box<dyn SessionLockApp>,
}

impl LockRuntime {
    fn new(app: Box<dyn SessionLockApp>) -> Self {
        Self {
            compositor: None,
            lock_manager: None,
            seat: None,
            keyboard: None,
            lock: None,
            outputs: HashMap::new(),
            output_scales: HashMap::new(),
            surfaces: Vec::new(),
            focused_surface: None,
            xkb_context: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            xkb_keymap: None,
            xkb_state: None,
            modifiers: KeyModifiers::default(),
            gpu: None,
            finished: false,
            locked: false,
            dirty_all: true,
            app,
        }
    }

    fn ensure_lock_surface(&mut self, output_name: u32, qh: &QueueHandle<Self>) {
        if self.surfaces.iter().any(|s| s.output_name == output_name) {
            return;
        }
        let (Some(compositor), Some(lock), Some(wl_output)) = (
            self.compositor.as_ref(),
            self.lock.as_ref(),
            self.outputs.get(&output_name),
        ) else {
            return;
        };
        let wl_surface = compositor.create_surface(qh, ());
        let lock_surface = lock.get_lock_surface(&wl_surface, wl_output, qh, output_name);
        let scale = self
            .output_scales
            .get(&output_name)
            .copied()
            .unwrap_or(1)
            .max(1);
        wl_surface.set_buffer_scale(scale);
        self.surfaces.push(LockSurfaceState {
            output_name,
            wl_output: wl_output.clone(),
            wl_surface,
            lock_surface: Some(lock_surface),
            gpu_surface: None,
            configured_size: None,
            width: 0,
            height: 0,
            scale,
            configured: false,
            dirty: true,
        });
    }

    fn update_modifiers(&mut self) {
        let Some(state) = &self.xkb_state else {
            self.modifiers = KeyModifiers::default();
            return;
        };
        self.modifiers = KeyModifiers {
            shift: state.mod_name_is_active(xkb::MOD_NAME_SHIFT, xkb::STATE_MODS_EFFECTIVE),
            control: state.mod_name_is_active(xkb::MOD_NAME_CTRL, xkb::STATE_MODS_EFFECTIVE),
            alt: state.mod_name_is_active(xkb::MOD_NAME_ALT, xkb::STATE_MODS_EFFECTIVE),
            logo: state.mod_name_is_active(xkb::MOD_NAME_LOGO, xkb::STATE_MODS_EFFECTIVE),
        };
    }

    fn mark_all_dirty(&mut self) {
        self.dirty_all = false;
        for surface in &mut self.surfaces {
            surface.dirty = true;
        }
    }

    fn render_pending(&mut self, conn: &Connection) {
        if self.dirty_all {
            self.mark_all_dirty();
        }
        for idx in 0..self.surfaces.len() {
            let (configured, dirty, width, height, scale) = {
                let s = &self.surfaces[idx];
                (s.configured, s.dirty, s.width, s.height, s.scale.max(1))
            };
            if !configured || !dirty || width == 0 || height == 0 {
                continue;
            }
            let pixel_w = width.saturating_mul(scale as u32).max(1);
            let pixel_h = height.saturating_mul(scale as u32).max(1);
            let wl_surface = self.surfaces[idx].wl_surface.clone();

            if self.gpu.is_none() {
                match GpuContext::open(conn, &wl_surface) {
                    Ok((gpu, gpu_surface)) => {
                        self.gpu = Some(gpu);
                        self.surfaces[idx].gpu_surface = Some(gpu_surface);
                    }
                    Err(error) => {
                        eprintln!("knave-lock: failed to initialize GPU renderer: {error}");
                        continue;
                    }
                }
            }
            let Some(gpu) = self.gpu.as_mut() else {
                continue;
            };
            if self.surfaces[idx].gpu_surface.is_none() {
                match gpu.create_surface(&wl_surface) {
                    Ok(gpu_surface) => self.surfaces[idx].gpu_surface = Some(gpu_surface),
                    Err(error) => {
                        eprintln!("knave-lock: failed to create lock surface: {error}");
                        continue;
                    }
                }
            }
            let surface = &mut self.surfaces[idx];
            let Some(gpu_surface) = surface.gpu_surface.as_ref() else {
                continue;
            };
            let Some(config) = gpu.surface_config(gpu_surface, pixel_w, pixel_h) else {
                continue;
            };
            let format = config.format;
            if surface.configured_size != Some((pixel_w, pixel_h)) {
                gpu_surface.configure(&gpu.device, &config);
                surface.configured_size = Some((pixel_w, pixel_h));
            }
            if let Err(error) = gpu.ensure_painter(format) {
                eprintln!("knave-lock: {error}");
                continue;
            }
            let render_list = self.app.frame([width as f32, height as f32]);
            let scaled;
            let render_list = if scale != 1 {
                scaled = crate::scale_list(&render_list, scale as f32);
                &scaled
            } else {
                &render_list
            };
            let frame = match gpu_surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(frame)
                | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
                _ => {
                    surface.configured_size = None;
                    continue;
                }
            };
            let view = frame
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());
            let opaque_root = render_list.clear_color.alpha == u8::MAX;
            let text_view = if opaque_root && gpu.supports_surface_view_formats() {
                WgpuPainter::paired_text_format(format).map(|fmt| {
                    frame.texture.create_view(&wgpu::TextureViewDescriptor {
                        format: Some(fmt),
                        ..Default::default()
                    })
                })
            } else {
                None
            };
            let [r, g, b, a] = render_list.clear_color.to_linear_rgba();
            let clear = wgpu::Color {
                r: r.into(),
                g: g.into(),
                b: b.into(),
                a: a.into(),
            };
            let mut encoder = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("knave-lock-frame"),
                });
            {
                let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("knave-lock-clear"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(clear),
                            store: wgpu::StoreOp::Store,
                        },
                        depth_slice: None,
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
            }
            gpu.encode_frame(
                &mut encoder,
                &view,
                text_view.as_ref(),
                (pixel_w, pixel_h),
                render_list,
            );
            wl_surface.set_buffer_scale(scale);
            gpu.queue.submit(Some(encoder.finish()));
            gpu.queue.present(frame);
            gpu.poll_cleanup();
            self.surfaces[idx].dirty = false;
        }
    }
}

impl Dispatch<WlRegistry, ()> for LockRuntime {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(6), qh, ()));
                }
                "ext_session_lock_manager_v1" if state.lock_manager.is_none() => {
                    state.lock_manager = Some(registry.bind::<ExtSessionLockManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind::<WlSeat, _, _>(name, version.min(9), qh, ()));
                }
                "wl_output" => {
                    let output = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, name);
                    state.outputs.insert(name, output);
                    state.output_scales.entry(name).or_insert(1);
                    if state.lock.is_some() {
                        state.ensure_lock_surface(name, qh);
                    }
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                state.outputs.remove(&name);
                state.output_scales.remove(&name);
                if let Some(pos) = state.surfaces.iter().position(|s| s.output_name == name) {
                    let surface = state.surfaces.remove(pos);
                    if let Some(lock_surface) = surface.lock_surface {
                        lock_surface.destroy();
                    }
                    drop(surface.gpu_surface);
                    surface.wl_surface.destroy();
                    surface.wl_output.release();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlCompositor, ()> for LockRuntime {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: wayland_client::protocol::wl_compositor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSurface, ()> for LockRuntime {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wayland_client::protocol::wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlOutput, u32> for LockRuntime {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        output_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Scale { factor } = event {
            let scale = factor.max(1);
            state.output_scales.insert(*output_name, scale);
            if let Some(surface) = state
                .surfaces
                .iter_mut()
                .find(|s| s.output_name == *output_name)
                && surface.scale != scale
            {
                surface.scale = scale;
                surface.dirty = true;
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for LockRuntime {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: wayland_client::WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(qh, ()));
            } else if !caps.contains(wl_seat::Capability::Keyboard)
                && let Some(kb) = state.keyboard.take()
            {
                kb.release();
                state.focused_surface = None;
            }
        }
    }
}

impl Dispatch<WlKeyboard, ()> for LockRuntime {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap { format, fd, size } => {
                if matches!(
                    format,
                    wayland_client::WEnum::Value(wl_keyboard::KeymapFormat::XkbV1)
                ) && let Ok(Some(keymap)) = unsafe {
                    xkb::Keymap::new_from_fd(
                        &state.xkb_context,
                        fd,
                        size as usize,
                        xkb::KEYMAP_FORMAT_TEXT_V1,
                        xkb::KEYMAP_COMPILE_NO_FLAGS,
                    )
                } {
                    state.xkb_state = Some(xkb::State::new(&keymap));
                    state.xkb_keymap = Some(keymap);
                    state.update_modifiers();
                }
            }
            wl_keyboard::Event::Enter { surface, .. } => {
                state.focused_surface = Some(surface.id().protocol_id());
            }
            wl_keyboard::Event::Leave { .. } => {
                state.focused_surface = None;
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                if let Some(xkb_state) = state.xkb_state.as_mut() {
                    xkb_state.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                    state.update_modifiers();
                }
            }
            wl_keyboard::Event::Key {
                key,
                state: key_state,
                ..
            } if state.focused_surface.is_some() => {
                let pressed = matches!(
                    key_state,
                    wayland_client::WEnum::Value(wl_keyboard::KeyState::Pressed)
                );
                let evdev_code = xkb::Keycode::new(key + 8);
                let (keysym, utf8) = if let Some(xkb_state) = state.xkb_state.as_ref() {
                    (
                        xkb_state.key_get_one_sym(evdev_code),
                        xkb_state.key_get_utf8(evdev_code),
                    )
                } else {
                    (xkb::Keysym::NoSymbol, String::new())
                };
                state.app.input(Input::Key {
                    key: application::key(keysym.raw()),
                    pressed,
                    repeat: false,
                    modifiers: state.modifiers,
                });
                if pressed
                    && !state.modifiers.control
                    && !state.modifiers.alt
                    && !state.modifiers.logo
                    && !utf8.is_empty()
                    && utf8.chars().any(|c| !c.is_control())
                {
                    state.app.input(Input::Text(utf8));
                }
                state.dirty_all |= pressed;
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockManagerV1, ()> for LockRuntime {
    fn event(
        _: &mut Self,
        _: &ExtSessionLockManagerV1,
        _: wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtSessionLockV1, ()> for LockRuntime {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_session_lock_v1::Event::Locked => {
                state.locked = true;
                state.app.locked();
                state.dirty_all = true;
            }
            ext_session_lock_v1::Event::Finished => {
                state.finished = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, u32> for LockRuntime {
    fn event(
        state: &mut Self,
        lock_surface: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        output_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            lock_surface.ack_configure(serial);
            if let Some(surface) = state
                .surfaces
                .iter_mut()
                .find(|s| s.output_name == *output_name)
            {
                surface.width = width;
                surface.height = height;
                surface.configured = true;
                surface.dirty = true;
            }
        }
    }
}

/// Runs an `ext-session-lock-v1` client until it unlocks cleanly or finishes.
pub fn run_session_lock(app: Box<dyn SessionLockApp>) -> Result<(), WaylandError> {
    let conn = Connection::connect_to_env().map_err(|e| WaylandError::Connect(e.to_string()))?;
    let display = conn.display();
    let mut queue = conn.new_event_queue::<LockRuntime>();
    let qh = queue.handle();

    let waker = wake_event()?;
    let mut runtime = LockRuntime::new(app);
    runtime.app.set_waker(waker.clone());

    let _registry = display.get_registry(&qh, ());
    queue
        .roundtrip(&mut runtime)
        .map_err(|e| WaylandError::Dispatch(e.to_string()))?;

    let lock_manager = runtime.lock_manager.clone().ok_or_else(|| {
        WaylandError::Dispatch("compositor does not expose ext_session_lock_manager_v1".into())
    })?;
    if runtime.compositor.is_none() {
        return Err(WaylandError::Dispatch(
            "compositor does not expose wl_compositor".into(),
        ));
    }

    let lock = lock_manager.lock(&qh, ());
    runtime.lock = Some(lock);
    let output_names: Vec<u32> = runtime.outputs.keys().copied().collect();
    for name in output_names {
        runtime.ensure_lock_surface(name, &qh);
    }

    queue
        .roundtrip(&mut runtime)
        .map_err(|e| WaylandError::Dispatch(e.to_string()))?;
    runtime.render_pending(&conn);
    conn.flush()
        .map_err(|e| WaylandError::Dispatch(e.to_string()))?;

    loop {
        if runtime.finished {
            return Err(WaylandError::Dispatch(
                "session lock finished by compositor".into(),
            ));
        }
        if runtime.locked && runtime.app.should_unlock() {
            if let Some(lock) = runtime.lock.take() {
                lock.unlock_and_destroy();
            }
            queue
                .roundtrip(&mut runtime)
                .map_err(|e| WaylandError::Dispatch(e.to_string()))?;
            return Ok(());
        }

        queue
            .dispatch_pending(&mut runtime)
            .map_err(|e| WaylandError::Dispatch(e.to_string()))?;
        if runtime.app.update() {
            runtime.dirty_all = true;
        }
        if runtime.finished || (runtime.locked && runtime.app.should_unlock()) {
            continue;
        }
        runtime.render_pending(&conn);
        if let Err(error) = conn.flush() {
            return Err(WaylandError::Dispatch(error.to_string()));
        }

        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let mut fds = [
            libc::pollfd {
                fd: waker.0.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let mut delay = runtime.app.update_delay();
        if runtime
            .surfaces
            .iter()
            .any(|surface| surface.dirty && surface.configured)
        {
            delay = delay.min(Duration::from_secs(1));
        }
        let timeout = delay.as_millis().clamp(1, i32::MAX as u128) as i32;
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(WaylandError::Dispatch(err.to_string()));
        }
        if fds[0].revents & libc::POLLIN != 0 {
            let mut count = 0u64;
            unsafe {
                libc::read(waker.0.as_raw_fd(), (&mut count as *mut u64).cast(), 8);
            }
        }
        if fds[1].revents != 0 {
            guard
                .read()
                .map_err(|error| WaylandError::Dispatch(error.to_string()))?;
        }
    }
}
