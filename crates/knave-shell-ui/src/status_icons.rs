//! Small bundled status symbols; decode once so bar rebuilds stay allocation-light.
use std::sync::OnceLock;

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

pub(super) fn tint(image: &UiImage, color: Color) -> UiImage {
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

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct SystemStatus(NetworkIcon, AudioIcon);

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
        Self(
            match &snapshot.network {
                None => NetworkIcon::Unknown,
                Some(n) if n.ethernet.is_some() => NetworkIcon::Ethernet,
                Some(n) if n.wireless.is_some() => NetworkIcon::Wifi,
                Some(_) => NetworkIcon::Offline,
            },
            match snapshot.output {
                None => AudioIcon::Unknown,
                Some(v) if v.muted => AudioIcon::Muted,
                Some(v) => match v.percent {
                    0 => AudioIcon::Silent,
                    1..=49 => AudioIcon::Low,
                    _ => AudioIcon::High,
                },
            },
        )
    }
}
impl SystemStatus {
    pub(super) fn network(self) -> Option<UiImage> {
        match self.0 {
            NetworkIcon::Unknown => network_unknown(),
            NetworkIcon::Ethernet => ethernet(),
            NetworkIcon::Wifi => wifi(),
            NetworkIcon::Offline => offline(),
        }
    }
    pub(super) fn audio(self) -> Option<UiImage> {
        match self.1 {
            AudioIcon::Unknown => audio_unknown(),
            AudioIcon::Muted => muted(),
            AudioIcon::Silent => silent(),
            AudioIcon::Low => low(),
            AudioIcon::High => volume(),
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
        assert_eq!(
            SystemStatus::from(&state),
            SystemStatus(NetworkIcon::Offline, AudioIcon::Silent)
        );
        state.network.as_mut().unwrap().wireless = Some("test".into());
        state.output.as_mut().unwrap().percent = 30;
        assert_eq!(
            SystemStatus::from(&state),
            SystemStatus(NetworkIcon::Wifi, AudioIcon::Low)
        );
        state.network.as_mut().unwrap().ethernet = Some("eth0".into());
        state.output.as_mut().unwrap().muted = true;
        assert_eq!(
            SystemStatus::from(&state),
            SystemStatus(NetworkIcon::Ethernet, AudioIcon::Muted)
        );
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
}
