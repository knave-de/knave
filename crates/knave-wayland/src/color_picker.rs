//! Pure `wl_shm` fullscreen color picker overlay with crosshair and loupe.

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
    reexports::{calloop::EventLoop, calloop_wayland_source::WaylandSource},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{BTN_LEFT, BTN_RIGHT, PointerEvent, PointerEventKind, PointerHandler},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
    shm::{Shm, ShmHandler},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::registry_queue_init,
    protocol::{
        wl_buffer, wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::wp::{
    fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1},
    viewporter::client::{wp_viewport, wp_viewporter},
};

use super::{WaylandError, fractional_scale_from_protocol, scaled_buffer_dimension};

const SHM_NAME: &CStr = c"knave-color-picker";
const LOUPE_GRID: i32 = 11; // odd so there is a single center pixel
const LOUPE_HALF: i32 = LOUPE_GRID / 2;
const LOUPE_CELL: i32 = 12;
const LOUPE_MAP_PX: i32 = LOUPE_GRID * LOUPE_CELL; // 132
const LOUPE_PAD: i32 = 8;
const LOUPE_FOOTER_H: i32 = 40;
const LOUPE_W: i32 = LOUPE_MAP_PX + LOUPE_PAD * 2; // 148
const LOUPE_H: i32 = LOUPE_MAP_PX + LOUPE_PAD * 2 + LOUPE_FOOTER_H; // 188
const LOUPE_OFFSET: i32 = 28;

/// Frozen screen image sampled and rendered by the color picker overlay.
pub struct ColorPickerFrame {
    /// Tightly packed RGBA8 pixels (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl ColorPickerFrame {
    /// Return the `[r, g, b]` pixel at clamped coordinates `(x, y)`.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 3] {
        if self.width == 0 || self.height == 0 {
            return [0, 0, 0];
        }
        let cx = x.min(self.width - 1) as usize;
        let cy = y.min(self.height - 1) as usize;
        let offset = (cy * self.width as usize + cx) * 4;
        if offset + 2 < self.rgba.len() {
            [
                self.rgba[offset],
                self.rgba[offset + 1],
                self.rgba[offset + 2],
            ]
        } else {
            [0, 0, 0]
        }
    }
}

/// Runs the fullscreen crosshair/loupe overlay and returns the selected RGB color,
/// or `None` if the user cancelled.
pub fn run(frame: ColorPickerFrame) -> Result<Option<[u8; 3]>, WaylandError> {
    if frame.width == 0 || frame.height == 0 {
        return Err(WaylandError::InvalidOptions("empty color picker frame"));
    }
    let expected = (frame.width as usize)
        .checked_mul(frame.height as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or(WaylandError::InvalidOptions("color picker frame overflow"))?;
    if frame.rgba.len() < expected {
        return Err(WaylandError::InvalidOptions("truncated color picker frame"));
    }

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
    let seat_state = SeatState::new(&globals, &queue_handle);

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
        Layer::Overlay,
        Some("knave-color-picker"),
        None,
    );
    layer.set_anchor(Anchor::TOP | Anchor::RIGHT | Anchor::BOTTOM | Anchor::LEFT);
    layer.set_exclusive_zone(-1);
    layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    layer.set_size(0, 0);
    if fractional_scale.is_some() && viewport.is_some() {
        layer.wl_surface().set_buffer_scale(1);
    }
    layer.commit();

    let mut event_loop: EventLoop<PickerRuntime> =
        EventLoop::try_new().map_err(|error| WaylandError::Dispatch(error.to_string()))?;
    WaylandSource::new(connection, event_queue)
        .insert(event_loop.handle())
        .map_err(|error| WaylandError::Dispatch(error.to_string()))?;

    let initial_px = frame.width / 2;
    let initial_py = frame.height / 2;

    let mut runtime = PickerRuntime {
        registry_state: RegistryState::new(&globals),
        output_state,
        seat_state,
        shm,
        layer,
        fractional_scale,
        viewport,
        pointer: None,
        keyboard: None,
        shift_held: false,
        frame,
        cursor_px: initial_px,
        cursor_py: initial_py,
        width: 0,
        height: 0,
        preferred_scale: 1.0,
        configured: false,
        dirty: true,
        frame_pending: false,
        exit: false,
        result: None,
        pool: None,
        buffers: Vec::new(),
    };

    while !runtime.exit {
        event_loop
            .dispatch(None, &mut runtime)
            .map_err(|error| WaylandError::Dispatch(error.to_string()))?;
    }

    Ok(runtime.result)
}

