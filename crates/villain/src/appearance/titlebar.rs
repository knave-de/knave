//! Small software raster adapter for compositor titlebars. No WGPU renderer is used.
use crate::appearance::palette::DecorationPalette;
use cosmic_text::{Attrs, Buffer, Color as TextColor, FontSystem, Metrics, Shaping, SwashCache};
use smithay::{
    backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer},
    desktop::Window,
    utils::{Physical, Size, Transform},
};
use std::collections::VecDeque;
use std::time::Instant;

const SLOW_TITLEBAR_RASTER_US: u128 = 1_000;

#[cfg(test)]
fn bgra(rgba: [u8; 4]) -> [u8; 4] {
    [rgba[2], rgba[1], rgba[0], rgba[3]]
}

fn close_glyph_color(palette: DecorationPalette, hovered: Option<u8>) -> [u8; 4] {
    if hovered == Some(0) {
        palette.close_foreground
    } else {
        palette.foreground
    }
}

fn blend_pixel(pixel: &mut [u8], color: [u8; 4]) {
    let alpha = u32::from(color[3]);
    for (channel, value) in [(2, color[0]), (1, color[1]), (0, color[2])] {
        pixel[channel] =
            ((u32::from(value) * alpha + u32::from(pixel[channel]) * (255 - alpha)) / 255) as u8;
    }
    pixel[3] = (alpha + u32::from(pixel[3]) * (255 - alpha) / 255) as u8;
}

/// Physical raster target; `scale` maps the logical titlebar layout onto it.
#[derive(Clone, Copy)]
struct Raster {
    width: i32,
    height: i32,
    scale: f32,
}

impl Raster {
    fn px(self, logical: f32) -> i32 {
        (logical * self.scale).round() as i32
    }
}

fn stroke_segment(pixels: &mut [u8], raster: Raster, color: [u8; 4], a: (f32, f32), b: (f32, f32)) {
    // Four subpixel samples keep the small titlebar glyphs crisp without a
    // texture dependency or changing the titlebar's memory-buffer format.
    const SAMPLES: [(f32, f32); 4] = [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)];
    let Raster { width, height, .. } = raster;
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let radius = 0.8f32 * raster.scale;
    let min_x = (a.0.min(b.0) - radius - 1.0).floor().max(0.0) as i32;
    let max_x = (a.0.max(b.0) + radius + 1.0).ceil().min(width as f32) as i32;
    let min_y = (a.1.min(b.1) - radius - 1.0).floor().max(0.0) as i32;
    let max_y = (a.1.max(b.1) + radius + 1.0).ceil().min(height as f32) as i32;
    for y in min_y..max_y {
        for x in min_x..max_x {
            let covered = SAMPLES
                .iter()
                .filter(|&&(sx, sy)| {
                    let px = x as f32 + sx;
                    let py = y as f32 + sy;
                    let t = if len2 == 0.0 {
                        0.0
                    } else {
                        (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0.0, 1.0)
                    };
                    let (qx, qy) = (a.0 + t * dx, a.1 + t * dy);
                    (px - qx).powi(2) + (py - qy).powi(2) <= radius * radius
                })
                .count() as u32;
            if covered == 0 {
                continue;
            }
            let i = (y as usize * width as usize + x as usize) * 4;
            let alpha = covered * u32::from(color[3]) / 4;
            for (channel, value) in [(2, color[0]), (1, color[1]), (0, color[2])] {
                pixels[i + channel] = ((u32::from(value) * alpha
                    + u32::from(pixels[i + channel]) * (255 - alpha))
                    / 255) as u8;
            }
            pixels[i + 3] = (alpha + u32::from(pixels[i + 3]) * (255 - alpha) / 255) as u8;
        }
    }
}

fn stroke_path(
    pixels: &mut [u8],
    raster: Raster,
    color: [u8; 4],
    origin: (f32, f32),
    points: &[(f32, f32)],
) {
    let unit = 0.55 * raster.scale;
    for pair in points.windows(2) {
        let map = |(x, y): (f32, f32)| (origin.0 + x * unit, origin.1 + y * unit);
        stroke_segment(pixels, raster, color, map(pair[0]), map(pair[1]));
    }
}

fn control_origin(raster: Raster, index: i32) -> (f32, f32) {
    // Slots are anchored to the physical right edge so they stay flush with it.
    let slot_left = raster.width as f32 - (24 + index * 24) as f32 * raster.scale;
    // The paths use a 24-unit viewBox but scale to 13.2px. Center that
    // smaller glyph inside the 24px hit and hover slot.
    (
        slot_left + (24.0 - 24.0 * 0.55) / 2.0 * raster.scale,
        10.4 * raster.scale,
    )
}

