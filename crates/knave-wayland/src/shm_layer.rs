//! Pure `wl_shm` Wayland layer-shell host with zero GPU / wgpu allocations.

use std::{
    ffi::CStr,
    io,
    num::NonZeroU32,
    os::fd::{AsFd, AsRawFd},
    ptr::NonNull,
};

use rustix::fs::{MemfdFlags, ftruncate, memfd_create};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData},
    delegate_registry,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::{EventLoop, channel},
        calloop_wayland_source::WaylandSource,
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        WaylandSurface,
        wlr_layer::{LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
    },
    shm::{Shm, ShmHandler},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::registry_queue_init,
    protocol::{wl_buffer, wl_output, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::wp::{
    fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1},
    viewporter::client::{wp_viewport, wp_viewporter},
};

use super::{
    OutputTarget, RuntimeWake, WakeSender, WaylandError,
    application::{SurfaceOptions, Waker, validate_options},
    apply_layer_settings, fractional_scale_from_protocol, harness_ready, scaled_buffer_dimension,
};

const SHM_NAME: &CStr = c"knave-shm-layer";

/// Static/infrequently updated layer-shell application backed by `wl_shm`
/// `Xrgb8888` buffers without initializing a GPU context.
pub trait ShmLayerApp {
    /// Gives the application a wake handle so background threads can request a redraw.
    fn set_waker(&mut self, _waker: Waker) {}
    /// Drains any pending asynchronous updates before rendering.
    fn update(&mut self) {}
    /// Returns `true` when updated state requires rendering and attaching a new buffer.
    fn needs_redraw(&self) -> bool {
        false
    }
    /// Renders `width` x `height` pixels in little-endian `Xrgb8888` (`[B, G, R, X]`)
    /// with row stride `width * 4` bytes.
    fn render(&mut self, width: u32, height: u32, pixels: &mut [u8]);
}

/// Hosts a pure `wl_shm` layer surface on the compositor's default output.
pub fn run_shm_layer(
    options: SurfaceOptions,
    app: impl ShmLayerApp + 'static,
) -> Result<(), WaylandError> {
    run_shm_layer_on_output(options, app, OutputTarget::Compositor)
}

/// Hosts a pure `wl_shm` layer surface on the selected output.
pub fn run_shm_layer_on_output(
    options: SurfaceOptions,
    app: impl ShmLayerApp + 'static,
    output_target: OutputTarget,
) -> Result<(), WaylandError> {
    validate_options(&options)?;

    let connection = Connection::connect_to_env().map_err(|error| {
        WaylandError::Connect(format!(
            "{error}; start the Knave compositor and use its WAYLAND_DISPLAY"
        ))
    })?;
    let (globals, event_queue) = registry_queue_init(&connection)
        .map_err(|error| WaylandError::Globals(error.to_string()))?;
    let queue_handle = event_queue.handle();

    let compositor = CompositorState::bind(&globals, &queue_handle)
        .map_err(|error| WaylandError::Compositor(error.to_string()))?;
    let shm =
        Shm::bind(&globals, &queue_handle).map_err(|error| WaylandError::Shm(error.to_string()))?;
    let layer_shell = LayerShell::bind(&globals, &queue_handle)
        .map_err(|error| WaylandError::LayerShell(error.to_string()))?;

    let fractional_scale_manager = globals
        .bind::<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, _, _>(
            &queue_handle,
            1..=1,
            (),
        )
        .ok();
    let viewporter_manager = globals
        .bind::<wp_viewporter::WpViewporter, _, _>(&queue_handle, 1..=1, ())
        .ok();

    let output_state = OutputState::new(&globals, &queue_handle);
    let output = match output_target {
        OutputTarget::Compositor => None,
        OutputTarget::Secondary => Some(
            output_state
                .outputs()
                .nth(1)
                .ok_or_else(|| WaylandError::Globals("the second output is unavailable".into()))?,
        ),
        OutputTarget::Index(index) => {
            Some(output_state.outputs().nth(index).ok_or_else(|| {
                WaylandError::Globals("the requested output is unavailable".into())
            })?)
        }
    };

    let surface = compositor.create_surface(&queue_handle);
    let (fractional_scale, viewport) = match (
        fractional_scale_manager.as_ref(),
        viewporter_manager.as_ref(),
    ) {
        (Some(scale_manager), Some(viewport_manager)) => (
            Some(scale_manager.get_fractional_scale(&surface, &queue_handle, ())),
            Some(viewport_manager.get_viewport(&surface, &queue_handle, ())),
        ),
        _ => (None, None),
    };
    let layer = layer_shell.create_layer_surface(
        &queue_handle,
        surface,
        options.layer.wayland(),
        Some(options.namespace.as_str()),
        output.as_ref(),
    );
    apply_layer_settings(&layer, super::ShellRole::Overview, Some(&options));
    if fractional_scale.is_some() && viewport.is_some() {
        layer.wl_surface().set_buffer_scale(1);
    }
    layer.commit();

    let mut event_loop: EventLoop<ShmRuntime> =
        EventLoop::try_new().map_err(|error| WaylandError::Dispatch(error.to_string()))?;
    WaylandSource::new(connection, event_queue)
        .insert(event_loop.handle())
        .map_err(|error| WaylandError::Dispatch(error.to_string()))?;

    let (wake_sender, wake_channel) = channel::sync_channel(1);
    let wake_qh = queue_handle.clone();
    event_loop
        .handle()
        .insert_source(wake_channel, move |event, _, state| match event {
            channel::Event::Msg(RuntimeWake::Redraw) => state.request_draw(&wake_qh),
            channel::Event::Closed => state.exit = true,
        })
        .map_err(|error| WaylandError::Dispatch(error.to_string()))?;

    let mut app: Box<dyn ShmLayerApp> = Box::new(app);
    app.set_waker(Waker::new(wake_sender.clone()));

    let mut state = ShmRuntime {
        harness_ready: harness_ready::ReadySignal::from_env(
            options.namespace.as_str(),
            output_target,
        ),
        harness_error: None,
        _wake_sender: wake_sender,
        shm,
        _fractional_scale_manager: fractional_scale_manager,
        _viewporter_manager: viewporter_manager,
        fractional_scale,
        viewport,
        registry_state: RegistryState::new(&globals),
        output_state,
        layer,
        app,
        options,
        integer_scale: 1,
        preferred_scale: 1.0,
        width: 1,
        height: 1,
        configured: false,
        dirty: true,
        frame_pending: false,
        surface_buffer_attached: false,
        buffers: Vec::new(),
        exit: false,
    };

    while !state.exit {
        event_loop
            .dispatch(None, &mut state)
            .map_err(|error| WaylandError::Dispatch(error.to_string()))?;
    }

    for buffer in state.buffers.drain(..) {
        buffer.destroy();
    }
    if let Some(error) = state.harness_error.take() {
        return Err(WaylandError::HarnessReadiness(error));
    }
    Ok(())
}