struct ShmPool {
    _file: std::fs::File,
    pool: wl_shm_pool::WlShmPool,
    mapping: NonNull<u8>,
    size: usize,
}

impl ShmPool {
    fn new(shm: &wl_shm::WlShm, size: usize, qh: &QueueHandle<PickerRuntime>) -> io::Result<Self> {
        let fd = memfd_create(SHM_NAME, MemfdFlags::CLOEXEC).map_err(io::Error::from)?;
        ftruncate(&fd, size as u64).map_err(io::Error::from)?;
        let file = std::fs::File::from(fd);
        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let mapping = NonNull::new(mapped.cast::<u8>())
            .ok_or_else(|| io::Error::other("mmap returned null"))?;
        let pool = shm.create_pool(file.as_fd(), size as i32, qh, ());
        Ok(Self {
            _file: file,
            pool,
            mapping,
            size,
        })
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: `mapping` is a valid `MAP_SHARED` allocation of `self.size` bytes
        // owned exclusively by this struct for its lifetime.
        unsafe { std::slice::from_raw_parts_mut(self.mapping.as_ptr(), self.size) }
    }
}

impl Drop for ShmPool {
    fn drop(&mut self) {
        self.pool.destroy();
        // SAFETY: `mapping` was returned by `mmap` with length `self.size`.
        unsafe {
            let _ = libc::munmap(self.mapping.as_ptr().cast(), self.size);
        }
    }
}

struct PickerRuntime {
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    layer: LayerSurface,
    fractional_scale: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    viewport: Option<wp_viewport::WpViewport>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    shift_held: bool,
    frame: ColorPickerFrame,
    cursor_px: u32,
    cursor_py: u32,
    width: u32,
    height: u32,
    preferred_scale: f64,
    configured: bool,
    dirty: bool,
    frame_pending: bool,
    exit: bool,
    result: Option<[u8; 3]>,
    pool: Option<ShmPool>,
    buffers: Vec<wl_buffer::WlBuffer>,
}

impl PickerRuntime {
    fn set_viewport_destination(&self) {
        if let (Some(viewport), Some(_)) = (self.viewport.as_ref(), self.fractional_scale.as_ref())
            && self.width > 0
            && self.height > 0
        {
            viewport.set_destination(self.width as i32, self.height as i32);
        }
    }

    fn buffer_dimensions(&self) -> (u32, u32) {
        if self.fractional_scale.is_some() && self.viewport.is_some() {
            (
                scaled_buffer_dimension(self.width, self.preferred_scale),
                scaled_buffer_dimension(self.height, self.preferred_scale),
            )
        } else {
            (self.width, self.height)
        }
    }

    fn request_draw(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured || self.frame_pending || self.exit {
            return;
        }
        self.draw(qh);
    }

    fn draw(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured || !self.dirty || self.exit {
            return;
        }
        let (buf_w, buf_h) = self.buffer_dimensions();
        if buf_w == 0 || buf_h == 0 {
            return;
        }
        let stride = match buf_w.checked_mul(4) {
            Some(s) => s,
            None => return,
        };
        let byte_len = match (stride as usize).checked_mul(buf_h as usize) {
            Some(len) => len,
            None => return,
        };

        let needs_pool = self.pool.as_ref().is_none_or(|p| p.size < byte_len);
        if needs_pool {
            self.pool = None;
            if let Ok(pool) = ShmPool::new(self.shm.wl_shm(), byte_len, qh) {
                self.pool = Some(pool);
            } else {
                self.exit = true;
                return;
            }
        }

        let Some(pool) = self.pool.as_mut() else {
            return;
        };
        let pixels = &mut pool.bytes_mut()[..byte_len];
        render_overlay(
            &self.frame,
            self.cursor_px,
            self.cursor_py,
            buf_w,
            buf_h,
            pixels,
        );

        let buffer = pool.pool.create_buffer(
            0,
            buf_w as i32,
            buf_h as i32,
            stride as i32,
            wl_shm::Format::Xrgb8888,
            qh,
            (),
        );
        self.buffers.push(buffer.clone());
        let wl_surface = self.layer.wl_surface();
        wl_surface.attach(Some(&buffer), 0, 0);
        wl_surface.damage_buffer(0, 0, buf_w as i32, buf_h as i32);
        wl_surface.frame(qh, FrameCallbackData(wl_surface.clone()));
        wl_surface.commit();
        self.dirty = false;
        self.frame_pending = true;
    }

