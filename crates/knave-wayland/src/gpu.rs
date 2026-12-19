//! Shared low-memory GPU context and Wayland EGL-first adapter selection.

use std::ptr::NonNull;

use knave_renderer::{RenderList, WgpuPainter};
use wayland_client::{Connection, Proxy, protocol::wl_surface::WlSurface};
use wgpu::rwh::{
    DisplayHandle, HasDisplayHandle, RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle,
    WaylandWindowHandle,
};

use crate::WaylandError;

const MB: u64 = 1024 * 1024;
// Keep initial wgpu sub-allocation blocks modest for small 2D desktop surfaces
// instead of wgpu's default 128 MiB device + 64 MiB host blocks per process.
const MIN_SUBALLOCATED_BLOCK_BYTES: u64 = 4 * MB;
const MAX_SUBALLOCATED_BLOCK_BYTES: u64 = 16 * MB;

const OVERRIDE_ENV_VARS: &[&str] = &[
    "WGPU_BACKEND",
    "WGPU_ADAPTER_NAME",
    "WGPU_POWER_PREF",
    "DRI_PRIME",
    "__NV_PRIME_RENDER_OFFLOAD",
    "VK_DRIVER_FILES",
    "VK_ICD_FILENAMES",
    "VK_LOADER_DRIVERS_SELECT",
    "VK_LOADER_DRIVERS_DISABLE",
    "MESA_VK_DEVICE_SELECT",
];

#[derive(Clone, Debug)]
struct WaylandDisplay(Connection);

impl HasDisplayHandle for WaylandDisplay {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, wgpu::rwh::HandleError> {
        let raw = WaylandDisplayHandle::new(
            NonNull::new(self.0.backend().display_ptr().cast())
                .expect("Wayland connection returned a null display pointer"),
        );
        // SAFETY: `raw` points to the `wl_display` owned by `self.0` for the
        // duration of `&self`.
        Ok(unsafe { DisplayHandle::borrow_raw(RawDisplayHandle::Wayland(raw)) })
    }
}

/// Frees Mesa's GLSL builtin-function library, about 5 MiB of heap that Mesa
/// otherwise keeps for the context's lifetime. A later pipeline compile
/// rebuilds it on demand. Other backends have no equivalent and are skipped.
fn release_shader_compiler(device: &wgpu::Device) {
    // SAFETY: the HAL device is only borrowed to reach its GL context.
    let Some(hal) = (unsafe { device.as_hal::<wgpu::hal::api::Gles>() }) else {
        return;
    };
    let context = hal.context();
    let Some(release) = context
        .egl_instance()
        .and_then(|egl| egl.get_proc_address("glReleaseShaderCompiler"))
    else {
        return;
    };
    // The lock makes wgpu's context current on this thread for the call.
    let _current = context.lock();
    release();
    // glibc keeps freed heap pages mapped; hand them back to the system.
    #[cfg(target_env = "gnu")]
    unsafe {
        libc::malloc_trim(0);
    }
}

pub(crate) struct GpuContext {
    // Drop GPU resources and device before the instance and Wayland connection.
    painter: Option<(wgpu::TextureFormat, WgpuPainter)>,
    pub(crate) queue: wgpu::Queue,
    pub(crate) device: wgpu::Device,
    adapter: wgpu::Adapter,
    instance: wgpu::Instance,
    connection: Connection,
    supports_surface_view_formats: bool,
    /// A new painter compiled pipelines; release the GLSL compiler after its first frame.
    release_compiler: bool,
}

impl GpuContext {
    /// Open the shared wgpu instance, adapter, device, and initial surface for
    /// `wl_surface`.
    pub(crate) fn open(
        connection: &Connection,
        wl_surface: &WlSurface,
    ) -> Result<(Self, wgpu::Surface<'static>), WaylandError> {
        #[cfg(target_os = "linux")]
        if wayland_egl_first()
            && let Ok(pair) = Self::try_open_wayland_egl(connection, wl_surface)
        {
            return Ok(pair);
        }

        let descriptor = wgpu::InstanceDescriptor::new_with_display_handle_from_env(Box::new(
            WaylandDisplay(connection.clone()),
        ));
        let instance = wgpu::Instance::new(descriptor);
        let surface = create_wgpu_surface(&instance, connection, wl_surface)?;
        let adapter = pollster::block_on(knave_renderer::select_adapter(&instance, Some(&surface)))
            .map_err(|error| WaylandError::Adapter(error.to_string()))?;
        Self::finish_open(connection.clone(), instance, surface, adapter)
    }

