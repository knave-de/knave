use knave_desktop_api::notifications::NotificationImage;
use knave_desktop_api::quick_settings::{MediaAction, MediaPlayer};
use std::{collections::HashMap, sync::Mutex};
type Artwork = HashMap<String, Option<NotificationImage>>;
static ARTWORK: std::sync::LazyLock<Mutex<Artwork>> = std::sync::LazyLock::new(Mutex::default);
use zbus::{Connection, Proxy, fdo::DBusProxy, zvariant::OwnedValue};

const PREFIX: &str = "org.mpris.MediaPlayer2.";
const PATH: &str = "/org/mpris/MediaPlayer2";
const ROOT: &str = "org.mpris.MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";

async fn connection() -> zbus::Result<Connection> {
    zbus::connection::Builder::session()?
        .method_timeout(std::time::Duration::from_secs(2))
        .build()
        .await
}

async fn player(connection: &Connection, bus_name: String) -> Option<(MediaPlayer, String)> {
    let root = zbus::proxy::Builder::<Proxy<'_>>::new(connection)
        .destination(bus_name.as_str())
        .ok()?
        .path(PATH)
        .ok()?
        .interface(ROOT)
        .ok()?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .ok()?;
    let player = zbus::fdo::PropertiesProxy::builder(connection)
        .destination(bus_name.as_str())
        .ok()?
        .path(PATH)
        .ok()?
        .build()
        .await
        .ok()?;
    let (identity, properties) = tokio::join!(
        root.get_property::<String>("Identity"),
        player.get_all(zbus::names::InterfaceName::from_static_str_unchecked(
            PLAYER
        )),
    );
    let properties = properties.ok()?;
    let metadata = properties
        .get("Metadata")
        .and_then(|value| value.try_clone().ok())
        .and_then(|value| HashMap::<String, OwnedValue>::try_from(value).ok())
        .unwrap_or_default();
    let text = |key| {
        metadata
            .get(key)
            .and_then(|value| <&str>::try_from(value).ok())
            .map(|text| text.chars().take(160).collect::<String>())
            .unwrap_or_default()
    };
    let artist = metadata
        .get("xesam:artist")
        .and_then(|v| v.try_clone().ok())
        .and_then(|v| Vec::<String>::try_from(v).ok())
        .unwrap_or_default()
        .into_iter()
        .take(4)
        .collect::<Vec<_>>()
        .join(", ")
        .chars()
        .take(160)
        .collect();
    let enabled = |key| {
        properties
            .get(key)
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(false)
    };
    let playing = properties
        .get("PlaybackStatus")
        .and_then(|v| <&str>::try_from(v).ok())
        == Some("Playing");
    let artwork = metadata
        .get("mpris:artUrl")
        .and_then(|value| <&str>::try_from(value).ok())
        .filter(|url| url.starts_with("file://") && url.len() <= 4096)
        .unwrap_or_default()
        .to_owned();
    Some((
        MediaPlayer {
            name: identity
                .unwrap_or_else(|_| bus_name[PREFIX.len()..].to_owned())
                .chars()
                .take(80)
                .collect(),
            bus_name,
            title: text("xesam:title"),
            artist,
            artwork: None,
            playing,
            can_play_pause: enabled("CanControl")
                && if playing {
                    enabled("CanPause")
                } else {
                    enabled("CanPlay")
                },
            can_previous: enabled("CanControl") && enabled("CanGoPrevious"),
            can_next: enabled("CanControl") && enabled("CanGoNext"),
        },
        artwork,
    ))
}

pub(super) async fn read() -> zbus::Result<Vec<MediaPlayer>> {
    let connection = connection().await?;
    let bus = DBusProxy::new(&connection).await?;
    let mut names = bus
        .list_names()
        .await?
        .into_iter()
        .filter(|name| name.starts_with(PREFIX))
        .map(|name| name.to_string())
        .collect::<Vec<_>>();
    names.sort();
    let mut players = futures_util::future::join_all(
        names
            .into_iter()
            .take(8)
            .map(|name| player(&connection, name)),
    )
    .await
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    players.sort_by_key(|(player, _)| !player.playing);
    let mut missing = Vec::new();
    {
        let mut cache = ARTWORK.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|url, _| players.iter().any(|(_, current)| current == url));
        for (_, url) in &players {
            if !url.is_empty() && !cache.contains_key(url) && !missing.contains(url) {
                missing.push(url.clone());
            }
        }
    }
    if !missing.is_empty() {
        tokio::task::spawn_blocking(move || {
            let mut cache = ARTWORK.lock().unwrap_or_else(|e| e.into_inner());
            for url in missing {
                let art = crate::notifications::image::read_local_image(&url).and_then(|image| {
                    let rgba = image.thumbnail(36, 36).into_rgba8();
                    NotificationImage::new(rgba.width(), rgba.height(), rgba.into_raw())
                });
                if cache.len() < 8 {
                    cache.insert(url, art);
                }
            }
        })
        .await
        .ok();
    }
    let cache = ARTWORK.lock().unwrap_or_else(|e| e.into_inner());
    Ok(players
        .into_iter()
        .map(|(mut player, url)| {
            player.artwork = cache.get(&url).cloned().flatten();
            player
        })
        .collect())
}

pub(super) async fn control(bus_name: &str, operation: MediaAction) -> Result<(), String> {
    if !bus_name.starts_with(PREFIX) {
        return Err("Invalid media player".into());
    }
    let connection = connection().await.map_err(|e| e.to_string())?;
    let proxy = Proxy::new(&connection, bus_name, PATH, PLAYER)
        .await
        .map_err(|e| e.to_string())?;
    let method = match operation {
        MediaAction::PlayPause => "PlayPause",
        MediaAction::Previous => "Previous",
        MediaAction::Next => "Next",
    };
    proxy
        .call(method, &())
        .await
        .map_err(|e| format!("Media player: {e}"))
}
