use knave_ui::{Color, UiImage};
use std::sync::{Mutex, OnceLock};
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Icon {
    Airplane,
    Scan,
    Read,
    Clear,
    Quiet,
    Bell,
    ChevronDown,
    ChevronRight,
    Send,
    Previous,
    Next,
    Pause,
    Play,
    Moon,
    Power,
    Close,
    Network,
    Secured,
    Bluetooth,
    Speaker,
    Microphone,
    Brightness,
    Battery,
}

fn raster_icon(icon: Icon, color: Color, battery_percent: Option<u8>, charging: bool) -> UiImage {
    const SIZE: usize = 24;
    let mut pixels = vec![0; SIZE * SIZE * 4];
    let mut segments: Vec<([f32; 2], [f32; 2])> = Vec::new();
    let mut add_path = |points: &[[f32; 2]]| {
        segments.extend(points.windows(2).map(|w| (w[0], w[1])));
    };
    match icon {
        Icon::Airplane => add_path(&[
            [2., 14.],
            [10., 9.],
            [10., 4.],
            [12., 2.],
            [14., 4.],
            [14., 9.],
            [22., 14.],
            [22., 16.],
            [14., 14.],
            [14., 18.],
            [17., 21.],
            [7., 21.],
            [10., 18.],
            [10., 14.],
            [2., 16.],
            [2., 14.],
        ]),
        Icon::Scan => {
            let arc: Vec<_> = (0..=24)
                .map(|i| {
                    let angle = (30. + i as f32 * 12.).to_radians();
                    [12. + 8. * angle.cos(), 12. + 8. * angle.sin()]
                })
                .collect();
            add_path(&arc);
            add_path(&[[20., 3.], [20., 9.], [14., 9.]]);
        }
        Icon::Clear => {
            add_path(&[[3., 6.], [21., 6.]]);
            add_path(&[[6., 6.], [7., 21.], [17., 21.], [18., 6.]]);
            add_path(&[[9., 6.], [9., 3.], [15., 3.], [15., 6.]]);
            for x in [10., 14.] {
                add_path(&[[x, 10.], [x, 17.]]);
            }
        }
        Icon::Read => {
            add_path(&[[2., 12.], [7., 17.], [18., 6.]]);
            add_path(&[[11., 16.], [13., 18.], [22., 9.]]);
        }
        Icon::Bell | Icon::Quiet => {
            add_path(&[
                [5., 14.],
                [5., 9.],
                [6., 6.],
                [9., 3.],
                [15., 3.],
                [18., 6.],
                [19., 9.],
                [19., 14.],
                [21., 17.],
                [3., 17.],
                [5., 14.],
            ]);
            add_path(&[[10., 20.], [14., 20.]]);
            if icon == Icon::Quiet {
                add_path(&[[2., 2.], [22., 22.]]);
            }
        }
        Icon::ChevronDown => add_path(&[[6., 9.], [12., 15.], [18., 9.]]),
        Icon::ChevronRight => add_path(&[[9., 6.], [15., 12.], [9., 18.]]),
        Icon::Send => {
            add_path(&[[21., 3.], [14., 21.], [11., 13.], [3., 10.], [21., 3.]]);
            segments.push(([21., 3.], [11., 13.]));
        }
        Icon::Play => add_path(&[[6., 4.], [19., 12.], [6., 20.], [6., 4.]]),
        Icon::Pause => {
            for x in [8., 16.] {
                add_path(&[[x, 5.], [x, 19.]]);
            }
        }
        Icon::Previous | Icon::Next => {
            let (a, b) = if icon == Icon::Next {
                (5., 19.)
            } else {
                (19., 5.)
            };
            add_path(&[[a, 5.], [b, 12.], [a, 19.], [a, 5.]]);
            add_path(&[[b, 5.], [b, 19.]]);
        }
        Icon::Moon => add_path(&[
            [9., 3.],
            [5., 6.],
            [3., 11.],
            [4., 16.],
            [8., 20.],
            [13., 21.],
            [18., 19.],
            [21., 15.],
            [16., 15.],
            [12., 13.],
            [9., 9.],
            [9., 3.],
        ]),
        Icon::Power => {
            let arc: Vec<_> = (0..=28)
                .map(|i| {
                    let a = (-45.0 + (270.0 * i as f32 / 28.0)).to_radians();
                    [12.0 + 8.5 * a.cos(), 12.0 + 8.5 * a.sin()]
                })
                .collect();
            add_path(&arc);
            segments.push(([12.0, 3.0], [12.0, 12.0]));
        }
        Icon::Close => {
            segments.push(([6.0, 6.0], [18.0, 18.0]));
            segments.push(([18.0, 6.0], [6.0, 18.0]));
        }
        Icon::Network => {
            add_path(&[
                [4.0, 9.0],
                [7.0, 6.5],
                [10.0, 5.0],
                [12.0, 4.5],
                [14.0, 5.0],
                [17.0, 6.5],
                [20.0, 9.0],
            ]);
            add_path(&[
                [7.0, 12.0],
                [9.0, 10.5],
                [12.0, 9.5],
                [15.0, 10.5],
                [17.0, 12.0],
            ]);
            add_path(&[[10.0, 15.0], [12.0, 14.0], [14.0, 15.0]]);
            segments.push(([12.0, 18.0], [12.0, 18.2]));
        }
        Icon::Secured => {
            add_path(&[
                [6.0, 10.0],
                [18.0, 10.0],
                [18.0, 20.0],
                [6.0, 20.0],
                [6.0, 10.0],
            ]);
            add_path(&[
                [8.0, 10.0],
                [8.0, 7.0],
                [9.5, 4.5],
                [12.0, 4.0],
                [14.5, 4.5],
                [16.0, 7.0],
                [16.0, 10.0],
            ]);
            segments.push(([12.0, 14.5], [12.0, 16.5]));
        }
        Icon::Bluetooth => {
            add_path(&[
                [7.0, 7.0],
                [17.0, 17.0],
                [12.0, 22.0],
                [12.0, 2.0],
                [17.0, 7.0],
                [7.0, 17.0],
            ]);
        }
        Icon::Speaker => {
            add_path(&[
                [4.0, 9.0],
                [8.0, 9.0],
                [13.0, 5.0],
                [13.0, 19.0],
                [8.0, 15.0],
                [4.0, 15.0],
                [4.0, 9.0],
            ]);
            add_path(&[[16.0, 9.0], [18.0, 12.0], [16.0, 15.0]]);
            add_path(&[[18.0, 6.0], [21.0, 12.0], [18.0, 18.0]]);
        }
        Icon::Microphone => {
            add_path(&[
                [9.0, 6.0],
                [9.0, 5.0],
                [10.0, 4.0],
                [14.0, 4.0],
                [15.0, 5.0],
                [15.0, 12.0],
                [14.0, 14.0],
                [10.0, 14.0],
                [9.0, 12.0],
                [9.0, 6.0],
            ]);
            add_path(&[
                [6.0, 10.0],
                [6.0, 14.0],
                [8.0, 17.0],
                [12.0, 19.0],
                [16.0, 17.0],
                [18.0, 14.0],
                [18.0, 10.0],
            ]);
            add_path(&[[12.0, 19.0], [12.0, 22.0], [9.0, 22.0]]);
        }
        Icon::Brightness => {
            add_path(&[[12.0, 4.0], [12.0, 6.0]]);
            add_path(&[[12.0, 18.0], [12.0, 20.0]]);
            add_path(&[[4.0, 12.0], [6.0, 12.0]]);
            add_path(&[[18.0, 12.0], [20.0, 12.0]]);
            add_path(&[[6.3, 6.3], [7.8, 7.8]]);
            add_path(&[[16.2, 16.2], [17.7, 17.7]]);
            add_path(&[[17.7, 6.3], [16.2, 7.8]]);
            add_path(&[[7.8, 16.2], [6.3, 17.7]]);
            for i in 0..32 {
                let a = std::f32::consts::TAU * i as f32 / 32.0;
                segments.push((
                    [12.0 + 4.0 * a.cos(), 12.0 + 4.0 * a.sin()],
                    [12.0 + 4.0 * (a + 0.2).cos(), 12.0 + 4.0 * (a + 0.2).sin()],
                ));
            }
        }
        Icon::Battery => {
            add_path(&[
                [4.0, 7.0],
                [18.0, 7.0],
                [18.0, 9.0],
                [20.0, 9.0],
                [20.0, 15.0],
                [18.0, 15.0],
                [18.0, 17.0],
                [4.0, 17.0],
                [4.0, 7.0],
            ]);
        }
    }
    const SAMPLES: usize = 4;
    let bolt = [
        [13.0, 8.5],
        [10.5, 12.0],
        [12.5, 12.0],
        [11.0, 15.5],
        [15.0, 11.0],
        [13.0, 11.0],
        [14.0, 8.5],
    ];
    let bolt_segments: Vec<_> = if icon == Icon::Battery && charging {
        bolt.windows(2).map(|w| (w[0], w[1])).collect()
    } else {
        Vec::new()
    };
    for y in 0..SIZE {
        for x in 0..SIZE {
            let mut coverage = 0u16;
            let mut fill = 0u16;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let point = [
                        x as f32 + (sx as f32 + 0.5) / SAMPLES as f32,
                        y as f32 + (sy as f32 + 0.5) / SAMPLES as f32,
                    ];
                    let in_battery_fill = icon == Icon::Battery
                        && battery_percent.is_some_and(|percent| {
                            point[0] >= 5.5
                                && point[0] <= 5.5 + battery_fill_width(percent)
                                && point[1] >= 8.5
                                && point[1] <= 15.5
                        });
                    let bolt_pixel = bolt_segments
                        .iter()
                        .any(|(a, b)| distance(point, *a, *b) <= 0.8);
                    fill += u16::from(in_battery_fill && !bolt_pixel);
                    coverage += u16::from(
                        segments.iter().any(|(a, b)| distance(point, *a, *b) <= 0.8)
                            || (bolt_pixel && !in_battery_fill),
                    );
                }
            }
            let coverage = coverage as f32 / (SAMPLES * SAMPLES) as f32;
            let fill = fill as f32 / (SAMPLES * SAMPLES) as f32;
            let alpha = (coverage + fill).min(1.0);
            if alpha > 0.0 {
                let i = (y * SIZE + x) * 4;
                pixels[i..i + 4].copy_from_slice(&[
                    color.red,
                    color.green,
                    color.blue,
                    (color.alpha as f32 * alpha).round() as u8,
                ]);
            }
        }
    }
    UiImage::from_rgba(SIZE as u32, SIZE as u32, pixels).expect("icon dimensions are valid")
}