    #[cfg(target_os = "linux")]
    fn try_open_wayland_egl(
        connection: &Connection,
        wl_surface: &WlSurface,
    ) -> Result<(Self, wgpu::Surface<'static>), WaylandError> {
        // Prefer hardware EGL on the active Wayland display before letting wgpu
        // probe Vulkan ICDs and wake a discrete GPU on hybrid laptops.
        let mut descriptor = wgpu::InstanceDescriptor::new_with_display_handle(Box::new(
            WaylandDisplay(connection.clone()),
        ));
        descriptor.backends = wgpu::Backends::GL;
        let instance = wgpu::Instance::new(descriptor);
        let surface = create_wgpu_surface(&instance, connection, wl_surface)?;
        let adapter = pollster::block_on(knave_renderer::select_adapter(&instance, Some(&surface)))
            .map_err(|error| WaylandError::Adapter(error.to_string()))?;
        if adapter.get_info().device_type == wgpu::DeviceType::Cpu
            || !surface
                .get_capabilities(&adapter)
                .formats
                .iter()
                .any(wgpu::TextureFormat::is_srgb)
        {
            return Err(WaylandError::Adapter(
                "Wayland EGL has no hardware sRGB surface".into(),
            ));
        }
        Self::finish_open(connection.clone(), instance, surface, adapter)
    }

    fn finish_open(
        connection: Connection,
        instance: wgpu::Instance,
        surface: wgpu::Surface<'static>,
        adapter: wgpu::Adapter,
    ) -> Result<(Self, wgpu::Surface<'static>), WaylandError> {
        let supports_surface_view_formats = adapter
            .get_downlevel_capabilities()
            .flags
            .contains(wgpu::DownlevelFlags::SURFACE_VIEW_FORMATS);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("knave-shell"),
            memory_hints: wgpu::MemoryHints::Manual {
                suballocated_device_memory_block_size: MIN_SUBALLOCATED_BLOCK_BYTES
                    ..MAX_SUBALLOCATED_BLOCK_BYTES,
            },
            ..Default::default()
        }))
        .map_err(|error| WaylandError::Device(error.to_string()))?;
        Ok((
            Self {
                painter: None,
                queue,
                device,
                adapter,
                instance,
                connection,
                supports_surface_view_formats,
                release_compiler: false,
            },
            surface,
        ))
    }

    pub(crate) fn create_surface(
        &self,
        wl_surface: &WlSurface,
    ) -> Result<wgpu::Surface<'static>, WaylandError> {
        create_wgpu_surface(&self.instance, &self.connection, wl_surface)
    }

    pub(crate) fn surface_config(
        &self,
        surface: &wgpu::Surface<'_>,
        pixel_width: u32,
        pixel_height: u32,
    ) -> Option<wgpu::SurfaceConfiguration> {
        let mut config =
            surface.get_default_config(&self.adapter, pixel_width.max(1), pixel_height.max(1))?;
        let capabilities = surface.get_capabilities(&self.adapter);
        let Some(format) = capabilities.formats.into_iter().find(|f| f.is_srgb()) else {
            eprintln!("knave-shell: GPU surface does not support an sRGB output format");
            return None;
        };
        config.format = format;
        if self.supports_surface_view_formats {
            let Some(text_view_format) = WgpuPainter::paired_text_format(config.format) else {
                eprintln!("knave-shell: sRGB output format has no compatible Unorm text view");
                return None;
            };
            config.view_formats = vec![text_view_format];
        }
        if capabilities
            .alpha_modes
            .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
        {
            config.alpha_mode = wgpu::CompositeAlphaMode::PreMultiplied;
        }
        Some(config)
    }

    pub(crate) fn supports_surface_view_formats(&self) -> bool {
        self.supports_surface_view_formats
    }

    pub(crate) fn ensure_painter(
        &mut self,
        format: wgpu::TextureFormat,
    ) -> Result<&mut WgpuPainter, WaylandError> {
        let needs_recreate = self
            .painter
            .as_ref()
            .is_none_or(|(current, _)| *current != format);
        if needs_recreate {
            let painter = WgpuPainter::new(&self.device, &self.queue, format).map_err(|error| {
                WaylandError::Dispatch(format!("cannot create renderer: {error}"))
            })?;
            self.painter = Some((format, painter));
            self.release_compiler = true;
        }
        let (_, painter) = self.painter.as_mut().expect("painter initialized");
        Ok(painter)
    }

    pub(crate) fn painter_format(&self) -> Option<wgpu::TextureFormat> {
        self.painter.as_ref().map(|(format, _)| *format)
    }

    pub(crate) fn encode_frame(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        text_view: Option<&wgpu::TextureView>,
        viewport: (u32, u32),
        render_list: &RenderList,
    ) {
        let Some((_, painter)) = &mut self.painter else {
            return;
        };
        let result = if let Some(text_view) = text_view {
            painter.encode_targets(
                &self.device,
                &self.queue,
                encoder,
                view,
                text_view,
                viewport,
                render_list,
            )
        } else {
            painter.encode(
                &self.device,
                &self.queue,
                encoder,
                view,
                viewport,
                render_list,
            )
        };
        if let Err(error) = result {
            eprintln!("knave-shell: renderer failed to prepare frame: {error}");
        }
        // Text pipelines can be created lazily while the first frame is encoded.
        if std::mem::take(&mut self.release_compiler) {
            release_shader_compiler(&self.device);
        }
    }

    pub(crate) fn poll_cleanup(&self) {
        let _ = self.device.poll(wgpu::PollType::Poll);
    }
}