fn paint_hover(pixels: &mut [u8], raster: Raster, index: u8, color: [u8; 4]) {
    let Raster { width, height, .. } = raster;
    let right = width - raster.px(f32::from(index) * 24.0);
    let left = right - raster.px(23.0);
    for y in raster.px(5.0).max(0)..raster.px(29.0).min(height) {
        for x in left.max(0)..right.min(width) {
            let i = (y as usize * width as usize + x as usize) * 4;
            blend_pixel(&mut pixels[i..i + 4], color);
        }
    }
}

struct Entry {
    window_id: knave_desktop_api::WindowId,
    title: String,
    size: Size<i32, Physical>,
    scale_bits: u64,
    focused: bool,
    hovered: Option<u8>,
    maximized: bool,
    buffer: MemoryRenderBuffer,
}
#[derive(Clone, Copy)]
pub(super) struct TitlebarState {
    pub(super) focused: bool,
    pub(super) palette: DecorationPalette,
    pub(super) hovered: Option<u8>,
    pub(super) maximized: bool,
}
pub(super) struct Titlebars {
    fonts: FontSystem,
    glyphs: SwashCache,
    entries: VecDeque<Entry>,
    palette: DecorationPalette,
}
impl Default for Titlebars {
    fn default() -> Self {
        let profile_font_init = tracing::enabled!(target: "villain::perf", tracing::Level::DEBUG);
        let font_init_started = profile_font_init.then(Instant::now);
        let fonts = FontSystem::new();
        if let Some(started) = font_init_started {
            let elapsed_us = started.elapsed().as_micros();
            tracing::debug!(
                target: "villain::perf",
                event = "titlebar_font_system_initialized",
                elapsed_us,
                slow = elapsed_us >= SLOW_TITLEBAR_RASTER_US,
                "titlebar font system initialized"
            );
        }
        Self {
            fonts,
            glyphs: SwashCache::new(),
            entries: VecDeque::new(),
            palette: DecorationPalette::default(),
        }
    }
}
impl Titlebars {
    pub(super) fn buffer(
        &mut self,
        window_id: knave_desktop_api::WindowId,
        window: &Window,
        size: Size<i32, Physical>,
        scale: f64,
        state: TitlebarState,
    ) -> Option<(&MemoryRenderBuffer, Size<i32, Physical>)> {
        if self.palette != state.palette {
            self.entries.clear();
            self.palette = state.palette;
        }
        let size = Size::from((size.w.clamp(1, 8192), size.h.clamp(1, 8192)));
        let title = if let Some(surface) = window.toplevel() {
            smithay::wayland::compositor::with_states(surface.wl_surface(), |states| {
                states
                    .data_map
                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                    .and_then(|data| data.lock().ok().and_then(|a| a.title.clone()))
                    .unwrap_or_default()
            })
        } else {
            window
                .x11_surface()
                .map(smithay::xwayland::X11Surface::title)
                .unwrap_or_default()
        };
        if let Some(index) = self.entries.iter().position(|entry| {
            entry.window_id == window_id
                && entry.title == title
                && entry.size == size
                && entry.scale_bits == scale.to_bits()
                && entry.focused == state.focused
                && entry.hovered == state.hovered
                && entry.maximized == state.maximized
        }) {
            let entry = self.entries.remove(index)?;
            self.entries.push_front(entry);
            return self.entries.front().map(|e| (&e.buffer, e.size));
        }
        // Fractional scales round a moving bar to one of two physical sizes, so
        // keep the latest previous raster too; at most two entries per window.
        let mut kept = false;
        self.entries
            .retain(|entry| entry.window_id != window_id || !std::mem::replace(&mut kept, true));
        let profile_raster = tracing::enabled!(target: "villain::perf", tracing::Level::DEBUG);
        let raster_started = profile_raster.then(Instant::now);
        let raster = Raster {
            width: size.w,
            height: size.h,
            scale: scale as f32,
        };
        let pixels = self.rasterize(&title, raster, state);
        let buffer = MemoryRenderBuffer::from_slice(
            &pixels,
            Fourcc::Argb8888,
            (size.w, size.h),
            1,
            Transform::Normal,
            None,
        );
        self.entries.push_front(Entry {
            window_id,
            title,
            size,
            scale_bits: scale.to_bits(),
            focused: state.focused,
            hovered: state.hovered,
            maximized: state.maximized,
            buffer,
        });
        if let Some(started) = raster_started {
            let raster_us = started.elapsed().as_micros();
            let slow = raster_us >= SLOW_TITLEBAR_RASTER_US;
            tracing::debug!(
                target: "villain::perf",
                event = "titlebar_cache_miss",
                raster_us,
                slow,
                width = size.w,
                height = size.h,
                scale,
                title_chars = self.entries.front().map_or(0, |entry| entry.title.chars().count()),
                focused = state.focused,
                hovered = state.hovered.is_some(),
                maximized = state.maximized,
                "titlebar cache miss rasterized"
            );
        }
        self.entries
            .front()
            .map(|entry| (&entry.buffer, entry.size))
    }

