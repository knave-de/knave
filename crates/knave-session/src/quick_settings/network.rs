use knave_desktop_api::quick_settings::{Network, NetworkConnection};
use std::collections::HashMap;
use zbus::{
    Connection, Proxy,
    zvariant::{OwnedObjectPath, OwnedValue},
};

pub(super) const NAME: &str = "org.freedesktop.NetworkManager";
const ROOT: &str = "/org/freedesktop/NetworkManager";
type Settings = HashMap<String, HashMap<String, OwnedValue>>;

async fn manager(connection: &Connection) -> zbus::Result<Proxy<'_>> {
    Proxy::new(connection, NAME, ROOT, NAME).await
}

async fn saved(connection: &Connection) -> zbus::Result<Vec<(OwnedObjectPath, NetworkConnection)>> {
    let settings = Proxy::new(
        connection,
        NAME,
        "/org/freedesktop/NetworkManager/Settings",
        "org.freedesktop.NetworkManager.Settings",
    )
    .await?;
    let paths: Vec<OwnedObjectPath> = settings.call("ListConnections", &()).await?;
    let mut result = Vec::new();
    for path in paths.into_iter().take(128) {
        let proxy = Proxy::new(
            connection,
            NAME,
            path.clone(),
            "org.freedesktop.NetworkManager.Settings.Connection",
        )
        .await?;
        let Ok(settings) = proxy.call::<_, _, Settings>("GetSettings", &()).await else {
            continue;
        };
        let Some(properties) = settings.get("connection") else {
            continue;
        };
        let get = |key| {
            properties
                .get(key)
                .and_then(|value| <&str>::try_from(value).ok())
        };
        let (Some(uuid), Some(name), Some(kind)) = (get("uuid"), get("id"), get("type")) else {
            continue;
        };
        if matches!(kind, "802-11-wireless" | "802-3-ethernet") {
            result.push((
                path,
                NetworkConnection {
                    uuid: uuid.into(),
                    name: name.chars().take(120).collect(),
                    wired: kind == "802-3-ethernet",
                },
            ));
        }
    }
    result.sort_by(|(_, a), (_, b)| a.name.cmp(&b.name).then_with(|| a.uuid.cmp(&b.uuid)));
    Ok(result)
}

async fn snapshot(connection: &Connection, details: bool) -> zbus::Result<Network> {
    let manager = manager(connection).await?;
    let (wifi, active, saved) = tokio::try_join!(
        manager.get_property::<bool>("WirelessEnabled"),
        manager.get_property::<Vec<OwnedObjectPath>>("ActiveConnections"),
        async {
            if details {
                saved(connection).await
            } else {
                Ok(Vec::new())
            }
        },
    )?;
    let mut result = Network {
        wifi,
        connections: saved.into_iter().map(|(_, entry)| entry).collect(),
        ..Network::default()
    };
    for path in active.into_iter().take(64) {
        let active = zbus::proxy::Builder::<Proxy<'_>>::new(connection)
            .destination(NAME)?
            .path(path)?
            .interface("org.freedesktop.NetworkManager.Connection.Active")?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await?;
        if !matches!(active.get_property::<u32>("State").await, Ok(2)) {
            continue;
        }
        match active.get_property::<String>("Type").await?.as_str() {
            "802-3-ethernet" if result.ethernet.is_none() => {
                let devices: Vec<OwnedObjectPath> = active.get_property("Devices").await?;
                if let Some(path) = devices.into_iter().next() {
                    let device = zbus::proxy::Builder::<Proxy<'_>>::new(connection)
                        .destination(NAME)?
                        .path(path)?
                        .interface("org.freedesktop.NetworkManager.Device")?
                        .cache_properties(zbus::proxy::CacheProperties::No)
                        .build()
                        .await?;
                    result.ethernet = Some(device.get_property("Interface").await?);
                }
            }
            "802-11-wireless" if result.wireless.is_none() => {
                let id: String = active.get_property("Id").await?;
                result.wireless = Some(id.chars().take(120).collect());
            }
            _ => {}
        }
    }
    if wifi && details {
        result.access_points = access_points(connection).await?;
    }
    Ok(result)
}

pub(super) async fn read(details: bool) -> Result<Network, String> {
    let connection = super::upower::system_connection().await?;
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        snapshot(&connection, details),
    )
    .await
    .map_err(|_| "NetworkManager request timed out".to_owned())?
    .map_err(|e| format!("NetworkManager: {e}"))
}