fn create_wgpu_surface(
    instance: &wgpu::Instance,
    connection: &Connection,
    wl_surface: &WlSurface,
) -> Result<wgpu::Surface<'static>, WaylandError> {
    let raw_display_handle = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(connection.backend().display_ptr().cast())
            .expect("Wayland connection returned a null display pointer"),
    ));
    let raw_window_handle = RawWindowHandle::Wayland(WaylandWindowHandle::new(
        NonNull::new(wl_surface.id().as_ptr().cast())
            .expect("Wayland surface returned a null object pointer"),
    ));
    // SAFETY: `wl_display` belongs to `connection` (cloned into `GpuContext` /
    // `Runtime`) and `wl_surface` outlives the returned `wgpu::Surface`.
    unsafe {
        instance
            .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(raw_display_handle),
                raw_window_handle,
            })
            .map_err(|error| WaylandError::Connect(error.to_string()))
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn wayland_egl_first() -> bool {
    wayland_egl_first_with(
        wgpu::Instance::enabled_backend_features().contains(wgpu::Backends::GL),
        |name| std::env::var_os(name).is_some(),
    )
}

pub(crate) fn wayland_egl_first_with(gl_enabled: bool, has_env: impl Fn(&str) -> bool) -> bool {
    gl_enabled && OVERRIDE_ENV_VARS.iter().all(|name| !has_env(name))
}

#[cfg(test)]
mod tests {
    use super::wayland_egl_first_with;

    #[test]
    fn wayland_egl_first_enabled_without_overrides() {
        assert!(wayland_egl_first_with(true, |_| false));
    }

    #[test]
    fn wayland_egl_first_disabled_when_gl_missing() {
        assert!(!wayland_egl_first_with(false, |_| false));
    }

    #[test]
    fn wayland_egl_first_respects_backend_and_gpu_overrides() {
        for var in [
            "WGPU_BACKEND",
            "WGPU_ADAPTER_NAME",
            "WGPU_POWER_PREF",
            "DRI_PRIME",
            "__NV_PRIME_RENDER_OFFLOAD",
            "VK_ICD_FILENAMES",
            "MESA_VK_DEVICE_SELECT",
        ] {
            assert!(
                !wayland_egl_first_with(true, |candidate| candidate == var),
                "expected {var} override to disable automatic EGL-first path"
            );
        }
    }
}