    fn update_cursor_logical(&mut self, x: f64, y: f64, qh: &QueueHandle<Self>) {
        if self.width == 0 || self.height == 0 {
            return;
        }
        let px = ((x / f64::from(self.width)) * f64::from(self.frame.width))
            .clamp(0.0, f64::from(self.frame.width.saturating_sub(1))) as u32;
        let py = ((y / f64::from(self.height)) * f64::from(self.frame.height))
            .clamp(0.0, f64::from(self.frame.height.saturating_sub(1))) as u32;
        if px != self.cursor_px || py != self.cursor_py {
            self.cursor_px = px;
            self.cursor_py = py;
            self.dirty = true;
            self.request_draw(qh);
        }
    }

    fn nudge_cursor(&mut self, dx: i32, dy: i32, qh: &QueueHandle<Self>) {
        let max_x = self.frame.width.saturating_sub(1) as i32;
        let max_y = self.frame.height.saturating_sub(1) as i32;
        let px = (self.cursor_px as i32 + dx).clamp(0, max_x) as u32;
        let py = (self.cursor_py as i32 + dy).clamp(0, max_y) as u32;
        if px != self.cursor_px || py != self.cursor_py {
            self.cursor_px = px;
            self.cursor_py = py;
            self.dirty = true;
            self.request_draw(qh);
        }
    }

    fn confirm(&mut self) {
        self.result = Some(self.frame.pixel(self.cursor_px, self.cursor_py));
        self.exit = true;
    }

    fn cancel(&mut self) {
        self.result = None;
        self.exit = true;
    }
}

