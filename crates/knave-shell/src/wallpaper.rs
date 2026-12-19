//! Static `wl_shm` wallpaper surface.
//!
//! Streams PNG scanlines directly into the target `Xrgb8888` buffer on
//! startup, resize/scale changes, and configuration reloads without
//! initializing a GPU context or retaining decoded full-resolution bitmaps in RAM.

use crate::wallpaper_reload::{AppliedWallpaper, ReloadUpdate, ReloadWorker};
use knave_ui::ImageFit;
use knave_wayland::{KeyboardMode, OutputTarget, ShmLayerApp, SurfaceLayer, SurfaceOptions, Waker};
use std::{
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
};

const MAX_PNG_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PNG_SIDE: u32 = 16384;
const MAX_PNG_PIXELS: u64 = 16 * 1024 * 1024;

/// Starts the configured wallpaper on its own thread and Wayland connection.
/// The `wl_shm` surface stays outside the host's GPU render loop, and reloads
/// that clear or assign the wallpaper update the running surface.
pub(crate) fn spawn(
    config: &knave_config::Config,
    output: OutputTarget,
) -> Result<std::thread::JoinHandle<()>, String> {
    let (path, fit) =
        match config.effective_wallpaper(&knave_config::DataDirectories::from_environment()) {
            Some(effective) => (Some(effective.image), image_fit(effective.fit.as_str())?),
            None => (None, ImageFit::Cover),
        };
    std::thread::Builder::new()
        .name("knave-wallpaper".into())
        .spawn(move || {
            if let Err(error) = run(path.as_deref(), fit, output) {
                eprintln!("knave-shell: wallpaper stopped: {error}");
            }
        })
        .map_err(|e| e.to_string())
}

fn run(path: Option<&str>, fit: ImageFit, output: OutputTarget) -> Result<(), String> {
    let startup_path = path.and_then(|path| match validate_png(Path::new(path)) {
        Ok(()) => Some(PathBuf::from(path)),
        Err(error) => {
            eprintln!("knave-shell: wallpaper {path}: {error}; using black");
            None
        }
    });
    knave_wayland::run_shm_layer_on_output(
        SurfaceOptions {
            keyboard: KeyboardMode::None,
            layer: SurfaceLayer::Background,
            namespace: "knave-shell-wallpaper".into(),
            ..Default::default()
        },
        Wallpaper {
            path: startup_path,
            fit,
            worker: None,
            stale: false,
        },
        output,
    )
    .map_err(|e| e.to_string())
}

fn image_fit(fit: &str) -> Result<ImageFit, String> {
    match fit {
        "cover" => Ok(ImageFit::Cover),
        "contain" => Ok(ImageFit::Contain),
        "stretch" => Ok(ImageFit::Stretch),
        _ => Err("wallpaper fit must be cover, contain, or stretch".into()),
    }
}

fn open_png_reader(path: &Path) -> Result<png::Reader<BufReader<File>>, String> {
    if !path.is_absolute() || !path.is_file() {
        return Err("expected an absolute path to a regular PNG file".into());
    }
    let file = File::open(path).map_err(|e| e.to_string())?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if metadata.len() > MAX_PNG_BYTES {
        return Err("image exceeds 64 MiB".into());
    }
    let mut decoder = png::Decoder::new_with_limits(
        BufReader::new(file),
        png::Limits {
            bytes: 128 * 1024 * 1024,
        },
    );
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let reader = decoder.read_info().map_err(|e| e.to_string())?;
    let (w, h) = (reader.info().width, reader.info().height);
    if w == 0
        || h == 0
        || w > MAX_PNG_SIDE
        || h > MAX_PNG_SIDE
        || u64::from(w) * u64::from(h) > MAX_PNG_PIXELS
    {
        return Err("image exceeds 16384 per side or 16 Mi pixels".into());
    }
    let (color_type, bit_depth) = reader.output_color_type();
    if bit_depth != png::BitDepth::Eight
        || !matches!(
            color_type,
            png::ColorType::Rgb
                | png::ColorType::Rgba
                | png::ColorType::Grayscale
                | png::ColorType::GrayscaleAlpha
        )
    {
        return Err("unsupported PNG pixel format".into());
    }
    Ok(reader)
}

/// Validates that `path` is a readable, bounded PNG stream without keeping its
/// decoded pixels in memory.
pub(crate) fn validate_png(path: &Path) -> Result<(), String> {
    let mut reader = open_png_reader(path)?;
    if reader.info().interlaced {
        while reader
            .next_interlaced_row()
            .map_err(|e| e.to_string())?
            .is_some()
        {}
    } else {
        while reader.next_row().map_err(|e| e.to_string())?.is_some() {}
    }
    Ok(())
}

