//! Compositor-native screenshots use frozen output frames for interactive regions.

use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::fd::{AsRawFd, OwnedFd},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::element::{Id, memory::MemoryRenderBuffer},
    },
    reexports::calloop::{
        Interest, Mode, PostAction, RegistrationToken,
        generic::Generic,
        timer::{TimeoutAction, Timer},
    },
    utils::{Buffer, Logical, Physical, Point, Rectangle, Size, Transform},
    wayland::selection::{SelectionTarget, data_device::set_data_device_selection},
};

use crate::{
    capture::{self, CapturedFrame},
    screenshot_notification::ScreenshotNotice,
    state::Villain,
};

const IMAGE_MIME: &str = "image/png";
const MAX_TRANSFERS: usize = 4;
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(5);
const BTN_LEFT: u32 = 0x110;

pub use knave_desktop_api::ScreenshotMode;

#[derive(Clone)]
pub enum SelectionPayload {
    ForwardToXwayland,
    Png(Arc<[u8]>),
}

/// One output's frozen pixels, placed in the layout's physical pixel space.
struct FrozenOutput {
    origin: Point<i32, Physical>,
    logical_size: Size<i32, Logical>,
    frame: CapturedFrame,
}

impl FrozenOutput {
    fn rect(&self) -> Rectangle<i32, Physical> {
        Rectangle::new(self.origin, (self.frame.size.w, self.frame.size.h).into())
    }
}

struct SelectionOutput {
    frozen: FrozenOutput,
    background: MemoryRenderBuffer,
    shade_ids: [Id; 4],
}

/// An interactive region selection over every output in the layout.
struct Selection {
    outputs: Vec<SelectionOutput>,
    scale: f64,
    bounds: Rectangle<i32, Physical>,
    destination: Destination,
    start: Option<Point<f64, Logical>>,
    end: Point<f64, Logical>,
    dragging: bool,
    border_ids: [Id; 4],
}

impl Selection {
    fn rect(&self) -> Option<Rectangle<i32, Physical>> {
        if !self.dragging {
            return None;
        }
        selection_rect(self.start?, self.end, self.scale, self.bounds)
    }
}

/// Frozen output data the renderer draws during a region selection.
pub(crate) struct OverlayOutput<'a> {
    pub rect: Rectangle<i32, Physical>,
    pub logical_size: Size<i32, Logical>,
    pub background: &'a MemoryRenderBuffer,
    pub shade_ids: &'a [Id; 4],
}

#[derive(Clone, Copy)]
enum Destination {
    Save,
    Clipboard,
}

struct Transfer {
    id: u64,
    io: RegistrationToken,
    timeout: RegistrationToken,
}

#[derive(Default)]
pub(crate) struct ScreenshotState {
    encoder: Encoder,
    selection: Option<Selection>,
    intercepted_buttons: std::collections::HashSet<u32>,
    pinch_gesture_active: bool,
    pinch_gesture_suppressed: bool,
    hold_gesture_active: bool,
    hold_gesture_suppressed: bool,
    transfers: Vec<Transfer>,
    next_transfer_id: u64,
    notifications: crate::screenshot_notification::ScreenshotNotifier,
}

impl ScreenshotState {
    // A later copy takes precedence over an unfinished screenshot.
    pub(crate) fn clipboard_changed(&mut self) {
        self.encoder.clipboard_changed = true;
    }

    pub(crate) fn selecting(&self) -> bool {
        self.selection.is_some()
    }

    pub(crate) fn intercepting_pointer(&self) -> bool {
        self.selection.is_some() || !self.intercepted_buttons.is_empty()
    }

    pub(crate) fn clear_intercepted_buttons(&mut self) {
        self.intercepted_buttons.clear();
    }

    pub(crate) fn begin_pinch_gesture(&mut self) -> bool {
        if self.pinch_gesture_active {
            return false;
        }
        self.pinch_gesture_active = true;
        self.pinch_gesture_suppressed = self.intercepting_pointer();
        !self.pinch_gesture_suppressed
    }

    pub(crate) fn update_pinch_gesture(&self) -> bool {
        self.pinch_gesture_active && !self.pinch_gesture_suppressed && !self.intercepting_pointer()
    }

    pub(crate) fn end_pinch_gesture(&mut self) -> bool {
        let forward = self.update_pinch_gesture();
        self.pinch_gesture_active = false;
        self.pinch_gesture_suppressed = false;
        forward
    }

    pub(crate) fn begin_hold_gesture(&mut self) -> bool {
        if self.hold_gesture_active {
            return false;
        }
        self.hold_gesture_active = true;
        self.hold_gesture_suppressed = self.intercepting_pointer();
        !self.hold_gesture_suppressed
    }

    pub(crate) fn update_hold_gesture(&self) -> bool {
        self.hold_gesture_active && !self.hold_gesture_suppressed && !self.intercepting_pointer()
    }

    pub(crate) fn end_hold_gesture(&mut self) -> bool {
        let forward = self.update_hold_gesture();
        self.hold_gesture_active = false;
        self.hold_gesture_suppressed = false;
        forward
    }