/// Renders the frozen frame, crosshair, and magnified color loupe into little-endian `Xrgb8888`.
pub fn render_overlay(
    frame: &ColorPickerFrame,
    cursor_px: u32,
    cursor_py: u32,
    buf_w: u32,
    buf_h: u32,
    out: &mut [u8],
) {
    let w = buf_w as usize;
    let h = buf_h as usize;

    // 1. Copy captured frame to buffer (fast path when sizes match).
    if frame.width == buf_w && frame.height == buf_h {
        for i in 0..(w * h) {
            let src = i * 4;
            let dst = i * 4;
            out[dst] = frame.rgba[src + 2]; // B
            out[dst + 1] = frame.rgba[src + 1]; // G
            out[dst + 2] = frame.rgba[src]; // R
            out[dst + 3] = 0xFF;
        }
    } else {
        for y in 0..h {
            let sy = (y as u64 * u64::from(frame.height) / buf_h as u64) as u32;
            for x in 0..w {
                let sx = (x as u64 * u64::from(frame.width) / buf_w as u64) as u32;
                let [r, g, b] = frame.pixel(sx, sy);
                let dst = (y * w + x) * 4;
                out[dst] = b;
                out[dst + 1] = g;
                out[dst + 2] = r;
                out[dst + 3] = 0xFF;
            }
        }
    }

    let cx = ((u64::from(cursor_px) * buf_w as u64) / u64::from(frame.width.max(1))) as i32;
    let cy = ((u64::from(cursor_py) * buf_h as u64) / u64::from(frame.height.max(1))) as i32;

    // 2. Draw crisp high-contrast crosshair leaving a small gap around the sampled pixel.
    let bw = buf_w as i32;
    let bh = buf_h as i32;
    let arm = 18;
    let gap = 4;
    for d in gap..=arm {
        for (px, py) in [(cx - d, cy), (cx + d, cy), (cx, cy - d), (cx, cy + d)] {
            // 1px dark outline behind the inner white stroke for contrast on any color
            for ox in -1..=1 {
                for oy in -1..=1 {
                    if ox == 0 && oy == 0 {
                        continue;
                    }
                    put_px(out, bw, bh, px + ox, py + oy, [0, 0, 0]);
                }
            }
        }
    }
    for d in gap..=arm {
        for (px, py) in [(cx - d, cy), (cx + d, cy), (cx, cy - d), (cx, cy + d)] {
            put_px(out, bw, bh, px, py, [255, 255, 255]);
        }
    }

    // 3. Position loupe card near cursor, flipping when close to an edge.
    let margin = 12;
    let lx = if cx + LOUPE_OFFSET + LOUPE_W + margin <= bw {
        cx + LOUPE_OFFSET
    } else {
        (cx - LOUPE_OFFSET - LOUPE_W).max(margin)
    };
    let ly = if cy + LOUPE_OFFSET + LOUPE_H + margin <= bh {
        cy + LOUPE_OFFSET
    } else {
        (cy - LOUPE_OFFSET - LOUPE_H).max(margin)
    };

    // Card background & outer border.
    fill_rect(
        out,
        bw,
        bh,
        Rect {
            x: lx - 1,
            y: ly - 1,
            w: LOUPE_W + 2,
            h: LOUPE_H + 2,
        },
        [10, 12, 16],
    );
    fill_rect(
        out,
        bw,
        bh,
        Rect {
            x: lx,
            y: ly,
            w: LOUPE_W,
            h: LOUPE_H,
        },
        [24, 27, 34],
    );
    stroke_rect(
        out,
        bw,
        bh,
        Rect {
            x: lx,
            y: ly,
            w: LOUPE_W,
            h: LOUPE_H,
        },
        [78, 86, 102],
    );

    // Magnified pixel grid.
    let gx0 = lx + LOUPE_PAD;
    let gy0 = ly + LOUPE_PAD;
    for gy in 0..LOUPE_GRID {
        for gx in 0..LOUPE_GRID {
            let sx = (cursor_px as i32 + gx - LOUPE_HALF)
                .clamp(0, frame.width.saturating_sub(1) as i32) as u32;
            let sy = (cursor_py as i32 + gy - LOUPE_HALF)
                .clamp(0, frame.height.saturating_sub(1) as i32) as u32;
            let rgb = frame.pixel(sx, sy);
            let rx = gx0 + gx * LOUPE_CELL;
            let ry = gy0 + gy * LOUPE_CELL;
            fill_rect(
                out,
                bw,
                bh,
                Rect {
                    x: rx,
                    y: ry,
                    w: LOUPE_CELL,
                    h: LOUPE_CELL,
                },
                rgb,
            );
            // Subtle pixel separator on top/left edges.
            for k in 0..LOUPE_CELL {
                blend_px(out, bw, bh, rx + k, ry, [0, 0, 0], 45);
                blend_px(out, bw, bh, rx, ry + k, [0, 0, 0], 45);
            }
        }
    }
    stroke_rect(
        out,
        bw,
        bh,
        Rect {
            x: gx0 - 1,
            y: gy0 - 1,
            w: LOUPE_MAP_PX + 2,
            h: LOUPE_MAP_PX + 2,
        },
        [60, 66, 80],
    );

    // Center target pixel highlight (contrasting double box).
    let tx = gx0 + LOUPE_HALF * LOUPE_CELL;
    let ty = gy0 + LOUPE_HALF * LOUPE_CELL;
    stroke_rect(
        out,
        bw,
        bh,
        Rect {
            x: tx - 1,
            y: ty - 1,
            w: LOUPE_CELL + 2,
            h: LOUPE_CELL + 2,
        },
        [0, 0, 0],
    );
    stroke_rect(
        out,
        bw,
        bh,
        Rect {
            x: tx,
            y: ty,
            w: LOUPE_CELL,
            h: LOUPE_CELL,
        },
        [255, 255, 255],
    );

    // Footer readout: swatch + #RRGGBB + R,G,B.
    let picked = frame.pixel(cursor_px, cursor_py);
    let fy = gy0 + LOUPE_MAP_PX + LOUPE_PAD;
    let swatch_size = 24;
    let swatch_x = gx0;
    let swatch_y = fy + (LOUPE_FOOTER_H - LOUPE_PAD - swatch_size) / 2;
    fill_rect(
        out,
        bw,
        bh,
        Rect {
            x: swatch_x,
            y: swatch_y,
            w: swatch_size,
            h: swatch_size,
        },
        picked,
    );
    stroke_rect(
        out,
        bw,
        bh,
        Rect {
            x: swatch_x,
            y: swatch_y,
            w: swatch_size,
            h: swatch_size,
        },
        [220, 224, 232],
    );

    let hex = format!("#{:02X}{:02X}{:02X}", picked[0], picked[1], picked[2]);
    let rgb_text = format!("{},{},{}", picked[0], picked[1], picked[2]);
    let text_x = swatch_x + swatch_size + 10;
    draw_text(out, bw, bh, text_x, swatch_y + 2, &hex, [242, 245, 250]);
    draw_text(
        out,
        bw,
        bh,
        text_x,
        swatch_y + 14,
        &rgb_text,
        [175, 184, 200],
    );
}

