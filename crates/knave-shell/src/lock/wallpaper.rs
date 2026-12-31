//! Bounded PNG wallpaper loader with fast box blur for the lock screen backdrop.

use std::{fs::File, io::BufReader, path::Path};

use knave_ui::UiImage;

const MAX_PNG_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PNG_SIDE: u32 = 16384;
const MAX_PNG_PIXELS: u64 = 16 * 1024 * 1024;
const BLUR_MAX_DIM: u32 = 640;

pub fn load_backdrop(path: &Path, blur_radius: u32) -> Option<UiImage> {
    let (mut rgba, mut width, mut height) = decode_png_rgba(path)?;
    if blur_radius > 0 {
        (rgba, width, height) = downscale_if_large(&rgba, width, height, BLUR_MAX_DIM);
        let scaled_radius = ((blur_radius as f32) * (width as f32 / 1280.0))
            .round()
            .max(1.0) as u32;
        box_blur_rgba(&mut rgba, width, height, scaled_radius.min(32));
        box_blur_rgba(&mut rgba, width, height, scaled_radius.min(32));
    }
    UiImage::from_rgba(width, height, rgba)
}

fn decode_png_rgba(path: &Path) -> Option<(Vec<u8>, u32, u32)> {
    if !path.is_absolute() || !path.is_file() {
        return None;
    }
    let file = File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if metadata.len() > MAX_PNG_BYTES {
        return None;
    }
    let mut decoder = png::Decoder::new_with_limits(
        BufReader::new(file),
        png::Limits {
            bytes: 128 * 1024 * 1024,
        },
    );
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let width = reader.info().width;
    let height = reader.info().height;
    if width == 0
        || height == 0
        || width > MAX_PNG_SIDE
        || height > MAX_PNG_SIDE
        || u64::from(width) * u64::from(height) > MAX_PNG_PIXELS
    {
        return None;
    }
    let (color_type, bit_depth) = reader.output_color_type();
    if bit_depth != png::BitDepth::Eight {
        return None;
    }
    let mut raw = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut raw).ok()?;
    let bytes = &raw[..info.buffer_size()];
    let pixel_count = (width as usize) * (height as usize);
    let mut rgba = vec![255u8; pixel_count * 4];
    match color_type {
        png::ColorType::Rgba => {
            rgba.copy_from_slice(&bytes[..pixel_count * 4]);
        }
        png::ColorType::Rgb => {
            for (dst, src) in rgba
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(bytes.as_chunks::<3>().0)
            {
                dst[0] = src[0];
                dst[1] = src[1];
                dst[2] = src[2];
                dst[3] = 255;
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for (dst, src) in rgba
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(bytes.as_chunks::<2>().0)
            {
                dst[0] = src[0];
                dst[1] = src[0];
                dst[2] = src[0];
                dst[3] = src[1];
            }
        }
        png::ColorType::Grayscale => {
            for (dst, &v) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(bytes) {
                dst[0] = v;
                dst[1] = v;
                dst[2] = v;
                dst[3] = 255;
            }
        }
        _ => return None,
    }
    Some((rgba, width, height))
}

