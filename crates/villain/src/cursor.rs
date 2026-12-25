//! Shared software cursor policy and rendering for every backend.

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                Kind,
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
            },
            gles::GlesRenderer,
        },
    },
    desktop::utils::send_frames_surface_tree,
    input::pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData},
    output::Output,
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{Buffer, Logical, Physical, Point, Rectangle, Size, Transform},
    wayland::compositor::{SurfaceAttributes, with_states},
};
use std::{collections::HashMap, fs, time::Duration};

smithay::backend::renderer::element::render_elements! {
    pub CursorRenderElement<=GlesRenderer>;
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
    Memory=MemoryRenderBufferRenderElement<GlesRenderer>,
}

struct CursorFrame {
    buffer: MemoryRenderBuffer,
    size: Size<i32, Buffer>,
    hotspot: Point<i32, Buffer>,
    delay: Duration,
}

pub struct CursorState {
    image: CursorImageStatus,
    drag_icon: Option<(WlSurface, Point<i32, smithay::utils::Logical>)>,
    split_override: Option<CursorIcon>,
    interaction_override: Option<CursorIcon>,
    screenshot_override: bool,
    image_since: Duration,
    theme: xcursor::CursorTheme,
    size: u32,
    // Theme frames loaded for `named_size` physical pixels; a scale change
    // drops them so the cache stays bounded by the cursor shape count.
    named_size: u32,
    named: HashMap<CursorIcon, Vec<CursorFrame>>,
    fallback: CursorFrame,
}

impl CursorState {
    pub fn new() -> Self {
        let theme_name = std::env::var("XCURSOR_THEME").unwrap_or_else(|_| "default".into());
        let size = std::env::var("XCURSOR_SIZE")
            .ok()
            .and_then(|value| value.parse().ok())
            .filter(|size| *size > 0)
            .unwrap_or(24);
        Self {
            image: CursorImageStatus::default_named(),
            drag_icon: None,
            split_override: None,
            interaction_override: None,
            screenshot_override: false,
            image_since: Duration::ZERO,
            theme: xcursor::CursorTheme::load(&theme_name),
            size,
            named_size: size,
            named: HashMap::new(),
            fallback: fallback_cursor(),
        }
    }

    pub(crate) fn set_drag_icon(&mut self, surface: Option<WlSurface>) {
        self.drag_icon = surface.map(|surface| (surface, (0, 0).into()));
    }

    pub(crate) fn drag_icon_commit(&mut self, surface: &WlSurface) {
        if let Some((icon, offset)) = &mut self.drag_icon
            && icon == surface
        {
            // wl_surface attach/offset moves the icon relative to its previous origin.
            let delta = with_states(surface, |states| {
                states
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .buffer_delta
                    .take()
            });
            if let Some(delta) = delta {
                *offset += delta;
            }
        }
    }