    pub(crate) fn clear_gesture_streams(&mut self) {
        self.pinch_gesture_active = false;
        self.pinch_gesture_suppressed = false;
        self.hold_gesture_active = false;
        self.hold_gesture_suppressed = false;
    }

    fn has_forwarded_gesture(&self) -> bool {
        (self.pinch_gesture_active && !self.pinch_gesture_suppressed)
            || (self.hold_gesture_active && !self.hold_gesture_suppressed)
    }

    pub(crate) fn overlay_outputs(&self) -> impl Iterator<Item = OverlayOutput<'_>> {
        self.selection
            .iter()
            .flat_map(|selection| selection.outputs.iter())
            .map(|output| OverlayOutput {
                rect: output.frozen.rect(),
                logical_size: output.frozen.logical_size,
                background: &output.background,
                shade_ids: &output.shade_ids,
            })
    }

    /// The selected region in layout physical pixels.
    pub(crate) fn selection_rect(&self) -> Option<Rectangle<i32, Physical>> {
        self.selection.as_ref().and_then(Selection::rect)
    }

    pub(crate) fn border_ids(&self) -> Option<&[Id; 4]> {
        self.selection
            .as_ref()
            .map(|selection| &selection.border_ids)
    }

    fn finish_transfer(
        &mut self,
        id: u64,
        handle: &smithay::reexports::calloop::LoopHandle<'static, Villain>,
    ) {
        if let Some(index) = self.transfers.iter().position(|transfer| transfer.id == id) {
            let transfer = self.transfers.swap_remove(index);
            handle.remove(transfer.timeout);
        }
    }
}

pub(crate) fn begin(
    state: &mut Villain,
    mode: ScreenshotMode,
    clipboard: bool,
) -> Result<(), String> {
    if state.screenshot.encoder.active.is_some() {
        return Err("a screenshot is still being encoded".into());
    }
    if state.screenshot.selecting() || !state.screenshot.intercepted_buttons.is_empty() {
        return Err("a screenshot selection is already active".into());
    }
    if !state.pressed_buttons.is_empty() {
        return Err("finish the current pointer gesture before taking a screenshot".into());
    }
    if state.screenshot.has_forwarded_gesture() {
        return Err("finish the current pointer gesture before taking a screenshot".into());
    }

    let destination = if clipboard {
        Destination::Clipboard
    } else {
        Destination::Save
    };
    state.cancel_swipe(0);
    state.cancel_workspace_motion();
    match mode {
        ScreenshotMode::Region => {
            let (frozen, scale) = freeze_outputs(state, None)?;
            let bounds = layout_bounds(&frozen);
            let outputs: Vec<_> = frozen
                .into_iter()
                .map(|frozen| SelectionOutput {
                    background: MemoryRenderBuffer::from_slice(
                        &frozen.frame.pixels,
                        Fourcc::Abgr8888,
                        (frozen.frame.size.w, frozen.frame.size.h),
                        1,
                        Transform::Normal,
                        None,
                    ),
                    frozen,
                    shade_ids: std::array::from_fn(|_| Id::new()),
                })
                .collect();
            let output_count = outputs.len();
            let pointer = state.pointer_location;
            state.screenshot.selection = Some(Selection {
                outputs,
                scale,
                bounds,
                destination,
                start: None,
                end: pointer,
                dragging: false,
                border_ids: std::array::from_fn(|_| Id::new()),
            });
            state.cursor.set_screenshot_override(true);
            state.request_repaint();
            tracing::info!(
                outputs = output_count,
                "screenshot region selection started"
            );
            Ok(())
        }
        ScreenshotMode::Output => {
            let frame = capture::screenshot_frame(state)?;
            finish(state, frame.size, frame.pixels, destination)
        }
        ScreenshotMode::Window => {
            let area = focused_window_area(state)?;
            let (frozen, scale) = freeze_outputs(state, Some(area))?;
            let outputs: Vec<_> = frozen.iter().collect();
            let bounds = layout_bounds(&frozen);
            // Preserve the single-output behavior of clipping a window that
            // extends past the edge of the display layout.
            let window: Rectangle<i32, Physical> = area.to_physical_precise_round(scale);
            let rect = window
                .intersection(bounds)
                .ok_or_else(|| "the focused window is not visible".to_owned())?;
            let (size, pixels) = composite_pixels(&outputs, rect)?;
            finish(state, size, pixels, destination)
        }
    }
}