fn put_px(buf: &mut [u8], w: i32, h: i32, x: i32, y: i32, rgb: [u8; 3]) {
    if x < 0 || y < 0 || x >= w || y >= h {
        return;
    }
    let idx = (y as usize * w as usize + x as usize) * 4;
    buf[idx] = rgb[2];
    buf[idx + 1] = rgb[1];
    buf[idx + 2] = rgb[0];
    buf[idx + 3] = 0xFF;
}

fn blend_px(buf: &mut [u8], w: i32, h: i32, x: i32, y: i32, rgb: [u8; 3], alpha: u8) {
    if x < 0 || y < 0 || x >= w || y >= h {
        return;
    }
    let idx = (y as usize * w as usize + x as usize) * 4;
    let a = u16::from(alpha);
    let inv = 255 - a;
    buf[idx] = ((u16::from(buf[idx]) * inv + u16::from(rgb[2]) * a) / 255) as u8;
    buf[idx + 1] = ((u16::from(buf[idx + 1]) * inv + u16::from(rgb[1]) * a) / 255) as u8;
    buf[idx + 2] = ((u16::from(buf[idx + 2]) * inv + u16::from(rgb[0]) * a) / 255) as u8;
    buf[idx + 3] = 0xFF;
}

#[derive(Clone, Copy)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

fn fill_rect(buf: &mut [u8], w: i32, h: i32, rect: Rect, rgb: [u8; 3]) {
    for py in rect.y.max(0)..(rect.y + rect.h).min(h) {
        for px in rect.x.max(0)..(rect.x + rect.w).min(w) {
            put_px(buf, w, h, px, py, rgb);
        }
    }
}

fn stroke_rect(buf: &mut [u8], w: i32, h: i32, rect: Rect, rgb: [u8; 3]) {
    for px in rect.x..(rect.x + rect.w) {
        put_px(buf, w, h, px, rect.y, rgb);
        put_px(buf, w, h, px, rect.y + rect.h - 1, rgb);
    }
    for py in rect.y..(rect.y + rect.h) {
        put_px(buf, w, h, rect.x, py, rgb);
        put_px(buf, w, h, rect.x + rect.w - 1, py, rgb);
    }
}

fn draw_text(buf: &mut [u8], w: i32, h: i32, x: i32, y: i32, text: &str, rgb: [u8; 3]) {
    let mut cx = x;
    for ch in text.chars() {
        let rows = glyph_5x7(ch);
        for (ry, row) in rows.iter().enumerate() {
            for rx in 0..5 {
                if (row >> (4 - rx)) & 1 == 1 {
                    put_px(buf, w, h, cx + rx, y + ry as i32, rgb);
                }
            }
        }
        cx += 6;
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
        ],
        '3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b01110, 0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        'A' | 'a' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'B' | 'b' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
        'C' | 'c' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        'D' | 'd' => [
            0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100,
        ],
        'E' | 'e' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'F' | 'f' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        '#' => [
            0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010,
        ],
        ',' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b00100, 0b01000,
        ],
        _ => [0; 7],
    }
}

