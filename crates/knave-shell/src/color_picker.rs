//! Internal `knave --internal shell color-picker` entry point.

use std::{
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};

use knave_portal_api::{ColorPickerReply, ColorPickerRequest, MAX_REQUEST};
use knave_wayland::color_picker::ColorPickerFrame;

const WL_SHM_FORMAT_XBGR8888: u32 = 0x3432_4258;
const WL_SHM_FORMAT_ABGR8888: u32 = 0x3432_4241;

fn needs_rb_swap(format_raw: u32) -> bool {
    matches!(format_raw, WL_SHM_FORMAT_XBGR8888 | WL_SHM_FORMAT_ABGR8888)
}

fn read_frame(request: &ColorPickerRequest) -> Result<ColorPickerFrame, String> {
    let expected_bytes = (request.stride as usize)
        .checked_mul(request.height as usize)
        .ok_or("color picker frame size overflow")?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&request.frame_path)
        .map_err(|error| format!("could not open color picker frame: {error}"))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("could not inspect color picker frame: {error}"))?;
    if !metadata.file_type().is_file() {
        return Err("color picker frame path is not a regular file".into());
    }
    let euid = unsafe { libc::geteuid() };
    if metadata.uid() != euid {
        return Err("color picker frame file is not owned by the current user".into());
    }
    if metadata.len() < expected_bytes as u64 {
        return Err("color picker frame file is truncated".into());
    }

    let mut raw = Vec::with_capacity(expected_bytes);
    file.take(expected_bytes as u64)
        .read_to_end(&mut raw)
        .map_err(|error| format!("could not read color picker frame: {error}"))?;
    if raw.len() < expected_bytes {
        return Err("color picker frame read was incomplete".into());
    }

    Ok(decode_rgba(
        &raw,
        request.width,
        request.height,
        request.stride,
        request.format_raw,
    ))
}

fn decode_rgba(
    data: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    format_raw: u32,
) -> ColorPickerFrame {
    let swap_rb = needs_rb_swap(format_raw);
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        let row_start = y as usize * stride as usize;
        for x in 0..width {
            let offset = row_start + x as usize * 4;
            let first = data[offset];
            let g = data[offset + 1];
            let third = data[offset + 2];
            let (r, b) = if swap_rb {
                (first, third)
            } else {
                (third, first)
            };
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }
    ColorPickerFrame {
        rgba,
        width,
        height,
    }
}

pub fn run() -> Result<(), String> {
    let mut bytes = Vec::new();
    io::stdin()
        .take(MAX_REQUEST as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > MAX_REQUEST {
        return Err("color picker request exceeds budget".into());
    }
    let request: ColorPickerRequest =
        serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    request.validate()?;

    let frame = read_frame(&request)?;
    let chosen = knave_wayland::color_picker::run(frame).map_err(|error| error.to_string())?;
    let reply = ColorPickerReply {
        request_id: request.request_id,
        color: chosen.map(|[r, g, b]| {
            [
                f64::from(r) / 255.0,
                f64::from(g) / 255.0,
                f64::from(b) / 255.0,
            ]
        }),
    };
    let json = serde_json::to_string(&reply).map_err(|error| error.to_string())?;
    println!("{json}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_rgba_respects_bgrx_and_rgbx_formats() {
        // xrgb8888 (BGRx in memory): B=0x10, G=0x20, R=0x30
        let bgrx = [0x10, 0x20, 0x30, 0xFF];
        let frame = decode_rgba(&bgrx, 1, 1, 4, 1);
        assert_eq!(frame.rgba, vec![0x30, 0x20, 0x10, 0xFF]);

        // xbgr8888 (RGBx in memory): R=0x30, G=0x20, B=0x10
        let rgbx = [0x30, 0x20, 0x10, 0xFF];
        let frame = decode_rgba(&rgbx, 1, 1, 4, WL_SHM_FORMAT_XBGR8888);
        assert_eq!(frame.rgba, vec![0x30, 0x20, 0x10, 0xFF]);
    }
}