/// Freeze every output that intersects `area`, or every output when `area`
/// is `None`. All outputs use the compositor's single output scale, so their
/// frames tile one physical space addressed by logical layout coordinates.
fn freeze_outputs(
    state: &mut Villain,
    area: Option<Rectangle<i32, Logical>>,
) -> Result<(Vec<FrozenOutput>, f64), String> {
    let outputs: Vec<_> = state
        .space
        .outputs()
        .filter(|output| {
            !state.outputs_mirrored()
                || state
                    .output_layout
                    .as_ref()
                    .is_some_and(|pair| *output == pair.primary())
        })
        .filter_map(|output| {
            let geometry = state.space.output_geometry(output)?;
            area.is_none_or(|area| area.overlaps(geometry))
                .then(|| (output.clone(), geometry))
        })
        .collect();
    if outputs.is_empty() {
        return Err(match area {
            Some(_) => "the focused window is not visible".into(),
            None => "no output is available".into(),
        });
    }
    let mut scale = None;
    let mut frozen = Vec::with_capacity(outputs.len());
    for (output, geometry) in outputs {
        let frame = capture::screenshot_output_frame(state, &output)?;
        let shared = *scale.get_or_insert(frame.scale);
        if (frame.scale - shared).abs() > f64::EPSILON {
            return Err("outputs with different scales cannot share one screenshot".into());
        }
        let origin = geometry.loc.to_physical_precise_round(shared);
        frozen.push(FrozenOutput {
            origin,
            logical_size: geometry.size,
            frame,
        });
    }
    Ok((frozen, scale.unwrap_or(1.0)))
}

fn layout_bounds<'a>(
    outputs: impl IntoIterator<Item = &'a FrozenOutput>,
) -> Rectangle<i32, Physical> {
    outputs
        .into_iter()
        .map(FrozenOutput::rect)
        .reduce(Rectangle::merge)
        .unwrap_or_default()
}

pub(crate) fn cancel(state: &mut Villain, restore_pointer_focus: bool) {
    if state.screenshot.selection.take().is_none() {
        return;
    }
    state.cursor.set_screenshot_override(false);
    state.request_repaint();
    if restore_pointer_focus && state.screenshot.intercepted_buttons.is_empty() {
        state.refresh_pointer(0);
    }
    tracing::info!("screenshot region selection cancelled");
}

pub(crate) fn pointer_motion(state: &mut Villain) -> bool {
    let selecting = state.screenshot.selection.is_some();
    if let Some(selection) = state.screenshot.selection.as_mut() {
        if selection.dragging {
            selection.end = state.pointer_location;
        }
        state.request_repaint();
    }
    selecting || !state.screenshot.intercepted_buttons.is_empty()
}

pub(crate) fn pointer_button(state: &mut Villain, button: u32, pressed: bool, time: u32) -> bool {
    let selecting = state.screenshot.selection.is_some();
    if !selecting && !state.screenshot.intercepted_buttons.contains(&button) {
        return false;
    }

    if pressed {
        state.screenshot.intercepted_buttons.insert(button);
        if button == BTN_LEFT
            && let Some(selection) = state.screenshot.selection.as_mut()
        {
            selection.start = Some(state.pointer_location);
            selection.end = state.pointer_location;
            selection.dragging = true;
            state.request_repaint();
        }
        return true;
    }

    let tracked = state.screenshot.intercepted_buttons.remove(&button);
    if button == BTN_LEFT && tracked && selecting {
        let selection = state
            .screenshot
            .selection
            .take()
            .expect("selection checked");
        state.cursor.set_screenshot_override(false);
        if let Some(rect) = selection.rect() {
            let outputs: Vec<_> = selection
                .outputs
                .iter()
                .map(|output| &output.frozen)
                .collect();
            let result = composite_pixels(&outputs, rect)
                .and_then(|(size, pixels)| finish(state, size, pixels, selection.destination));
            if let Err(error) = result {
                tracing::warn!(%error, "region screenshot failed");
            }
        } else {
            tracing::debug!("screenshot region was empty");
        }
        state.request_repaint();
        if state.screenshot.intercepted_buttons.is_empty() {
            state.refresh_pointer(time);
        }
    } else if !state.screenshot.selection.is_some()
        && state.screenshot.intercepted_buttons.is_empty()
    {
        state.refresh_pointer(time);
    }
    true
}

pub(crate) fn keyboard_key(state: &mut Villain, key: u32, pressed: bool) -> bool {
    if !state.screenshot.selecting() {
        return false;
    }
    if pressed && key == smithay::input::keyboard::keysyms::KEY_Escape {
        cancel(state, true);
    }
    true
}

/// Convert a logical drag to layout physical pixels, clamped to the layout.
fn selection_rect(
    start: Point<f64, Logical>,
    end: Point<f64, Logical>,
    scale: f64,
    bounds: Rectangle<i32, Physical>,
) -> Option<Rectangle<i32, Physical>> {
    let (left, top) = (bounds.loc.x, bounds.loc.y);
    let right = left.saturating_add(bounds.size.w);
    let bottom = top.saturating_add(bounds.size.h);
    let x0 = ((start.x.min(end.x) * scale).floor() as i32).clamp(left, right);
    let y0 = ((start.y.min(end.y) * scale).floor() as i32).clamp(top, bottom);
    let x1 = ((start.x.max(end.x) * scale).ceil() as i32).clamp(left, right);
    let y1 = ((start.y.max(end.y) * scale).ceil() as i32).clamp(top, bottom);
    (x1 > x0 && y1 > y0).then(|| Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into()))
}

