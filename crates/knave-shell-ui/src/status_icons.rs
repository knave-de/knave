//! Small bundled status symbols; decode once so bar rebuilds stay allocation-light.
use std::{cell::RefCell, collections::VecDeque, sync::OnceLock};

use knave_ui::{Color, UiImage};

const ICON_PIXELS: u64 = 48 * 48;
const ICON_BYTES: usize = (ICON_PIXELS * 4) as usize;

const WIFI_PNG: &[u8] = include_bytes!("../assets/status-wifi.png");
const VOLUME_PNG: &[u8] = include_bytes!("../assets/status-volume.png");
const BELL_PNG: &[u8] = include_bytes!("../assets/status-bell.png");

fn decode(bytes: &[u8]) -> Option<UiImage> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_limits(png::Limits { bytes: ICON_BYTES });
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    if info.width != 48 || info.height != 48 {
        return None;
    }
    let buffer_size = reader
        .output_buffer_size()
        .filter(|size| *size <= ICON_BYTES)?;
    let mut buffer = vec![0; buffer_size];
    let info = reader.next_frame(&mut buffer).ok()?;
    if info.color_type != png::ColorType::Rgba {
        return None;
    }
    UiImage::from_rgba(
        info.width,
        info.height,
        buffer[..info.buffer_size()].to_vec(),
    )
}

struct Tint {
    source: UiImage,
    color: Color,
    image: UiImage,
}

thread_local! {
    // Keep texture identities stable across clock updates and other bar rebuilds.
    static TINTS: RefCell<VecDeque<Tint>> = const { RefCell::new(VecDeque::new()) };
}

pub(super) fn tint(image: &UiImage, color: Color) -> UiImage {
    TINTS.with_borrow_mut(|cache| {
        if let Some(tint) = cache
            .iter()
            .find(|tint| tint.source.cache_key() == image.cache_key() && tint.color == color)
        {
            return tint.image.clone();
        }
        let tinted = tint_pixels(image, color);
        // Bound user-theme variants even during repeated stylesheet reloads.
        const MAX_TINTS: usize = 16;
        if cache.len() == MAX_TINTS {
            cache.pop_front();
        }
        cache.push_back(Tint {
            source: image.clone(),
            color,
            image: tinted.clone(),
        });
        tinted
    })
}

fn tint_pixels(image: &UiImage, color: Color) -> UiImage {
    let mut pixels = image.pixels().to_vec();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel[0] = color.red;
        pixel[1] = color.green;
        pixel[2] = color.blue;
    }
    UiImage::from_rgba(image.width(), image.height(), pixels).unwrap_or_else(|| image.clone())
}

pub fn wifi() -> Option<UiImage> {
    static IMAGE: OnceLock<Option<UiImage>> = OnceLock::new();
    IMAGE.get_or_init(|| decode(WIFI_PNG)).clone()
}

pub fn volume() -> Option<UiImage> {
    static IMAGE: OnceLock<Option<UiImage>> = OnceLock::new();
    IMAGE.get_or_init(|| decode(VOLUME_PNG)).clone()
}

pub fn bell() -> Option<UiImage> {
    static IMAGE: OnceLock<Option<UiImage>> = OnceLock::new();
    IMAGE.get_or_init(|| decode(BELL_PNG)).clone()
}

macro_rules! symbol {
    ($name:ident, $file:literal) => {
        fn $name() -> Option<UiImage> {
            static IMAGE: OnceLock<Option<UiImage>> = OnceLock::new();
            IMAGE
                .get_or_init(|| decode(include_bytes!(concat!("../assets/status-", $file, ".png"))))
                .clone()
        }
    };
}
symbol!(ethernet, "ethernet");
symbol!(offline, "offline");
symbol!(network_unknown, "network-unknown");
symbol!(low, "low");
symbol!(silent, "silent");
symbol!(muted, "muted");
symbol!(audio_unknown, "audio-unknown");