impl CompositorHandler for PickerRuntime {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_factor: i32,
    ) {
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

impl OutputHandler for PickerRuntime {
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

impl LayerShellHandler for PickerRuntime {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _layer: &LayerSurface) {
        self.cancel();
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        _layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        let next_w =
            NonZeroU32::new(configure.new_size.0).map_or(self.frame.width, NonZeroU32::get);
        let next_h =
            NonZeroU32::new(configure.new_size.1).map_or(self.frame.height, NonZeroU32::get);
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

impl SeatHandler for PickerRuntime {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
    }

    fn remove_capability(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer
            && let Some(pointer) = self.pointer.take()
        {
            pointer.release();
        }
        if capability == Capability::Keyboard
            && let Some(keyboard) = self.keyboard.take()
        {
            keyboard.release();
        }
    }

    fn remove_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {
    }
}

impl PointerHandler for PickerRuntime {
    fn pointer_frame(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            if &event.surface != self.layer.wl_surface() {
                continue;
            }
            match event.kind {
                PointerEventKind::Enter { serial } => {
                    // Hide default arrow cursor so only our pixel-exact crosshair shows.
                    pointer.set_cursor(serial, None, 0, 0);
                    self.update_cursor_logical(event.position.0, event.position.1, qh);
                }
                PointerEventKind::Motion { .. } => {
                    self.update_cursor_logical(event.position.0, event.position.1, qh);
                }
                PointerEventKind::Press { button, .. } => {
                    self.update_cursor_logical(event.position.0, event.position.1, qh);
                    if button == BTN_LEFT {
                        self.confirm();
                    } else if button == BTN_RIGHT {
                        self.cancel();
                    }
                }
                _ => {}
            }
        }
    }
}

impl KeyboardHandler for PickerRuntime {
    fn enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _surface: &wl_surface::WlSurface,
        _serial: u32,
        _raw: &[u32],
        _keysyms: &[Keysym],
    ) {
    }

    fn leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _surface: &wl_surface::WlSurface,
        _serial: u32,
    ) {
    }

    fn press_key(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        let step = if self.shift_held { 10 } else { 1 };
        match event.keysym {
            Keysym::Escape => self.cancel(),
            Keysym::Return | Keysym::KP_Enter | Keysym::space => self.confirm(),
            Keysym::Left => self.nudge_cursor(-step, 0, qh),
            Keysym::Right => self.nudge_cursor(step, 0, qh),
            Keysym::Up => self.nudge_cursor(0, -step, qh),
            Keysym::Down => self.nudge_cursor(0, step, qh),
            _ => {}
        }
    }

    fn repeat_key(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        let step = if self.shift_held { 10 } else { 1 };
        match event.keysym {
            Keysym::Left => self.nudge_cursor(-step, 0, qh),
            Keysym::Right => self.nudge_cursor(step, 0, qh),
            Keysym::Up => self.nudge_cursor(0, -step, qh),
            Keysym::Down => self.nudge_cursor(0, step, qh),
            _ => {}
        }
    }

    fn release_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        _event: KeyEvent,
    ) {
    }

    fn update_modifiers(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        modifiers: Modifiers,
        _raw_modifiers: RawModifiers,
        _layout: u32,
    ) {
        self.shift_held = modifiers.shift;
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for PickerRuntime {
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

impl Dispatch<wl_buffer::WlBuffer, ()> for PickerRuntime {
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

delegate_noop!(PickerRuntime: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
delegate_noop!(PickerRuntime: ignore wp_viewporter::WpViewporter);
delegate_noop!(PickerRuntime: ignore wp_viewport::WpViewport);
delegate_noop!(PickerRuntime: ignore wl_shm_pool::WlShmPool);

delegate_registry!(PickerRuntime);

impl ProvidesRegistryState for PickerRuntime {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState, SeatState];
}

smithay_client_toolkit::delegate_dispatch2!(PickerRuntime);

impl ShmHandler for PickerRuntime {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_overlay_draws_loupe_and_samples_exact_pixel() {
        let width = 320u32;
        let height = 240u32;
        let mut rgba = vec![0u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let idx = ((y * width + x) * 4) as usize;
                rgba[idx] = (x % 256) as u8;
                rgba[idx + 1] = (y % 256) as u8;
                rgba[idx + 2] = 0x42;
                rgba[idx + 3] = 0xFF;
            }
        }
        let frame = ColorPickerFrame {
            rgba,
            width,
            height,
        };
        assert_eq!(frame.pixel(100, 120), [100, 120, 0x42]);
        let mut out = vec![0u8; (width * height * 4) as usize];
        render_overlay(&frame, 100, 120, width, height, &mut out);
        // Sampled center pixel at (100, 120) must remain untouched inside the crosshair gap.
        let center_idx = ((120 * width + 100) * 4) as usize;
        assert_eq!(out[center_idx..center_idx + 3], [0x42, 120, 100]);
    }
}