pub(super) async fn set_wifi(enabled: bool) -> Result<(), String> {
    let connection = super::upower::system_connection_for_action().await?;
    manager(&connection)
        .await
        .map_err(|e| e.to_string())?
        .set_property("WirelessEnabled", enabled)
        .await
        .map_err(|e| e.to_string())
}

pub(super) async fn connect(uuid: &str) -> Result<(), String> {
    let connection = super::upower::system_connection_for_action().await?;
    activate(&connection, uuid).await.map(drop)
}

pub(super) async fn activate(
    connection: &Connection,
    uuid: &str,
) -> Result<OwnedObjectPath, String> {
    let settings = Proxy::new(
        connection,
        NAME,
        "/org/freedesktop/NetworkManager/Settings",
        "org.freedesktop.NetworkManager.Settings",
    )
    .await
    .map_err(|e| e.to_string())?;
    let path: OwnedObjectPath = settings
        .call("GetConnectionByUuid", &(uuid,))
        .await
        .map_err(|e| e.to_string())?;
    let any = zbus::zvariant::ObjectPath::try_from("/").expect("root object path");
    manager(connection)
        .await
        .map_err(|e| e.to_string())?
        .call("ActivateConnection", &(path, &any, &any))
        .await
        .map_err(|e| e.to_string())
}

pub(super) async fn disconnect(interface: &str) -> Result<(), String> {
    let connection = super::upower::system_connection_for_action().await?;
    let path: OwnedObjectPath = manager(&connection)
        .await
        .map_err(|e| e.to_string())?
        .call("GetDeviceByIpIface", &(interface,))
        .await
        .map_err(|e| e.to_string())?;
    Proxy::new(
        &connection,
        NAME,
        path,
        "org.freedesktop.NetworkManager.Device",
    )
    .await
    .map_err(|e| e.to_string())?
    .call("Disconnect", &())
    .await
    .map_err(|e| e.to_string())
}

const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const ACCESS_POINT: &str = "org.freedesktop.NetworkManager.AccessPoint";

async fn wireless(connection: &Connection) -> zbus::Result<Option<Proxy<'_>>> {
    let devices: Vec<OwnedObjectPath> = manager(connection).await?.call("GetDevices", &()).await?;
    for path in devices.into_iter().take(64) {
        let proxy = Proxy::new(
            connection,
            NAME,
            path.clone(),
            "org.freedesktop.NetworkManager.Device",
        )
        .await?;
        if matches!(proxy.get_property::<u32>("DeviceType").await, Ok(2)) {
            return Proxy::new(connection, NAME, path, WIRELESS).await.map(Some);
        }
    }
    Ok(None)
}

async fn access_points(
    connection: &Connection,
) -> zbus::Result<Vec<knave_desktop_api::quick_settings::AccessPoint>> {
    use knave_desktop_api::quick_settings::AccessPoint;
    let Some(device) = wireless(connection).await? else {
        return Ok(Vec::new());
    };
    let active: OwnedObjectPath = device.get_property("ActiveAccessPoint").await?;
    let mut paths: Vec<OwnedObjectPath> = device.call("GetAccessPoints", &()).await?;
    paths.sort_by_key(|path| *path != active);
    let mut entries: Vec<AccessPoint> = Vec::new();
    for path in paths.into_iter().take(64) {
        let properties = zbus::fdo::PropertiesProxy::builder(connection)
            .destination(NAME)?
            .path(path.clone())?
            .build()
            .await?;
        let Ok(values) = properties
            .get_all(zbus::names::InterfaceName::try_from(ACCESS_POINT)?)
            .await
        else {
            continue;
        };
        let ssid = values
            .get("Ssid")
            .and_then(|value| value.try_clone().ok())
            .and_then(|value| Vec::<u8>::try_from(value).ok())
            .unwrap_or_default();
        if ssid.is_empty() {
            continue;
        }
        let number = |name| {
            values
                .get(name)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or_default()
        };
        let entry = AccessPoint {
            path: path.to_string(),
            name: String::from_utf8_lossy(&ssid).into_owned(),
            strength: values
                .get("Strength")
                .and_then(|v| u8::try_from(v).ok())
                .unwrap_or_default(),
            secured: number("Flags") & 1 != 0,
            personal: (number("WpaFlags") | number("RsnFlags")) & (0x100 | 0x400) != 0,
            active: path == active,
        };
        if let Some(existing) = entries
            .iter_mut()
            .find(|item| item.name == entry.name && item.secured == entry.secured)
        {
            if !existing.active && (entry.active || entry.strength > existing.strength) {
                *existing = entry;
            }
        } else {
            entries.push(entry);
        }
    }
    entries.sort_by_key(|item| (!item.active, std::cmp::Reverse(item.strength)));
    Ok(entries)
}