    /// Draws the logical titlebar layout at `raster` resolution so fractional
    /// outputs sample it 1:1 instead of upscaling a logical-size bitmap.
    fn rasterize(&mut self, title: &str, raster: Raster, state: TitlebarState) -> Vec<u8> {
        let Raster { width, height, .. } = raster;
        let mut bg = self.palette.background;
        if !state.focused {
            for value in &mut bg[..3] {
                *value = (*value as f32 * 0.8) as u8;
            }
        }
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        for px in pixels.as_chunks_mut::<4>().0 {
            blend_pixel(px, bg);
        }
        if let Some(index) = state.hovered {
            paint_hover(
                &mut pixels,
                raster,
                index,
                if index == 0 {
                    self.palette.close_hover
                } else {
                    self.palette.hover
                },
            );
        }
        let scale = raster.scale;
        let mut text = Buffer::new(&mut self.fonts, Metrics::new(13.0 * scale, 18.0 * scale));
        text.set_size(
            Some((width as f32 - 106.0 * scale).max(scale)),
            Some(20.0 * scale),
        );
        text.set_text(title, &Attrs::new(), Shaping::Advanced, None);
        let color = TextColor::rgba(
            self.palette.foreground[0],
            self.palette.foreground[1],
            self.palette.foreground[2],
            self.palette.foreground[3],
        );
        let (text_x, text_y, text_right) =
            (raster.px(12.0), raster.px(7.0), width - raster.px(88.0));
        text.draw(&mut self.fonts, &mut self.glyphs, color, |x, y, w, h, c| {
            let [r, g, b, a] = c.as_rgba();
            for yy in y..y + h as i32 {
                for xx in x..x + w as i32 {
                    let (xx, yy) = (xx + text_x, yy + text_y);
                    if xx < 0 || xx >= text_right || !(0..height).contains(&yy) {
                        continue;
                    }
                    let i = (yy as usize * width as usize + xx as usize) * 4;
                    blend_pixel(&mut pixels[i..i + 4], [r, g, b, a]);
                }
            }
        });
        // Hit testing counts slots from the right: close, maximize, minimize. Rendering places their matching glyphs in those slots.
        let glyph = self.palette.foreground;
        let center = |control: crate::appearance::TitlebarControl| {
            control_origin(raster, control.right_slot())
        };
        stroke_path(
            &mut pixels,
            raster,
            glyph,
            center(crate::appearance::TitlebarControl::Minimize),
            &[(5.0, 12.0), (19.0, 12.0)],
        );
        if state.maximized {
            // Restore: two offset windows, with the rear window's top edge visible.
            stroke_path(
                &mut pixels,
                raster,
                glyph,
                center(crate::appearance::TitlebarControl::Maximize),
                &[
                    (8.0, 4.0),
                    (20.0, 4.0),
                    (20.0, 16.0),
                    (8.0, 16.0),
                    (8.0, 4.0),
                ],
            );
            stroke_path(
                &mut pixels,
                raster,
                glyph,
                center(crate::appearance::TitlebarControl::Maximize),
                &[(4.0, 8.0), (4.0, 20.0), (16.0, 20.0), (16.0, 16.0)],
            );
            stroke_path(
                &mut pixels,
                raster,
                glyph,
                center(crate::appearance::TitlebarControl::Maximize),
                &[(4.0, 8.0), (8.0, 8.0)],
            );
        } else {
            stroke_path(
                &mut pixels,
                raster,
                glyph,
                center(crate::appearance::TitlebarControl::Maximize),
                &[
                    (5.0, 5.0),
                    (19.0, 5.0),
                    (19.0, 19.0),
                    (5.0, 19.0),
                    (5.0, 5.0),
                ],
            );
        }
        let close_glyph = close_glyph_color(self.palette, state.hovered);
        stroke_path(
            &mut pixels,
            raster,
            close_glyph,
            center(crate::appearance::TitlebarControl::Close),
            &[(6.0, 6.0), (18.0, 18.0)],
        );
        stroke_path(
            &mut pixels,
            raster,
            close_glyph,
            center(crate::appearance::TitlebarControl::Close),
            &[(6.0, 18.0), (18.0, 6.0)],
        );
        pixels
    }