/// Split the part of `output` outside `selection` into top, bottom, left and
/// right shade rectangles. Empty rectangles are returned for unused slots.
pub(crate) fn shade_rects(
    output: Rectangle<i32, Physical>,
    selection: Option<Rectangle<i32, Physical>>,
) -> [Rectangle<i32, Physical>; 4] {
    let empty = Rectangle::default();
    let Some(inner) = selection.and_then(|selection| output.intersection(selection)) else {
        return [output, empty, empty, empty];
    };
    let output_right = output.loc.x + output.size.w;
    let output_bottom = output.loc.y + output.size.h;
    let inner_right = inner.loc.x + inner.size.w;
    let inner_bottom = inner.loc.y + inner.size.h;
    [
        Rectangle::new(
            output.loc,
            (output.size.w, inner.loc.y - output.loc.y).into(),
        ),
        Rectangle::new(
            (output.loc.x, inner_bottom).into(),
            (output.size.w, output_bottom - inner_bottom).into(),
        ),
        Rectangle::new(
            (output.loc.x, inner.loc.y).into(),
            (inner.loc.x - output.loc.x, inner.size.h).into(),
        ),
        Rectangle::new(
            (inner_right, inner.loc.y).into(),
            (output_right - inner_right, inner.size.h).into(),
        ),
    ]
}

fn focused_window_area(state: &Villain) -> Result<Rectangle<i32, Logical>, String> {
    let window = state
        .focused_window()
        .ok_or_else(|| "there is no focused window to capture".to_owned())?;
    state
        .workspace_layout(state.active_workspace)
        .into_iter()
        .find(|entry| entry.0 == window && entry.5)
        .map(|entry| entry.1)
        .ok_or_else(|| "the focused window is not visible".to_owned())
}

#[derive(Default)]
struct Encoder {
    active: Option<std::thread::JoinHandle<()>>,
    clipboard_changed: bool,
}