pub(super) async fn scan() -> Result<(), String> {
    let connection = super::upower::system_connection_for_action().await?;
    let device = wireless(&connection)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("Wi-Fi adapter unavailable")?;
    let options = HashMap::<String, OwnedValue>::new();
    device
        .call("RequestScan", &(options,))
        .await
        .map_err(|e| format!("Wi-Fi scan: {e}"))
}

pub(super) async fn disconnect_wifi() -> Result<(), String> {
    let connection = super::upower::system_connection_for_action().await?;
    let device = wireless(&connection)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("Wi-Fi adapter unavailable")?;
    Proxy::new(
        &connection,
        NAME,
        device.path().clone(),
        "org.freedesktop.NetworkManager.Device",
    )
    .await
    .map_err(|e| e.to_string())?
    .call("Disconnect", &())
    .await
    .map_err(|e| e.to_string())
}

pub(super) async fn forget(uuid: &str) -> Result<(), String> {
    let connection = super::upower::system_connection_for_action().await?;
    let (path, _) = saved(&connection)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|(_, entry)| !entry.wired && entry.uuid == uuid)
        .ok_or("Saved Wi-Fi connection unavailable")?;
    Proxy::new(
        &connection,
        NAME,
        path,
        "org.freedesktop.NetworkManager.Settings.Connection",
    )
    .await
    .map_err(|e| e.to_string())?
    .call("Delete", &())
    .await
    .map_err(|e| e.to_string())
}

pub(super) fn valid_password(password: &str) -> bool {
    (8..=63).contains(&password.len())
        || password.len() == 64 && password.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) async fn connect_access_point(path: &str, password: Option<&str>) -> Result<(), String> {
    let connection = super::upower::system_connection_for_action().await?;
    let device = wireless(&connection)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("Wi-Fi adapter unavailable")?;
    let paths: Vec<OwnedObjectPath> = device
        .call("GetAccessPoints", &())
        .await
        .map_err(|e| e.to_string())?;
    let path = paths
        .into_iter()
        .find(|p| p.as_str() == path)
        .ok_or("Wi-Fi network is out of range")?;
    let ap = Proxy::new(&connection, NAME, path.clone(), ACCESS_POINT)
        .await
        .map_err(|e| e.to_string())?;
    let mut settings = Settings::new();
    if let Some(password) = password {
        if !valid_password(password) {
            return Err("Enter an 8–63 byte Wi-Fi password or a 64-digit hexadecimal key".into());
        }
        let (wpa, rsn) = tokio::try_join!(
            ap.get_property::<u32>("WpaFlags"),
            ap.get_property::<u32>("RsnFlags"),
        )
        .map_err(|e| e.to_string())?;
        let kind = if rsn & 0x400 != 0 && password.len() != 64 {
            "sae"
        } else if (wpa | rsn) & 0x100 != 0 {
            "wpa-psk"
        } else {
            return Err("This Wi-Fi network does not accept a personal password".into());
        };
        settings.insert(
            "802-11-wireless-security".into(),
            HashMap::from([
                (
                    "key-mgmt".into(),
                    OwnedValue::from(zbus::zvariant::Str::from(kind)),
                ),
                (
                    "psk".into(),
                    OwnedValue::from(zbus::zvariant::Str::from(password.to_owned())),
                ),
            ]),
        );
    } else if ap
        .get_property::<u32>("Flags")
        .await
        .map_err(|e| e.to_string())?
        & 1
        != 0
    {
        return Err("This Wi-Fi network requires authentication".into());
    }
    let _: (OwnedObjectPath, OwnedObjectPath) = manager(&connection)
        .await
        .map_err(|e| e.to_string())?
        .call("AddAndActivateConnection", &(settings, device.path(), path))
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}