struct MmapGuard {
    ptr: NonNull<libc::c_void>,
    len: usize,
}

impl MmapGuard {
    fn map(fd: &impl AsRawFd, len: usize) -> io::Result<Self> {
        // SAFETY: maps `len` read/write shared bytes from a validated memfd
        // descriptor; `Drop` calls `munmap` with the same pointer and length.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let ptr = NonNull::new(ptr).ok_or_else(|| io::Error::other("mmap returned null"))?;
        Ok(Self { ptr, len })
    }

    fn as_slice_mut(&mut self) -> &mut [u8] {
        // SAFETY: `self.ptr` points to a unique `MAP_SHARED` region of `self.len` bytes.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr().cast::<u8>(), self.len) }
    }
}

impl Drop for MmapGuard {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` came from `MmapGuard::map`.
        unsafe {
            libc::munmap(self.ptr.as_ptr(), self.len);
        }
    }
}

struct ShmRuntime {
    harness_ready: harness_ready::ReadySignal,
    harness_error: Option<io::Error>,
    _wake_sender: WakeSender,
    shm: Shm,
    _fractional_scale_manager: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    _viewporter_manager: Option<wp_viewporter::WpViewporter>,
    fractional_scale: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    viewport: Option<wp_viewport::WpViewport>,
    registry_state: RegistryState,
    output_state: OutputState,
    layer: LayerSurface,
    app: Box<dyn ShmLayerApp>,
    options: SurfaceOptions,
    integer_scale: u32,
    preferred_scale: f64,
    width: u32,
    height: u32,
    configured: bool,
    dirty: bool,
    frame_pending: bool,
    surface_buffer_attached: bool,
    buffers: Vec<wl_buffer::WlBuffer>,
    exit: bool,
}

impl ShmRuntime {
    fn fractional_scaling(&self) -> bool {
        self.fractional_scale.is_some() && self.viewport.is_some()
    }

    fn render_scale(&self) -> f64 {
        if self.fractional_scaling() {
            self.preferred_scale
        } else {
            f64::from(self.integer_scale)
        }
    }

    fn set_viewport_destination(&self) {
        if let Some(viewport) = &self.viewport {
            viewport.set_destination(
                i32::try_from(self.width).unwrap_or(i32::MAX),
                i32::try_from(self.height).unwrap_or(i32::MAX),
            );
        }
    }

    fn notify_harness_ready(&mut self) {
        if self.configured
            && self.surface_buffer_attached
            && let Err(error) = self.harness_ready.notify()
        {
            self.harness_error = Some(error);
            self.exit = true;
        }
    }

    fn request_draw(&mut self, qh: &QueueHandle<Self>) {
        if self.configured && !self.frame_pending {
            self.draw(qh);
        }
    }

    fn draw(&mut self, qh: &QueueHandle<Self>) {
        if self.exit || !self.configured {
            return;
        }
        self.app.update();
        if !self.dirty && !self.app.needs_redraw() {
            return;
        }
        self.dirty = false;

        let scale = self.render_scale();
        let pixel_w = scaled_buffer_dimension(self.width.max(1), scale);
        let pixel_h = scaled_buffer_dimension(self.height.max(1), scale);
        let Some(stride) = pixel_w.checked_mul(4) else {
            self.exit = true;
            return;
        };
        let Some(len) = usize::try_from(stride)
            .ok()
            .and_then(|s| usize::try_from(pixel_h).ok().and_then(|h| s.checked_mul(h)))
        else {
            self.exit = true;
            return;
        };
        if len == 0 || i32::try_from(len).is_err() || i32::try_from(stride).is_err() {
            self.exit = true;
            return;
        }

        let fd = match memfd_create(SHM_NAME, MemfdFlags::CLOEXEC) {
            Ok(fd) => fd,
            Err(error) => {
                eprintln!("knave-shell: wl_shm memfd_create failed: {error}");
                self.exit = true;
                return;
            }
        };
        if let Err(error) = ftruncate(&fd, len as u64) {
            eprintln!("knave-shell: wl_shm ftruncate failed: {error}");
            self.exit = true;
            return;
        }
        let mut mapping = match MmapGuard::map(&fd, len) {
            Ok(mapping) => mapping,
            Err(error) => {
                eprintln!("knave-shell: wl_shm mmap failed: {error}");
                self.exit = true;
                return;
            }
        };

        self.app.render(pixel_w, pixel_h, mapping.as_slice_mut());
        drop(mapping);

        let pool = self
            .shm
            .wl_shm()
            .create_pool(fd.as_fd(), len as i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            pixel_w as i32,
            pixel_h as i32,
            stride as i32,
            wl_shm::Format::Xrgb8888,
            qh,
            (),
        );
        // Destroy the pool handle immediately so the client holds no mmap VMA or
        // pool reference once the compositor finishes reading the attached buffer.
        pool.destroy();
        drop(fd);

        let surface = self.layer.wl_surface();
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, pixel_w as i32, pixel_h as i32);
        surface.frame(qh, FrameCallbackData(surface.clone()));
        surface.commit();

        self.buffers.push(buffer);
        self.frame_pending = true;
        self.surface_buffer_attached = true;
    }
}

impl CompositorHandler for ShmRuntime {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if surface != self.layer.wl_surface() {
            return;
        }
        let old_scale = self.render_scale();
        self.integer_scale = new_factor.clamp(1, 8) as u32;
        if self.fractional_scaling() {
            surface.set_buffer_scale(1);
            return;
        }
        surface.set_buffer_scale(self.integer_scale as i32);
        if old_scale != self.render_scale() {
            self.dirty = true;
            self.request_draw(qh);
        }
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        if surface != self.layer.wl_surface() {
            return;
        }
        if self.surface_buffer_attached {
            self.notify_harness_ready();
        }
        self.frame_pending = false;
        self.draw(qh);
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for ShmRuntime {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }
}

impl LayerShellHandler for ShmRuntime {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _layer: &LayerSurface) {
        self.exit = true;
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        _layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        let requested = self.options.size.map_or((0, 0), |s| (s[0], s[1]));
        let next_w =
            NonZeroU32::new(configure.new_size.0).map_or(requested.0.max(1), NonZeroU32::get);
        let next_h =
            NonZeroU32::new(configure.new_size.1).map_or(requested.1.max(1), NonZeroU32::get);
        if self.width != next_w || self.height != next_h {
            self.dirty = true;
        }
        self.width = next_w;
        self.height = next_h;
        self.set_viewport_destination();
        self.configured = true;
        self.frame_pending = false;
        self.draw(qh);
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for ShmRuntime {
    fn event(
        state: &mut Self,
        _proxy: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            let next = fractional_scale_from_protocol(scale);
            if state.preferred_scale != next {
                state.preferred_scale = next;
                state.set_viewport_destination();
                state.dirty = true;
                state.request_draw(qh);
            }
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for ShmRuntime {
    fn event(
        state: &mut Self,
        proxy: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            proxy.destroy();
            state.buffers.retain(|candidate| candidate != proxy);
        }
    }
}

delegate_noop!(ShmRuntime: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
delegate_noop!(ShmRuntime: ignore wp_viewporter::WpViewporter);
delegate_noop!(ShmRuntime: ignore wp_viewport::WpViewport);
delegate_noop!(ShmRuntime: ignore wl_shm_pool::WlShmPool);

delegate_registry!(ShmRuntime);

impl ProvidesRegistryState for ShmRuntime {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState];
}

smithay_client_toolkit::delegate_dispatch2!(ShmRuntime);

impl ShmHandler for ShmRuntime {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}