impl Encoder {
    fn reap(&mut self) {
        if let Some(worker) = self.active.take()
            && worker.join().is_err()
        {
            tracing::error!("screenshot encoder panicked");
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.reap();
    }
}

struct Completed {
    notice: ScreenshotNotice,
    clipboard: Option<Arc<[u8]>>,
}

fn finish(
    state: &mut Villain,
    size: Size<i32, Buffer>,
    pixels: Vec<u8>,
    destination: Destination,
) -> Result<(), String> {
    use smithay::reexports::calloop::channel::{self, Event};

    let environment = state.application_environment();
    let (sender, receiver) = channel::channel::<Result<Completed, String>>();
    let token = state
        .loop_handle
        .insert_source(receiver, |event, _, state| match event {
            Event::Closed => {
                state.screenshot.encoder.reap();
                // Encoding leaves several screen-sized buffers freed in the
                // worker's arena.
                crate::heap::trim();
            }
            Event::Msg(Err(error)) => tracing::error!(%error, "screenshot failed"),
            Event::Msg(Ok(done)) => {
                if state.session_lock.active {
                    return;
                }
                if let Some(png) = done.clipboard {
                    if state.screenshot.encoder.clipboard_changed {
                        return;
                    }
                    set_data_device_selection::<Villain>(
                        &state.display_handle,
                        &state.seat,
                        vec![IMAGE_MIME.into()],
                        SelectionPayload::Png(png),
                    );
                    if let Err(error) = announce_screenshot_clipboard_to_xwayland(state) {
                        tracing::warn!(%error, "could not export screenshot clipboard to XWayland");
                    }
                    tracing::info!("screenshot copied to clipboard");
                }
                state.screenshot.notifications.submit(done.notice);
            }
        })
        .map_err(|err| err.error.to_string())?;

    let worker = std::thread::Builder::new()
        .name("villain-png".into())
        .spawn(move || {
            let (width, height) = (size.w as u32, size.h as u32);
            let result = encode_png(width, height, &pixels).and_then(|encoded| match destination {
                Destination::Save => {
                    let path = save_png(&encoded)?;
                    tracing::info!(path = %path.display(), width, height, "screenshot saved");
                    Ok(Completed {
                        notice: ScreenshotNotice::saved(path, width, height, &pixels, environment),
                        clipboard: None,
                    })
                }
                Destination::Clipboard => Ok(Completed {
                    notice: ScreenshotNotice::copied(width, height, &pixels),
                    clipboard: Some(encoded.into()),
                }),
            });
            if let Err(Err(error)) = sender.send(result).map_err(|e| e.0) {
                tracing::error!(%error, "screenshot failed during shutdown");
            }
        })
        .map_err(|error| {
            state.loop_handle.remove(token);
            error.to_string()
        })?;
    state.screenshot.encoder.active = Some(worker);
    state.screenshot.encoder.clipboard_changed = false;
    Ok(())
}

pub(crate) fn announce_screenshot_clipboard_to_xwayland(state: &mut Villain) -> Result<(), String> {
    let Some(xwm) = state.xwm.as_mut() else {
        return Ok(());
    };
    xwm.new_selection(
        SelectionTarget::Clipboard,
        Some(vec![IMAGE_MIME.to_owned()]),
    )
    .map_err(|error| error.to_string())?;
    // Do not wait for an unrelated X11 reply on the compositor event loop.
    // Smithay queues the owner change and its XWayland source flushes queued
    // requests as part of the normal event-loop cycle.
    Ok(())
}

/// Copy `rect` (layout physical pixels) out of the frozen outputs. Parts of
/// the rectangle that no output covers stay fully transparent.
fn composite_pixels(
    outputs: &[&FrozenOutput],
    rect: Rectangle<i32, Physical>,
) -> Result<(Size<i32, Buffer>, Vec<u8>), String> {
    if rect.size.w <= 0 || rect.size.h <= 0 {
        return Err("screenshot selection is empty".into());
    }
    // Each frozen frame is already bounded; bound the composite by their count.
    let limit = capture::MAX_PIXELS.saturating_mul(outputs.len().max(1) as i64);
    if i64::from(rect.size.w) * i64::from(rect.size.h) > limit {
        return Err("screenshot selection exceeds the pixel limit".into());
    }
    let width = rect.size.w as usize;
    let mut pixels = vec![0; width * rect.size.h as usize * 4];
    for output in outputs {
        let frame = &output.frame;
        let source_stride = frame.size.w as usize * 4;
        if frame.pixels.len() != source_stride * frame.size.h as usize {
            return Err("captured image has an invalid pixel buffer".into());
        }
        let Some(overlap) = output.rect().intersection(rect) else {
            continue;
        };
        let row_bytes = overlap.size.w as usize * 4;
        let source_x = (overlap.loc.x - output.origin.x) as usize;
        let target_x = (overlap.loc.x - rect.loc.x) as usize;
        for y in overlap.loc.y..overlap.loc.y + overlap.size.h {
            let source = (y - output.origin.y) as usize * source_stride + source_x * 4;
            let target = ((y - rect.loc.y) as usize * width + target_x) * 4;
            pixels[target..target + row_bytes]
                .copy_from_slice(&frame.pixels[source..source + row_bytes]);
        }
    }
    Ok(((rect.size.w, rect.size.h).into(), pixels))
}

fn encode_png(width: u32, height: u32, pixels: &[u8]) -> Result<Vec<u8>, String> {
    let mut encoded = Vec::new();
    let mut encoder = png::Encoder::new(&mut encoded, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().map_err(|error| error.to_string())?;
    writer
        .write_image_data(pixels)
        .map_err(|error| error.to_string())?;
    drop(writer);
    Ok(encoded)
}

fn save_png(bytes: &[u8]) -> Result<PathBuf, String> {
    let base = std::env::var_os("XDG_PICTURES_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(dirs::picture_dir)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|home| home.join("Pictures"))
        })
        .ok_or_else(|| "could not locate the Pictures directory".to_owned())?;
    let directory = base.join("Screenshots");
    let timestamp = local_timestamp(SystemTime::now())?;
    save_png_in(&directory, &timestamp, bytes)
}

fn save_png_in(directory: &Path, timestamp: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    fs::create_dir_all(directory)
        .map_err(|error| format!("could not create {}: {error}", directory.display()))?;
    for suffix in 0..1000 {
        let name = if suffix == 0 {
            format!("Screenshot_{timestamp}.png")
        } else {
            format!("Screenshot_{timestamp}-{suffix}.png")
        };
        let path = directory.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                if let Err(error) = file.write_all(bytes) {
                    let _ = fs::remove_file(&path);
                    return Err(format!("could not write {}: {error}", path.display()));
                }
                return Ok(path);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("could not create {}: {error}", path.display())),
        }
    }
    Err("could not allocate a unique screenshot filename".into())
}

fn local_timestamp(now: SystemTime) -> Result<String, String> {
    unsafe extern "C" {
        fn tzset();
    }
    let seconds: libc::time_t = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .try_into()
        .map_err(|_| "screenshot timestamp is out of range".to_owned())?;
    let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: `tzset` refreshes timezone data before `localtime_r` fills caller-owned storage.
    let local = unsafe {
        tzset();
        if libc::localtime_r(&seconds, local.as_mut_ptr()).is_null() {
            return Err("could not determine the local time for the screenshot filename".into());
        }
        local.assume_init()
    };
    Ok(format_timestamp(&local))
}

fn format_timestamp(local: &libc::tm) -> String {
    format!(
        "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        local.tm_year + 1900,
        local.tm_mon + 1,
        local.tm_mday,
        local.tm_hour,
        local.tm_min,
        local.tm_sec,
    )
}