fn downscale_if_large(src: &[u8], w: u32, h: u32, max_dim: u32) -> (Vec<u8>, u32, u32) {
    let largest = w.max(h);
    if largest <= max_dim {
        return (src.to_vec(), w, h);
    }
    let scale = max_dim as f32 / largest as f32;
    let dw = (w as f32 * scale).round().max(1.0) as u32;
    let dh = (h as f32 * scale).round().max(1.0) as u32;
    let mut dst = vec![0u8; (dw as usize) * (dh as usize) * 4];
    for y in 0..dh {
        let sy = ((y as usize) * (h as usize)) / (dh as usize);
        for x in 0..dw {
            let sx = ((x as usize) * (w as usize)) / (dw as usize);
            let si = (sy * w as usize + sx) * 4;
            let di = (y as usize * dw as usize + x as usize) * 4;
            dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }
    (dst, dw, dh)
}

fn box_blur_rgba(buf: &mut [u8], w: u32, h: u32, radius: u32) {
    let r = radius as usize;
    let wu = w as usize;
    let hu = h as usize;
    if r == 0 || wu == 0 || hu == 0 {
        return;
    }
    let mut temp = vec![0u8; buf.len()];
    // Horizontal sliding-window pass: O(W*H) independent of radius.
    for y in 0..hu {
        let row = y * wu;
        let mut sum = [0u32; 4];
        let mut count = 0u32;
        let init_end = r.min(wu - 1);
        for sx in 0..=init_end {
            let i = (row + sx) * 4;
            for c in 0..4 {
                sum[c] += buf[i + c] as u32;
            }
            count += 1;
        }
        for x in 0..wu {
            let di = (row + x) * 4;
            for c in 0..4 {
                temp[di + c] = (sum[c] / count) as u8;
            }
            if x >= r {
                let ri = (row + x - r) * 4;
                for c in 0..4 {
                    sum[c] -= buf[ri + c] as u32;
                }
                count -= 1;
            }
            let add_x = x + r + 1;
            if add_x < wu {
                let ai = (row + add_x) * 4;
                for c in 0..4 {
                    sum[c] += buf[ai + c] as u32;
                }
                count += 1;
            }
        }
    }
    // Vertical sliding-window pass: O(W*H) independent of radius.
    for x in 0..wu {
        let mut sum = [0u32; 4];
        let mut count = 0u32;
        let init_end = r.min(hu - 1);
        for sy in 0..=init_end {
            let i = (sy * wu + x) * 4;
            for c in 0..4 {
                sum[c] += temp[i + c] as u32;
            }
            count += 1;
        }
        for y in 0..hu {
            let di = (y * wu + x) * 4;
            for c in 0..4 {
                buf[di + c] = (sum[c] / count) as u8;
            }
            if y >= r {
                let ri = ((y - r) * wu + x) * 4;
                for c in 0..4 {
                    sum[c] -= temp[ri + c] as u32;
                }
                count -= 1;
            }
            let add_y = y + r + 1;
            if add_y < hu {
                let ai = (add_y * wu + x) * 4;
                for c in 0..4 {
                    sum[c] += temp[ai + c] as u32;
                }
                count += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::box_blur_rgba;

    fn naive_box_blur_rgba(buf: &mut [u8], w: u32, h: u32, radius: u32) {
        let r = radius as i32;
        let wu = w as usize;
        let hu = h as usize;
        let mut temp = vec![0u8; buf.len()];
        for y in 0..hu {
            for x in 0..wu {
                let mut sum = [0u32; 4];
                let mut count = 0u32;
                let x0 = (x as i32 - r).max(0) as usize;
                let x1 = (x as i32 + r).min(wu as i32 - 1) as usize;
                for sx in x0..=x1 {
                    let i = (y * wu + sx) * 4;
                    for c in 0..4 {
                        sum[c] += buf[i + c] as u32;
                    }
                    count += 1;
                }
                let di = (y * wu + x) * 4;
                for c in 0..4 {
                    temp[di + c] = (sum[c] / count) as u8;
                }
            }
        }
        for y in 0..hu {
            let y0 = (y as i32 - r).max(0) as usize;
            let y1 = (y as i32 + r).min(hu as i32 - 1) as usize;
            for x in 0..wu {
                let mut sum = [0u32; 4];
                let mut count = 0u32;
                for sy in y0..=y1 {
                    let i = (sy * wu + x) * 4;
                    for c in 0..4 {
                        sum[c] += temp[i + c] as u32;
                    }
                    count += 1;
                }
                let di = (y * wu + x) * 4;
                for c in 0..4 {
                    buf[di + c] = (sum[c] / count) as u8;
                }
            }
        }
    }

    #[test]
    fn sliding_window_box_blur_matches_naive_pixels() {
        for (w, h, radius) in [
            (1, 1, 0),
            (5, 3, 10),
            (37, 23, 0),
            (37, 23, 1),
            (37, 23, 8),
            (37, 23, 24),
        ] {
            let seed: Vec<u8> = (0..(w * h * 4) as usize)
                .map(|i| ((i * 73 + 19) % 256) as u8)
                .collect();
            let mut fast = seed.clone();
            let mut slow = seed;
            box_blur_rgba(&mut fast, w, h, radius);
            naive_box_blur_rgba(&mut slow, w, h, radius);
            assert_eq!(fast, slow, "mismatch for {w}x{h} radius={radius}");
        }
    }
}