/// Compact Quick Settings projection; `Copy` keeps bar rebuilds allocation-free.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct SystemStatus {
    pub(super) open: bool,
    network: NetworkIcon,
    audio: AudioIcon,
    battery_percent: Option<u8>,
    battery_charging: bool,
    bluetooth_enabled: Option<bool>,
    mic_percent: Option<u8>,
    mic_muted: bool,
    brightness_percent: Option<u8>,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum NetworkIcon {
    #[default]
    Unknown,
    Ethernet,
    Wifi,
    Offline,
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum AudioIcon {
    #[default]
    Unknown,
    Muted,
    Silent,
    Low,
    High,
}

impl From<&knave_desktop_api::quick_settings::QuickSettingsSnapshot> for SystemStatus {
    fn from(snapshot: &knave_desktop_api::quick_settings::QuickSettingsSnapshot) -> Self {
        Self {
            open: snapshot.open,
            network: match &snapshot.network {
                None => NetworkIcon::Unknown,
                Some(n) if n.ethernet.is_some() => NetworkIcon::Ethernet,
                Some(n) if n.wireless.is_some() => NetworkIcon::Wifi,
                Some(_) => NetworkIcon::Offline,
            },
            audio: match snapshot.output {
                None => AudioIcon::Unknown,
                Some(v) if v.muted => AudioIcon::Muted,
                Some(v) => match v.percent {
                    0 => AudioIcon::Silent,
                    1..=49 => AudioIcon::Low,
                    _ => AudioIcon::High,
                },
            },
            battery_percent: snapshot.battery.as_ref().map(|b| b.percent.min(100)),
            battery_charging: snapshot
                .battery
                .as_ref()
                .is_some_and(|b| b.status.eq_ignore_ascii_case("charging")),
            bluetooth_enabled: snapshot.bluetooth,
            mic_percent: snapshot.input.map(|v| v.percent.min(100)),
            mic_muted: snapshot.input.is_some_and(|v| v.muted),
            brightness_percent: snapshot.brightness.map(|b| b.min(100)),
        }
    }
}
impl SystemStatus {
    pub(super) fn network(self) -> Option<UiImage> {
        match self.network {
            NetworkIcon::Unknown => network_unknown(),
            NetworkIcon::Ethernet => ethernet(),
            NetworkIcon::Wifi => wifi(),
            NetworkIcon::Offline => offline(),
        }
    }
    pub(super) fn audio(self) -> Option<UiImage> {
        match self.audio {
            AudioIcon::Unknown => audio_unknown(),
            AudioIcon::Muted => muted(),
            AudioIcon::Silent => silent(),
            AudioIcon::Low => low(),
            AudioIcon::High => volume(),
        }
    }
    // ASCII labels always have glyphs in the bundled UI font.
    pub(super) fn battery_label(self) -> String {
        match self.battery_percent {
            Some(p) if self.battery_charging => format!("BAT {p}%+"),
            Some(p) => format!("BAT {p}%"),
            None => "BAT --".into(),
        }
    }
    pub(super) fn bluetooth_label(self) -> &'static str {
        match self.bluetooth_enabled {
            Some(true) => "BT On",
            Some(false) => "BT Off",
            None => "BT --",
        }
    }
    pub(super) fn microphone_label(self) -> String {
        match self.mic_percent {
            Some(_) if self.mic_muted => "MIC Muted".into(),
            Some(p) => format!("MIC {p}%"),
            None => "MIC --".into(),
        }
    }
    pub(super) fn brightness_label(self) -> String {
        match self.brightness_percent {
            Some(p) => format!("BRI {p}%"),
            None => "BRI --".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_links_and_mute_take_precedence() {
        use knave_desktop_api::quick_settings::*;
        let mut state = QuickSettingsSnapshot::default();
        assert_eq!(SystemStatus::from(&state), SystemStatus::default());
        state.network = Some(Network {
            wifi: true,
            ..Default::default()
        });
        state.output = Some(Volume {
            percent: 0,
            muted: false,
        });
        let status = SystemStatus::from(&state);
        assert_eq!(
            (status.network, status.audio),
            (NetworkIcon::Offline, AudioIcon::Silent)
        );
        state.network.as_mut().unwrap().wireless = Some("test".into());
        state.output.as_mut().unwrap().percent = 30;
        let status = SystemStatus::from(&state);
        assert_eq!(
            (status.network, status.audio),
            (NetworkIcon::Wifi, AudioIcon::Low)
        );
        state.network.as_mut().unwrap().ethernet = Some("eth0".into());
        state.output.as_mut().unwrap().muted = true;
        let status = SystemStatus::from(&state);
        assert_eq!(
            (status.network, status.audio),
            (NetworkIcon::Ethernet, AudioIcon::Muted)
        );
    }

    #[test]
    fn battery_bluetooth_microphone_and_brightness_labels() {
        use knave_desktop_api::quick_settings::*;
        let mut state = QuickSettingsSnapshot::default();
        let status = SystemStatus::from(&state);
        assert_eq!(status.battery_label(), "BAT --");
        assert_eq!(status.bluetooth_label(), "BT --");
        assert_eq!(status.microphone_label(), "MIC --");
        assert_eq!(status.brightness_label(), "BRI --");
        state.battery = Some(Battery {
            name: "BAT0".into(),
            percent: 140,
            status: "Charging".into(),
            driver_limit: None,
            configured_limit: None,
            charge_limit: None,
        });
        state.bluetooth = Some(false);
        state.input = Some(Volume {
            percent: 35,
            muted: false,
        });
        state.brightness = Some(60);
        let status = SystemStatus::from(&state);
        assert_eq!(status.battery_label(), "BAT 100%+");
        assert_eq!(status.bluetooth_label(), "BT Off");
        assert_eq!(status.microphone_label(), "MIC 35%");
        assert_eq!(status.brightness_label(), "BRI 60%");
        state.battery.as_mut().unwrap().status = "Discharging".into();
        state.battery.as_mut().unwrap().percent = 42;
        state.input.as_mut().unwrap().muted = true;
        state.bluetooth = Some(true);
        let status = SystemStatus::from(&state);
        assert_eq!(status.battery_label(), "BAT 42%");
        assert_eq!(status.bluetooth_label(), "BT On");
        assert_eq!(status.microphone_label(), "MIC Muted");
    }

    #[test]
    fn status_icons_decode_once_at_bounded_resolution() {
        for image in [
            wifi(),
            volume(),
            bell(),
            ethernet(),
            offline(),
            network_unknown(),
            low(),
            silent(),
            muted(),
            audio_unknown(),
        ] {
            let image = image.expect("bundled icon decodes");
            assert_eq!((image.width(), image.height()), (48, 48));
            assert_eq!(image.pixels().len(), ICON_BYTES);
        }
        assert_eq!(wifi().unwrap().cache_key(), wifi().unwrap().cache_key());
    }

    #[test]
    fn repeated_tints_reuse_the_renderer_cache_key() {
        let icon = wifi().unwrap();
        let first = tint(&icon, Color::TEXT);
        let accent = tint(&icon, Color::ACCENT);
        assert_eq!(first.cache_key(), tint(&icon, Color::TEXT).cache_key());
        assert_ne!(first.cache_key(), accent.cache_key());
    }
}