pub(crate) fn battery_fill_width(percent: u8) -> f32 {
    11.0 * f32::from(percent.min(100)) / 100.0
}

fn is_charging(status: &str) -> bool {
    status.eq_ignore_ascii_case("charging")
}

fn color_key(color: Color) -> [u8; 4] {
    [color.red, color.green, color.blue, color.alpha]
}

pub(crate) fn icon_image(icon: Icon, color: Color) -> UiImage {
    type IconCache = Mutex<std::collections::HashMap<([u8; 4], usize), UiImage>>;
    static CACHE: OnceLock<IconCache> = OnceLock::new();
    let key = (color_key(color), icon as usize);
    let mut cache = CACHE
        .get_or_init(|| Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !cache.contains_key(&key) && cache.len() >= 128 {
        cache.clear();
    }
    cache
        .entry(key)
        .or_insert_with(|| raster_icon(icon, color, None, false))
        .clone()
}

type BatteryIconCache = Mutex<std::collections::HashMap<(u8, bool, [u8; 4]), UiImage>>;

pub(crate) fn battery_image(percent: u8, status: &str, color: Color) -> UiImage {
    // Bound cached raster memory across user-theme color changes.
    static CACHE: OnceLock<BatteryIconCache> = OnceLock::new();
    let key = (percent.min(100), is_charging(status), color_key(color));
    let mut cache = CACHE
        .get_or_init(|| Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !cache.contains_key(&key) && cache.len() >= 256 {
        cache.clear();
    }
    cache
        .entry(key)
        .or_insert_with(|| raster_icon(Icon::Battery, color, Some(key.0), key.1))
        .clone()
}

fn distance(point: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let delta = [b[0] - a[0], b[1] - a[1]];
    let length = delta[0] * delta[0] + delta[1] * delta[1];
    let t = if length == 0.0 {
        0.0
    } else {
        (((point[0] - a[0]) * delta[0] + (point[1] - a[1]) * delta[1]) / length).clamp(0.0, 1.0)
    };
    let dx = point[0] - (a[0] + t * delta[0]);
    let dy = point[1] - (a[1] + t * delta[1]);
    (dx * dx + dy * dy).sqrt()
}