struct Wallpaper {
    path: Option<PathBuf>,
    fit: ImageFit,
    worker: Option<ReloadWorker>,
    // The host drains updates before asking whether to redraw, so an applied
    // update must stay visible here until it is rendered.
    stale: bool,
}

impl Wallpaper {
    fn apply(&mut self, update: ReloadUpdate) {
        match update {
            ReloadUpdate::Image { fit, path } => {
                self.fit = fit;
                self.path = path;
            }
            ReloadUpdate::FitChange { fit } => self.fit = fit,
        }
        self.stale = true;
    }
}

impl ShmLayerApp for Wallpaper {
    fn set_waker(&mut self, waker: Waker) {
        // The reload thread's lifetime matches this application's.
        self.worker = Some(ReloadWorker::start(
            waker,
            AppliedWallpaper {
                path: self
                    .path
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned()),
                fit: self.fit,
            },
            validate_png,
        ));
    }

    fn update(&mut self) {
        if let Some(update) = self.worker.as_ref().and_then(ReloadWorker::take_update) {
            self.apply(update);
        }
    }

    fn needs_redraw(&self) -> bool {
        self.stale || self.worker.as_ref().is_some_and(ReloadWorker::pending)
    }

    fn render(&mut self, width: u32, height: u32, pixels: &mut [u8]) {
        self.update();
        self.stale = false;
        if let Some(path) = &self.path {
            if let Err(error) = render_png_xrgb8888(path, self.fit, width, height, pixels) {
                eprintln!(
                    "knave-shell: wallpaper {}: {error}; using black",
                    path.display()
                );
                fill_black(pixels);
            }
        } else {
            fill_black(pixels);
        }
    }
}

fn fill_black(pixels: &mut [u8]) {
    for px in pixels.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&[0, 0, 0, 255]);
    }
}