    pub(super) fn remove_window(&mut self, window_id: knave_desktop_api::WindowId) {
        self.entries.retain(|entry| entry.window_id != window_id);
    }
}

#[cfg(test)]
mod tests {
    fn logical(width: i32) -> super::Raster {
        super::Raster {
            width,
            height: 34,
            scale: 1.0,
        }
    }

    #[test]
    fn rasterized_glyph_is_centered_on_its_hover_background() {
        let width = 800;
        let index = crate::appearance::TitlebarControl::Minimize.right_slot() as u8;
        let mut pixels = vec![0; width as usize * 34 * 4];
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&super::bgra([24, 28, 32, 255]));
        }
        super::paint_hover(&mut pixels, logical(width), index, [70, 77, 85, 255]);
        let hovered_color = super::bgra([70, 77, 85, 255]);
        let hover_center = ((width - i32::from(index) * 24 - 23) as f32
            + (width - i32::from(index) * 24 - 1) as f32)
            / 2.0;

        let (origin, _) = super::control_origin(logical(width), i32::from(index));
        super::stroke_path(
            &mut pixels,
            logical(width),
            [240, 240, 240, 255],
            (origin, 10.4),
            &[(5.0, 12.0), (19.0, 12.0)],
        );

        let mut weighted_x = 0.0;
        let mut weight = 0.0;
        let hover_left = (width - i32::from(index) * 24 - 23).max(0) as usize;
        let hover_right = (width - i32::from(index) * 24).min(width) as usize;
        for y in 5..29 {
            for x in hover_left..hover_right {
                let pixel = &pixels[(y * width as usize + x) * 4..][..4];
                if pixel == hovered_color {
                    continue;
                }
                // Glyph pixels differ from the exact hover fill; measure their
                // raster coverage rather than inferring location from origin.
                let coverage = u32::from(pixel[0].abs_diff(hovered_color[0]))
                    + u32::from(pixel[1].abs_diff(hovered_color[1]))
                    + u32::from(pixel[2].abs_diff(hovered_color[2]));
                if coverage > 0 {
                    weighted_x += (x as f32 + 0.5) * coverage as f32;
                    weight += coverage as f32;
                }
            }
        }
        assert!(
            weight > 0.0,
            "minimize glyph must rasterize over hover fill"
        );
        assert!((weighted_x / weight - hover_center).abs() <= 0.5);

        use crate::appearance::TitlebarControl as Control;
        for (control, distance) in [
            (Control::Close, 12.0),
            (Control::Maximize, 36.0),
            (Control::Minimize, 60.0),
        ] {
            assert_eq!(Control::from_right_distance(distance), Some(control));
        }
        assert_eq!(Control::from_right_distance(24.0), Some(Control::Close));
        assert_eq!(Control::from_right_distance(48.0), Some(Control::Maximize));
        assert_eq!(Control::from_right_distance(72.0), Some(Control::Minimize));
        assert_eq!(Control::from_right_distance(96.0), None);
    }

    #[test]
    fn controls_over_client_content_have_premultiplied_coverage() {
        let mut pixels = vec![0; 96 * 34 * 4];
        super::stroke_path(
            &mut pixels,
            logical(96),
            [240, 240, 240, 255],
            (10.0, 10.0),
            &[(0.0, 0.0), (20.0, 0.0)],
        );
        assert!(pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] > 0));
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[..3].iter().all(|c| *c <= pixel[3]))
        );
        assert_eq!(&pixels[..4], &[0; 4]);
    }

    #[test]
    fn argb8888_memory_bytes_are_bgra() {
        assert_eq!(
            super::bgra([0x12, 0x34, 0x56, 0x78]),
            [0x56, 0x34, 0x12, 0x78]
        );
    }

    #[test]
    fn translucent_close_hover_keeps_on_danger_glyph_visible() {
        let mut pixels = vec![0; 96 * 34 * 4];
        super::paint_hover(&mut pixels, logical(96), 0, [0, 0, 0, 16]);
        let before = pixels.clone();
        super::stroke_path(
            &mut pixels,
            logical(96),
            [255, 255, 255, 255],
            super::control_origin(logical(96), 0),
            &[(6.0, 6.0), (18.0, 18.0)],
        );
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip(before.as_chunks::<4>().0)
                .any(|(glyph, hover)| glyph[3] > hover[3])
        );
        let mut opaque = [255; 4];
        super::blend_pixel(&mut opaque, [0, 0, 0, 16]);
        assert_eq!(opaque, [239, 239, 239, 255]);
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[..3].iter().all(|c| *c <= p[3]))
        );
    }

    #[test]
    fn close_hover_uses_on_danger_foreground() {
        let palette = super::DecorationPalette {
            foreground: [10, 20, 30, 255],
            close_foreground: [255, 255, 255, 255],
            ..super::DecorationPalette::default()
        };
        assert_eq!(
            super::close_glyph_color(palette, Some(0)),
            [255, 255, 255, 255]
        );
        assert_eq!(
            super::close_glyph_color(palette, Some(1)),
            [10, 20, 30, 255]
        );
        assert_eq!(super::close_glyph_color(palette, None), [10, 20, 30, 255]);
    }

    /// Bounding box `(x0, x1, y0, y1)` of pixels in the region that differ from `reference`.
    fn ink_bounds(
        pixels: &[u8],
        width: i32,
        region: (i32, i32, i32, i32),
        reference: &[u8],
    ) -> Option<(i32, i32, i32, i32)> {
        let mut bounds: Option<(i32, i32, i32, i32)> = None;
        for y in region.2..region.3 {
            for x in region.0..region.1 {
                let i = (y * width + x) as usize * 4;
                if &pixels[i..i + 4] != reference {
                    let b = bounds.get_or_insert((x, x, y, y));
                    *b = (b.0.min(x), b.1.max(x), b.2.min(y), b.3.max(y));
                }
            }
        }
        bounds
    }

    #[test]
    fn fractional_scale_rasterizes_logical_layout_at_physical_size() {
        let mut titlebars = super::Titlebars::default();
        let has_fonts = titlebars.fonts.db().faces().next().is_some();
        let state = super::TitlebarState {
            focused: true,
            palette: super::DecorationPalette::default(),
            hovered: Some(crate::appearance::TitlebarControl::Minimize.right_slot() as u8),
            maximized: false,
        };
        let mut measure = |raster: super::Raster| {
            let pixels = titlebars.rasterize("Titlebar Hg", raster, state);
            assert_eq!(
                pixels.len(),
                raster.width as usize * raster.height as usize * 4
            );
            let reference = pixels[..4].to_vec();
            let text = ink_bounds(
                &pixels,
                raster.width,
                (0, raster.width - raster.px(88.0), 0, raster.height),
                &reference,
            );
            // Minimize slot: hover fill spans [right - 23, right) logical units.
            let right = raster.width - raster.px(48.0);
            let (left, top, bottom) = (right - raster.px(23.0), raster.px(5.0), raster.px(29.0));
            let hover = pixels[((top * raster.width + left) * 4) as usize..][..4].to_vec();
            let glyph = ink_bounds(&pixels, raster.width, (left, right, top, bottom), &hover)
                .expect("minimize glyph rasterized");
            let slot_center = (left + right) as f32 / 2.0;
            let glyph_center = (glyph.0 + glyph.1 + 1) as f32 / 2.0;
            assert!(
                (glyph_center - slot_center).abs() <= 1.0,
                "glyph {glyph_center} centered on hover slot {slot_center}"
            );
            (text, glyph)
        };
        let (text_1, glyph_1) = measure(super::Raster {
            width: 200,
            height: 34,
            scale: 1.0,
        });
        // physical_rect of a 200x34 bar at 1.5 is 300x51.
        let (text_15, glyph_15) = measure(super::Raster {
            width: 300,
            height: 51,
            scale: 1.5,
        });
        let span = |b: (i32, i32, i32, i32)| ((b.1 - b.0 + 1) as f32, (b.3 - b.2 + 1) as f32);
        let ((g1w, _), (g15w, _)) = (span(glyph_1), span(glyph_15));
        assert!(
            (g15w - g1w * 1.5).abs() <= 2.0,
            "glyph width {g1w} -> {g15w}"
        );
        if has_fonts {
            // Text is shaped at scaled metrics, not drawn at 13px into a larger buffer.
            let (t1w, t1h) = span(text_1.expect("title ink at scale 1"));
            let (t15w, t15h) = span(text_15.expect("title ink at scale 1.5"));
            assert!(
                (t15h - t1h * 1.5).abs() <= 2.0,
                "text height {t1h} -> {t15h}"
            );
            assert!(
                (t15w - t1w * 1.5).abs() <= 3.0,
                "text width {t1w} -> {t15w}"
            );
        }
    }

    #[test]
    fn bundled_theme_resolves_for_titlebar() {
        let titlebars = super::Titlebars::default();
        assert_ne!(titlebars.palette.background, titlebars.palette.foreground);
    }
}