    pub(crate) fn remove_drag_icon(&mut self, surface: &WlSurface) -> bool {
        if self
            .drag_icon
            .as_ref()
            .is_some_and(|(icon, _)| icon == surface)
        {
            self.drag_icon = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn drag_icon_elements(
        &self,
        renderer: &mut GlesRenderer,
        location: Point<f64, smithay::utils::Logical>,
        output_scale: f64,
    ) -> Vec<CursorRenderElement> {
        let Some((surface, offset)) = &self.drag_icon else {
            return Vec::new();
        };
        if !surface.is_alive() {
            return Vec::new();
        }
        render_elements_from_surface_tree(
            renderer,
            surface,
            (location + offset.to_f64()).to_physical_precise_round(output_scale),
            output_scale,
            1.0,
            Kind::Unspecified,
        )
    }

    pub(crate) fn set_interaction_override(&mut self, icon: Option<CursorIcon>) {
        self.interaction_override = icon;
    }
    pub fn set_split_override(&mut self, icon: Option<CursorIcon>) {
        self.split_override = icon;
    }

    pub fn set_screenshot_override(&mut self, active: bool) {
        self.screenshot_override = active;
    }

    fn effective_image(&self) -> CursorImageStatus {
        if self.screenshot_override {
            CursorImageStatus::Named(CursorIcon::Crosshair)
        } else if let Some(icon) = self.interaction_override {
            CursorImageStatus::Named(icon)
        } else if let Some(icon) = self.split_override {
            CursorImageStatus::Named(icon)
        } else {
            self.image.clone()
        }
    }

    pub fn set_image(&mut self, image: CursorImageStatus, now: Duration) {
        if self.image != image {
            self.image = image;
            self.image_since = now;
        }
    }

    #[cfg(test)]
    pub(crate) fn image(&self) -> &CursorImageStatus {
        &self.image
    }

    pub fn render_elements(
        &mut self,
        renderer: &mut GlesRenderer,
        location: Point<f64, smithay::utils::Logical>,
        now: Duration,
        output_scale: f64,
    ) -> Vec<CursorRenderElement> {
        match self.effective_image() {
            CursorImageStatus::Hidden => Vec::new(),
            CursorImageStatus::Surface(surface) => {
                let hotspot = with_states(&surface, |states| {
                    states
                        .data_map
                        .get::<CursorImageSurfaceData>()
                        .and_then(|attributes| attributes.lock().ok().map(|value| value.hotspot))
                        .unwrap_or_default()
                });
                render_elements_from_surface_tree(
                    renderer,
                    &surface,
                    (location.to_i32_round() - hotspot).to_physical_precise_round(output_scale),
                    output_scale,
                    1.0,
                    Kind::Cursor,
                )
            }
            CursorImageStatus::Named(icon) => {
                let elapsed = now.saturating_sub(self.image_since);
                let physical_size = physical_cursor_size(self.size, output_scale);
                if self.named_size != physical_size {
                    self.named.clear();
                    self.named_size = physical_size;
                }
                if !self.named.contains_key(&icon) {
                    let frames = load_named_cursor(&self.theme, icon, physical_size);
                    self.named.insert(icon, frames);
                }
                let frames = self.named.get(&icon).unwrap();
                let pointer: Point<i32, Physical> =
                    location.to_physical_precise_round(output_scale);
                let (frame, src, size, hotspot) = match frame_at(frames, elapsed) {
                    Some(frame) => {
                        let geometry = named_geometry(frame.size, frame.hotspot, output_scale);
                        (frame, Some(geometry.0), Some(geometry.1), geometry.2)
                    }
                    // The built-in bitmap is drawn at logical size like before.
                    None => (
                        &self.fallback,
                        None,
                        None,
                        Point::<f64, Physical>::from((
                            f64::from(self.fallback.hotspot.x) * output_scale,
                            f64::from(self.fallback.hotspot.y) * output_scale,
                        ))
                        .to_i32_round(),
                    ),
                };
                match MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    (pointer - hotspot).to_f64(),
                    &frame.buffer,
                    None,
                    src,
                    size,
                    Kind::Cursor,
                ) {
                    Ok(element) => vec![element.into()],
                    Err(error) => {
                        tracing::warn!(%error, "could not upload cursor image");
                        Vec::new()
                    }
                }
            }
        }
    }

    pub fn send_frame(&self, output: &Output, now: Duration) {
        if let Some((surface, _)) = &self.drag_icon {
            send_frames_surface_tree(surface, output, now, Some(Duration::ZERO), |_, _| {
                Some(output.clone())
            });
        }
        if let CursorImageStatus::Surface(surface) = &self.image {
            send_frames_surface_tree(surface, output, now, Some(Duration::ZERO), |_, _| {
                Some(output.clone())
            });
        }
    }

    pub fn uses_surface(
        &self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) -> bool {
        matches!(&self.image, CursorImageStatus::Surface(cursor) if cursor == surface)
            || self
                .drag_icon
                .as_ref()
                .is_some_and(|(icon, _)| icon == surface)
    }

    pub fn next_animation_delay(&self, now: Duration) -> Option<Duration> {
        let CursorImageStatus::Named(icon) = self.effective_image() else {
            return None;
        };
        let frames = self.named.get(&icon)?;
        if frames.len() < 2 {
            return None;
        }
        frame_delay_at(frames, now.saturating_sub(self.image_since))
    }
}

/// Theme image size in physical pixels for a logical cursor size.
fn physical_cursor_size(logical_size: u32, output_scale: f64) -> u32 {
    ((f64::from(logical_size) * output_scale).round() as u32).max(1)
}

/// Samples a theme image 1:1 in physical pixels: the full image is the
/// source, the logical size is its pixel size divided by the output scale,
/// and the hotspot (image pixels) is already in physical pixels.
fn named_geometry(
    image: Size<i32, Buffer>,
    hotspot: Point<i32, Buffer>,
    output_scale: f64,
) -> (
    Rectangle<f64, Logical>,
    Size<i32, Logical>,
    Point<i32, Physical>,
) {
    let src = Rectangle::from_size((f64::from(image.w), f64::from(image.h)).into());
    let size = (
        (f64::from(image.w) / output_scale).round() as i32,
        (f64::from(image.h) / output_scale).round() as i32,
    )
        .into();
    (src, size, (hotspot.x, hotspot.y).into())
}

fn load_named_cursor(
    theme: &xcursor::CursorTheme,
    icon: CursorIcon,
    requested_size: u32,
) -> Vec<CursorFrame> {
    let path = std::iter::once(icon.name())
        .chain(icon.alt_names().iter().copied())
        .find_map(|name| theme.load_icon(name));
    let Some(path) = path else {
        tracing::warn!(cursor = %icon, "cursor shape is missing from theme");
        return Vec::new();
    };
    let Some(images) = fs::read(&path)
        .ok()
        .and_then(|contents| xcursor::parser::parse_xcursor(&contents))
    else {
        tracing::warn!(cursor = %icon, path = %path.display(), "could not parse cursor image");
        return Vec::new();
    };
    let Some(best_size) = images
        .iter()
        .map(|image| image.size)
        .min_by_key(|size| size.abs_diff(requested_size))
    else {
        return Vec::new();
    };
    images
        .into_iter()
        .filter(|image| image.size == best_size)
        .map(|image| CursorFrame {
            buffer: MemoryRenderBuffer::from_slice(
                &image.pixels_rgba,
                Fourcc::Abgr8888,
                (image.width as i32, image.height as i32),
                1,
                Transform::Normal,
                None,
            ),
            size: (image.width as i32, image.height as i32).into(),
            hotspot: (image.xhot as i32, image.yhot as i32).into(),
            delay: Duration::from_millis(u64::from(image.delay.max(1))),
        })
        .collect()
}

fn frame_at(frames: &[CursorFrame], elapsed: Duration) -> Option<&CursorFrame> {
    let total: Duration = frames.iter().map(|frame| frame.delay).sum();
    if total.is_zero() {
        return frames.first();
    }
    let mut offset = Duration::from_nanos((elapsed.as_nanos() % total.as_nanos()) as u64);
    frames.iter().find(|frame| {
        if offset < frame.delay {
            true
        } else {
            offset -= frame.delay;
            false
        }
    })
}

fn frame_delay_at(frames: &[CursorFrame], elapsed: Duration) -> Option<Duration> {
    let total: Duration = frames.iter().map(|frame| frame.delay).sum();
    if total.is_zero() {
        return None;
    }
    let mut offset = Duration::from_nanos((elapsed.as_nanos() % total.as_nanos()) as u64);
    for frame in frames {
        if offset < frame.delay {
            return Some(frame.delay - offset);
        }
        offset -= frame.delay;
    }
    None
}

fn fallback_cursor() -> CursorFrame {
    const WIDTH: usize = 16;
    const HEIGHT: usize = 24;
    let mut pixels = vec![0; WIDTH * HEIGHT * 4];
    for y in 0..18 {
        for x in 0..=y / 2 {
            let pixel = (y * WIDTH + x) * 4;
            let border = x == 0 || x == y / 2 || y == 17;
            pixels[pixel..pixel + 4].copy_from_slice(if border {
                &[0, 0, 0, 255]
            } else {
                &[255, 255, 255, 255]
            });
        }
    }
    CursorFrame {
        buffer: MemoryRenderBuffer::from_slice(
            &pixels,
            Fourcc::Argb8888,
            (WIDTH as i32, HEIGHT as i32),
            1,
            Transform::Normal,
            None,
        ),
        size: (WIDTH as i32, HEIGHT as i32).into(),
        hotspot: (0, 0).into(),
        delay: Duration::from_millis(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn animation_selects_frames_by_delay() {
        let frames = [fallback_cursor(), fallback_cursor()];
        assert!(std::ptr::eq(
            frame_at(&frames, Duration::ZERO).unwrap(),
            &frames[0]
        ));
        assert!(std::ptr::eq(
            frame_at(&frames, Duration::from_millis(1)).unwrap(),
            &frames[1]
        ));
        assert!(std::ptr::eq(
            frame_at(&frames, Duration::from_millis(2)).unwrap(),
            &frames[0]
        ));
        assert_eq!(
            frame_delay_at(&frames, Duration::ZERO),
            Some(Duration::from_millis(1))
        );
        assert_eq!(
            frame_delay_at(&frames, Duration::from_micros(1500)),
            Some(Duration::from_micros(500))
        );
    }

    #[test]
    fn named_cursor_samples_theme_image_one_to_one() {
        // (output scale, theme image px, expected logical size)
        for (scale, image_px, logical) in [(1.0, 24, 24), (1.5, 36, 24), (2.0, 48, 24)] {
            assert_eq!(physical_cursor_size(24, scale), image_px as u32);
            let (src, size, hotspot) = named_geometry(
                (image_px, image_px).into(),
                (image_px / 6, image_px / 3).into(),
                scale,
            );
            assert_eq!(
                src,
                Rectangle::from_size((image_px as f64, image_px as f64).into())
            );
            assert_eq!(size, Size::from((logical, logical)));
            assert_eq!(
                size.to_f64().to_physical(scale),
                Size::from((image_px as f64, image_px as f64))
            );
            assert_eq!(hotspot, Point::from((image_px / 6, image_px / 3)));
        }
        // Scale 1.0 keeps the previous geometry: image px == logical px.
        let (_, size, hotspot) = named_geometry((32, 32).into(), (4, 5).into(), 1.0);
        assert_eq!(size, Size::from((32, 32)));
        assert_eq!(hotspot, Point::from((4, 5)));
    }
}