fn render_png_xrgb8888(
    path: &Path,
    fit: ImageFit,
    dst_w: u32,
    dst_h: u32,
    dst: &mut [u8],
) -> Result<(), String> {
    if dst_w == 0 || dst_h == 0 {
        return Ok(());
    }
    let expected = (dst_w as usize)
        .checked_mul(dst_h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or("destination dimensions overflow")?;
    if dst.len() < expected {
        return Err("destination buffer is smaller than surface dimensions".into());
    }

    let mut reader = open_png_reader(path)?;
    let src_w = reader.info().width;
    let src_h = reader.info().height;
    let (color_type, _) = reader.output_color_type();
    let row_bytes = reader
        .output_line_size(src_w)
        .ok_or("image row is too wide")?;

    let geom = SampleGeometry::new(src_w, src_h, dst_w, dst_h, fit);
    if geom.clip {
        fill_black(dst);
    }

    if reader.info().interlaced {
        let size = reader.output_buffer_size().ok_or("image is too large")?;
        let mut frame_buf = vec![0u8; size];
        let frame = reader
            .next_frame(&mut frame_buf)
            .map_err(|e| e.to_string())?;
        let data = &frame_buf[..frame.buffer_size()];
        for dy in 0..dst_h {
            let Some((y0, y1, wy)) = geom.sample_y(dy) else {
                continue;
            };
            let top = &data[y0 * row_bytes..(y0 + 1) * row_bytes];
            let bot = &data[y1 * row_bytes..(y1 + 1) * row_bytes];
            let dst_row =
                &mut dst[dy as usize * dst_w as usize * 4..(dy as usize + 1) * dst_w as usize * 4];
            blend_row(&geom.x_samples, color_type, top, bot, wy, dst_row);
        }
        return Ok(());
    }

    let mut prev_row = vec![0u8; row_bytes];
    let mut cur_row = vec![0u8; row_bytes];
    let mut cur_y: isize = -1;

    for dy in 0..dst_h {
        let Some((y0, y1, wy)) = geom.sample_y(dy) else {
            continue;
        };
        while cur_y < y1 as isize {
            std::mem::swap(&mut prev_row, &mut cur_row);
            let row = reader
                .next_row()
                .map_err(|e| e.to_string())?
                .ok_or("unexpected end of PNG scanlines")?;
            if row.data().len() < row_bytes {
                return Err("truncated PNG scanline".into());
            }
            cur_row.copy_from_slice(&row.data()[..row_bytes]);
            cur_y += 1;
        }
        let top = if y0 == y1 { &cur_row } else { &prev_row };
        let dst_row =
            &mut dst[dy as usize * dst_w as usize * 4..(dy as usize + 1) * dst_w as usize * 4];
        blend_row(&geom.x_samples, color_type, top, &cur_row, wy, dst_row);
    }

    // Drain any trailing scanlines cropped off by Cover fit so truncated IDATs still fail.
    while reader.next_row().map_err(|e| e.to_string())?.is_some() {}
    Ok(())
}

struct SampleGeometry {
    src_h: u32,
    scale_y: f64,
    off_y: f64,
    clip: bool,
    x_samples: Vec<Option<(usize, usize, u32)>>,
}

impl SampleGeometry {
    fn new(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32, fit: ImageFit) -> Self {
        let sw = f64::from(src_w);
        let sh = f64::from(src_h);
        let dw = f64::from(dst_w);
        let dh = f64::from(dst_h);
        let (scale_x, scale_y, off_x, off_y, clip) = match fit {
            ImageFit::Stretch => (dw / sw, dh / sh, 0.0, 0.0, false),
            ImageFit::Contain => {
                let s = (dw / sw).min(dh / sh);
                (s, s, (dw - sw * s) * 0.5, (dh - sh * s) * 0.5, true)
            }
            ImageFit::Cover | _ => {
                let s = (dw / sw).max(dh / sh);
                (s, s, (dw - sw * s) * 0.5, (dh - sh * s) * 0.5, false)
            }
        };
        let drawn_w = sw * scale_x;
        let max_x = src_w as usize - 1;
        let mut x_samples = Vec::with_capacity(dst_w as usize);
        for dx in 0..dst_w {
            let cx = f64::from(dx) + 0.5;
            if clip && (cx < off_x || cx >= off_x + drawn_w) {
                x_samples.push(None);
                continue;
            }
            let sx = ((cx - off_x) / scale_x - 0.5).clamp(0.0, (src_w - 1) as f64);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(max_x);
            let wx = ((sx - x0 as f64) * 256.0).round() as u32;
            x_samples.push(Some((x0, x1, wx)));
        }
        Self {
            src_h,
            scale_y,
            off_y,
            clip,
            x_samples,
        }
    }

    fn sample_y(&self, dy: u32) -> Option<(usize, usize, u32)> {
        let cy = f64::from(dy) + 0.5;
        let drawn_h = f64::from(self.src_h) * self.scale_y;
        if self.clip && (cy < self.off_y || cy >= self.off_y + drawn_h) {
            return None;
        }
        let max_y = self.src_h as usize - 1;
        let sy = ((cy - self.off_y) / self.scale_y - 0.5).clamp(0.0, max_y as f64);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(max_y);
        let wy = ((sy - y0 as f64) * 256.0).round() as u32;
        Some((y0, y1, wy))
    }
}

#[inline]
fn sample_pixel(row: &[u8], x: usize, color: png::ColorType) -> [u32; 3] {
    match color {
        png::ColorType::Rgb => {
            let idx = x * 3;
            [
                u32::from(row[idx]),
                u32::from(row[idx + 1]),
                u32::from(row[idx + 2]),
            ]
        }
        png::ColorType::Rgba => {
            let idx = x * 4;
            let a = u32::from(row[idx + 3]);
            [
                (u32::from(row[idx]) * a + 127) / 255,
                (u32::from(row[idx + 1]) * a + 127) / 255,
                (u32::from(row[idx + 2]) * a + 127) / 255,
            ]
        }
        png::ColorType::Grayscale => {
            let g = u32::from(row[x]);
            [g, g, g]
        }
        png::ColorType::GrayscaleAlpha => {
            let idx = x * 2;
            let a = u32::from(row[idx + 1]);
            let g = (u32::from(row[idx]) * a + 127) / 255;
            [g, g, g]
        }
        png::ColorType::Indexed => [0, 0, 0],
    }
}

fn blend_row(
    x_samples: &[Option<(usize, usize, u32)>],
    color: png::ColorType,
    top_row: &[u8],
    bot_row: &[u8],
    wy: u32,
    dst_row: &mut [u8],
) {
    let inv_wy = 256 - wy;
    for (sample, px) in x_samples.iter().zip(dst_row.as_chunks_mut::<4>().0) {
        let Some(&(x0, x1, wx)) = sample.as_ref() else {
            px.copy_from_slice(&[0, 0, 0, 255]);
            continue;
        };
        let inv_wx = 256 - wx;
        let p00 = sample_pixel(top_row, x0, color);
        let p01 = sample_pixel(top_row, x1, color);
        let p10 = sample_pixel(bot_row, x0, color);
        let p11 = sample_pixel(bot_row, x1, color);

        let w00 = inv_wx * inv_wy;
        let w01 = wx * inv_wy;
        let w10 = inv_wx * wy;
        let w11 = wx * wy;

        let r = ((p00[0] * w00 + p01[0] * w01 + p10[0] * w10 + p11[0] * w11 + 32768) >> 16) as u8;
        let g = ((p00[1] * w00 + p01[1] * w01 + p10[1] * w10 + p11[1] * w11 + 32768) >> 16) as u8;
        let b = ((p00[2] * w00 + p01[2] * w01 + p10[2] * w10 + p11[2] * w11 + 32768) >> 16) as u8;
        // Little-endian Xrgb8888 is [B, G, R, X].
        px.copy_from_slice(&[b, g, r, 255]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_test_png(width: u32, height: u32, color: png::ColorType, data: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, width, height);
            encoder.set_color(color);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(data)
                .unwrap();
        }
        bytes
    }

    #[test]
    fn an_applied_reload_stays_pending_until_rendered() {
        let mut wallpaper = Wallpaper {
            path: None,
            fit: ImageFit::Cover,
            worker: None,
            stale: false,
        };
        assert!(!wallpaper.needs_redraw());
        wallpaper.apply(ReloadUpdate::FitChange {
            fit: ImageFit::Contain,
        });
        assert!(wallpaper.needs_redraw());
        let mut pixels = vec![0; 4 * 4 * 4];
        wallpaper.render(4, 4, &mut pixels);
        assert!(!wallpaper.needs_redraw());
    }

    #[test]
    fn png_validation_accepts_valid_images_and_rejects_bad_input() {
        assert!(validate_png(Path::new("relative.png")).is_err());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wallpaper.png");
        std::fs::write(
            &path,
            encode_test_png(1, 1, png::ColorType::Rgb, &[10, 20, 30]),
        )
        .unwrap();
        assert!(validate_png(&path).is_ok());

        let mut dst = [0u8; 4];
        render_png_xrgb8888(&path, ImageFit::Stretch, 1, 1, &mut dst).unwrap();
        assert_eq!(dst, [30, 20, 10, 255]);

        std::fs::write(&path, b"bad image").unwrap();
        assert!(validate_png(&path).is_err());
    }

    #[test]
    fn streaming_renderer_handles_cover_contain_stretch_and_alpha_in_xrgb8888() {
        let dir = tempfile::tempdir().unwrap();
        // 2x1 RGBA: left red @ full alpha, right green @ ~50% alpha -> premul [0, 128, 0].
        let path = dir.path().join("wide.png");
        let rgba = [200, 0, 0, 255, 0, 255, 0, 128];
        std::fs::write(&path, encode_test_png(2, 1, png::ColorType::Rgba, &rgba)).unwrap();

        // Contain into 2x3 should place the 2x1 image in row 1 and black in rows 0 & 2.
        let mut contain = vec![99u8; 2 * 3 * 4];
        render_png_xrgb8888(&path, ImageFit::Contain, 2, 3, &mut contain).unwrap();
        assert_eq!(&contain[0..4], &[0, 0, 0, 255]);
        assert_eq!(&contain[4..8], &[0, 0, 0, 255]);
        assert_eq!(&contain[8..12], &[0, 0, 200, 255]);
        assert_eq!(&contain[12..16], &[0, 128, 0, 255]);
        assert_eq!(&contain[16..20], &[0, 0, 0, 255]);
        assert_eq!(&contain[20..24], &[0, 0, 0, 255]);

        // Cover into 2x2 crops horizontally around center -> both pixels keep centered colors cleanly.
        let mut cover = vec![0u8; 2 * 2 * 4];
        render_png_xrgb8888(&path, ImageFit::Cover, 2, 2, &mut cover).unwrap();
        assert_ne!(cover, vec![0u8; 2 * 2 * 4]);
        assert!(cover.as_chunks::<4>().0.iter().all(|px| px[3] == 255));

        // Stretch 1x1 into 2x2 replicates across all 4 Xrgb8888 pixels.
        let dot = dir.path().join("dot.png");
        std::fs::write(
            &dot,
            encode_test_png(1, 1, png::ColorType::Rgb, &[10, 20, 30]),
        )
        .unwrap();
        let mut stretched = vec![0u8; 2 * 2 * 4];
        render_png_xrgb8888(&dot, ImageFit::Stretch, 2, 2, &mut stretched).unwrap();
        for px in stretched.as_chunks::<4>().0 {
            assert_eq!(px, &[30, 20, 10, 255]);
        }
    }

    #[test]
    fn shipped_theme_wallpaper_validates_and_streams_without_retaining_pixels() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../share/knave/themes/knave/wallpapers/dark-standard.png");
        let canonical = path.canonicalize().unwrap();
        assert!(validate_png(&canonical).is_ok());

        let mut dst = vec![0u8; 64 * 36 * 4];
        render_png_xrgb8888(&canonical, ImageFit::Cover, 64, 36, &mut dst).unwrap();
        assert!(
            dst.as_chunks::<4>()
                .0
                .iter()
                .any(|px| px[0] != 0 || px[1] != 0 || px[2] != 0)
        );
    }
}