pub(crate) fn send_selection(
    state: &mut Villain,
    mime_type: &str,
    fd: OwnedFd,
    payload: &SelectionPayload,
) {
    let SelectionPayload::Png(bytes) = payload else {
        return;
    };
    if mime_type != IMAGE_MIME {
        return;
    }
    if state.screenshot.transfers.len() >= MAX_TRANSFERS {
        tracing::warn!("screenshot clipboard transfer limit reached");
        return;
    }
    let fd_number = fd.as_raw_fd();
    // Clipboard consumers may be slow; keep all pipe writes nonblocking on the compositor loop.
    let flags = unsafe { libc::fcntl(fd_number, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd_number, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        tracing::warn!(error = %io::Error::last_os_error(), "could not prepare screenshot clipboard pipe");
        return;
    }
    let file = std::fs::File::from(fd);
    state.screenshot.next_transfer_id = state.screenshot.next_transfer_id.wrapping_add(1);
    let id = state.screenshot.next_transfer_id;
    let bytes = Arc::clone(bytes);
    let handle = state.loop_handle.clone();
    let mut offset = 0usize;
    let source = Generic::new(file, Interest::WRITE, Mode::Level);
    let io_token = match handle.insert_source(source, move |_, source, state| {
        // The event-loop callback exclusively owns this registered pipe source.
        let result = unsafe { source.get_mut() }.write(&bytes[offset..]);
        match result {
            Ok(0) if offset == bytes.len() => {
                state
                    .screenshot
                    .finish_transfer(id, &state.loop_handle.clone());
                Ok(PostAction::Remove)
            }
            Ok(0) => {
                tracing::warn!("screenshot clipboard pipe closed before transfer completed");
                state
                    .screenshot
                    .finish_transfer(id, &state.loop_handle.clone());
                Ok(PostAction::Remove)
            }
            Ok(written) => {
                offset += written;
                if offset == bytes.len() {
                    state
                        .screenshot
                        .finish_transfer(id, &state.loop_handle.clone());
                    Ok(PostAction::Remove)
                } else {
                    Ok(PostAction::Continue)
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(PostAction::Continue),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(PostAction::Continue),
            Err(error) => {
                tracing::warn!(%error, "screenshot clipboard transfer failed");
                state
                    .screenshot
                    .finish_transfer(id, &state.loop_handle.clone());
                Ok(PostAction::Remove)
            }
        }
    }) {
        Ok(token) => token,
        Err(error) => {
            tracing::warn!(%error, "could not register screenshot clipboard pipe");
            return;
        }
    };
    let timeout = match handle.insert_source(
        Timer::from_duration(TRANSFER_TIMEOUT),
        move |_, _, state| {
            if let Some(index) = state
                .screenshot
                .transfers
                .iter()
                .position(|transfer| transfer.id == id)
            {
                let transfer = state.screenshot.transfers.swap_remove(index);
                state.loop_handle.remove(transfer.io);
                tracing::warn!("screenshot clipboard transfer timed out");
            }
            TimeoutAction::Drop
        },
    ) {
        Ok(token) => token,
        Err(error) => {
            handle.remove(io_token);
            tracing::warn!(%error, "could not register screenshot clipboard timeout");
            return;
        }
    };
    state.screenshot.transfers.push(Transfer {
        id,
        io: io_token,
        timeout,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an isolated XDG_RUNTIME_DIR"]
    fn newer_clipboard_wins_while_png_is_in_flight() {
        use smithay::reexports::{calloop::EventLoop, wayland_server::Display};
        use smithay::wayland::selection::data_device::current_data_device_selection_userdata;
        let mut events = EventLoop::try_new().unwrap();
        let mut state = Villain::new(
            &mut events,
            Display::new().unwrap(),
            crate::config::RuntimeConfig::load().unwrap(),
        );
        finish(
            &mut state,
            (1, 1).into(),
            vec![255; 4],
            Destination::Clipboard,
        )
        .unwrap();
        assert!(
            begin(&mut state, ScreenshotMode::Output, false)
                .unwrap_err()
                .contains("encoded")
        );
        state.screenshot.clipboard_changed();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while state.screenshot.encoder.active.is_some() {
            assert!(std::time::Instant::now() < deadline);
            events
                .dispatch(Duration::from_millis(20), &mut state)
                .unwrap();
        }
        assert!(current_data_device_selection_userdata(&state.seat).is_none());
    }

    fn frozen(origin: (i32, i32), size: (i32, i32), color: [u8; 4]) -> FrozenOutput {
        FrozenOutput {
            origin: origin.into(),
            logical_size: size.into(),
            frame: CapturedFrame {
                size: size.into(),
                scale: 1.0,
                pixels: color.repeat((size.0 * size.1) as usize),
            },
        }
    }

    /// The two-output nested layout: a wider primary and a shorter secondary to its right.
    fn two_outputs() -> [FrozenOutput; 2] {
        [
            frozen((0, 0), (40, 30), [255, 0, 0, 255]),
            frozen((40, 0), (20, 20), [0, 0, 255, 255]),
        ]
    }

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Physical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    fn pixel(pixels: &[u8], width: i32, x: i32, y: i32) -> [u8; 4] {
        let offset = ((y * width + x) * 4) as usize;
        pixels[offset..offset + 4].try_into().unwrap()
    }

    #[test]
    fn layout_bounds_cover_every_output() {
        let outputs = two_outputs();
        assert_eq!(layout_bounds(&outputs), rect(0, 0, 60, 30));
    }

    #[test]
    fn selection_on_secondary_output_is_not_clamped_to_primary() {
        let bounds = rect(0, 0, 60, 30);
        let selected = selection_rect((45.0, 2.0).into(), (55.0, 12.0).into(), 1.0, bounds);
        assert_eq!(selected, Some(rect(45, 2, 10, 10)));
    }

    #[test]
    fn selection_spans_outputs_and_clamps_to_layout_bounds() {
        let bounds = rect(0, 0, 60, 30);
        let selected = selection_rect((30.0, 25.0).into(), (90.0, -5.0).into(), 1.0, bounds);
        assert_eq!(selected, Some(rect(30, 0, 30, 25)));
        assert_eq!(
            selection_rect((70.0, 5.0).into(), (80.0, 9.0).into(), 1.0, bounds),
            None
        );
    }

    #[test]
    fn selection_scales_logical_drag_to_layout_pixels() {
        let bounds = rect(0, 0, 90, 45);
        let selected = selection_rect((40.5, 1.0).into(), (50.0, 3.0).into(), 1.5, bounds);
        assert_eq!(selected, Some(rect(60, 1, 15, 4)));
    }

    #[test]
    fn composite_reads_secondary_pixels_at_its_layout_origin() {
        let outputs = two_outputs();
        let refs: Vec<_> = outputs.iter().collect();
        let (size, pixels) = composite_pixels(&refs, rect(45, 2, 10, 10)).unwrap();
        assert_eq!((size.w, size.h), (10, 10));
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| *px == [0, 0, 255, 255])
        );
    }

    #[test]
    fn composite_stitches_outputs_and_leaves_uncovered_area_transparent() {
        let outputs = two_outputs();
        let refs: Vec<_> = outputs.iter().collect();
        let (size, pixels) = composite_pixels(&refs, rect(30, 10, 20, 20)).unwrap();
        assert_eq!((size.w, size.h), (20, 20));
        assert_eq!(pixel(&pixels, 20, 0, 0), [255, 0, 0, 255]);
        assert_eq!(pixel(&pixels, 20, 9, 19), [255, 0, 0, 255]);
        assert_eq!(pixel(&pixels, 20, 10, 0), [0, 0, 255, 255]);
        assert_eq!(pixel(&pixels, 20, 19, 9), [0, 0, 255, 255]);
        // Below the shorter secondary output no display has pixels.
        assert_eq!(pixel(&pixels, 20, 10, 10), [0, 0, 0, 0]);
        assert_eq!(pixel(&pixels, 20, 19, 19), [0, 0, 0, 0]);
    }

    #[test]
    fn composite_rejects_empty_and_malformed_input() {
        let outputs = two_outputs();
        let refs: Vec<_> = outputs.iter().collect();
        assert!(composite_pixels(&refs, rect(5, 5, 0, 3)).is_err());
        let mut broken = frozen((0, 0), (4, 4), [1, 2, 3, 4]);
        broken.frame.pixels.pop();
        assert!(composite_pixels(&[&broken], rect(0, 0, 2, 2)).is_err());
    }

    #[test]
    fn shading_keeps_the_selection_clear_on_each_output() {
        let [primary, secondary] = two_outputs();
        let selection = rect(45, 2, 10, 10);
        let area = |rects: [Rectangle<i32, Physical>; 4]| -> i32 {
            rects
                .iter()
                .map(|r| r.size.w.max(0) * r.size.h.max(0))
                .sum()
        };

        let primary_shade = shade_rects(primary.rect(), Some(selection));
        assert_eq!(primary_shade[0], primary.rect());
        assert_eq!(area(primary_shade), 40 * 30);

        let secondary_shade = shade_rects(secondary.rect(), Some(selection));
        assert_eq!(area(secondary_shade), 20 * 20 - 10 * 10);
        assert!(
            secondary_shade
                .iter()
                .all(|shade| !shade.overlaps(selection))
        );
    }

    #[test]
    fn gestures_suppressed_by_screenshot_selection_stay_suppressed_until_end() {
        let mut screenshot = ScreenshotState::default();
        screenshot.intercepted_buttons.insert(BTN_LEFT);

        assert!(!screenshot.begin_pinch_gesture());
        assert!(!screenshot.update_pinch_gesture());
        screenshot.intercepted_buttons.clear();
        assert!(!screenshot.update_pinch_gesture());
        assert!(!screenshot.end_pinch_gesture());

        screenshot.intercepted_buttons.insert(BTN_LEFT);
        assert!(!screenshot.begin_hold_gesture());
        assert!(!screenshot.update_hold_gesture());
        screenshot.intercepted_buttons.clear();
        assert!(!screenshot.update_hold_gesture());
        assert!(!screenshot.end_hold_gesture());
        screenshot.clear_gesture_streams();
        assert!(screenshot.begin_hold_gesture());
        assert!(screenshot.end_hold_gesture());
    }

    #[test]
    fn forwarded_gesture_is_detected_while_active() {
        let mut screenshot = ScreenshotState::default();
        assert!(screenshot.begin_pinch_gesture());
        assert!(screenshot.has_forwarded_gesture());
        assert!(screenshot.end_pinch_gesture());
        assert!(!screenshot.has_forwarded_gesture());

        assert!(screenshot.begin_hold_gesture());
        assert!(screenshot.has_forwarded_gesture());
        assert!(screenshot.end_hold_gesture());
        assert!(!screenshot.has_forwarded_gesture());
    }

    #[test]
    fn screenshot_timestamp_uses_conventional_format() {
        // SAFETY: all fields used by `format_timestamp` are explicitly initialized.
        let mut local: libc::tm = unsafe { std::mem::zeroed() };
        local.tm_year = 2026 - 1900;
        local.tm_mon = 12 - 1;
        local.tm_mday = 23;
        local.tm_hour = 22;
        local.tm_min = 42;
        local.tm_sec = 5;
        assert_eq!(format_timestamp(&local), "2026-12-23_22-42-05");

        local.tm_year = 2026 - 1900;
        local.tm_mon = 0;
        local.tm_mday = 3;
        local.tm_hour = 4;
        local.tm_min = 5;
        local.tm_sec = 6;
        assert_eq!(format_timestamp(&local), "2026-01-03_04-05-06");
    }

    #[test]
    fn save_png_appends_incrementing_suffix_on_collision() {
        let directory = std::env::temp_dir().join(format!(
            "villain-screenshot-test-{}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&directory);

        let first = save_png_in(&directory, "2026-12-23_22-42-05", b"first").unwrap();
        let second = save_png_in(&directory, "2026-12-23_22-42-05", b"second").unwrap();
        let third = save_png_in(&directory, "2026-12-23_22-42-05", b"third").unwrap();

        assert_eq!(
            first.file_name().and_then(|name| name.to_str()),
            Some("Screenshot_2026-12-23_22-42-05.png")
        );
        assert_eq!(
            second.file_name().and_then(|name| name.to_str()),
            Some("Screenshot_2026-12-23_22-42-05-1.png")
        );
        assert_eq!(
            third.file_name().and_then(|name| name.to_str()),
            Some("Screenshot_2026-12-23_22-42-05-2.png")
        );
        assert_eq!(fs::read(&first).unwrap(), b"first");
        assert_eq!(fs::read(&second).unwrap(), b"second");
        assert_eq!(fs::read(&third).unwrap(), b"third");

        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn local_timestamp_matches_expected_shape() {
        let timestamp = local_timestamp(SystemTime::now()).unwrap();
        assert_eq!(timestamp.len(), 19, "timestamp was {timestamp}");
        let bytes = timestamp.as_bytes();
        assert_eq!(bytes[4], b'-');
        assert_eq!(bytes[7], b'-');
        assert_eq!(bytes[10], b'_');
        assert_eq!(bytes[13], b'-');
        assert_eq!(bytes[16], b'-');
        for (index, byte) in bytes.iter().enumerate() {
            if !matches!(index, 4 | 7 | 10 | 13 | 16) {
                assert!(byte.is_ascii_digit(), "non-digit at {index} in {timestamp}");
            }
        }
    }

    #[test]
    fn local_timestamp_picks_up_runtime_timezone_changes_and_collides_safely() {
        const CHILD_ENV: &str = "VILLAIN_SCREENSHOT_TZ_TEST_CHILD";
        if std::env::var_os(CHILD_ENV).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "screenshot::tests::local_timestamp_picks_up_runtime_timezone_changes_and_collides_safely",
                    "--test-threads=1",
                ])
                .env(CHILD_ENV, "1")
                .status()
                .unwrap();
            assert!(status.success(), "timezone child test failed: {status}");
            return;
        }

        // 2026-12-23T16:57:05Z (22:42:05 in UTC+05:45) and 2026-12-23T22:42:05Z.
        let npt_instant = UNIX_EPOCH + Duration::from_secs(1_798_045_025);
        let utc_instant = UNIX_EPOCH + Duration::from_secs(1_798_065_725);
        let directory = std::env::temp_dir().join(format!(
            "villain-screenshot-tz-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&directory);

        // SAFETY: this child process runs with `--test-threads=1` and no worker threads exist.
        unsafe { std::env::set_var("TZ", "UTC0") };
        assert_eq!(local_timestamp(npt_instant).unwrap(), "2026-12-23_16-57-05");
        let utc_stamp = local_timestamp(utc_instant).unwrap();
        assert_eq!(utc_stamp, "2026-12-23_22-42-05");
        let first = save_png_in(&directory, &utc_stamp, b"utc").unwrap();

        // Switch timezone in-process and confirm `tzset` refreshes `localtime_r`.
        // SAFETY: this child process runs with `--test-threads=1` and no worker threads exist.
        unsafe { std::env::set_var("TZ", "NPT-5:45") };
        let after = local_timestamp(npt_instant).unwrap();
        assert_eq!(after, "2026-12-23_22-42-05");
        let second = save_png_in(&directory, &after, b"npt").unwrap();

        assert_eq!(
            first.file_name().and_then(|name| name.to_str()),
            Some("Screenshot_2026-12-23_22-42-05.png")
        );
        assert_eq!(
            second.file_name().and_then(|name| name.to_str()),
            Some("Screenshot_2026-12-23_22-42-05-1.png")
        );
        assert_eq!(fs::read(&first).unwrap(), b"utc");
        assert_eq!(fs::read(&second).unwrap(), b"npt");

        let _ = fs::remove_dir_all(&directory);
    }
}
