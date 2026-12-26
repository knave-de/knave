use knave_desktop_api::quick_settings::BluetoothDevice;
use zbus::{
    Connection, Proxy,
    fdo::{ManagedObjects, ObjectManagerProxy},
    zvariant::OwnedObjectPath,
};

const NAME: &str = "org.bluez";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";

async fn objects(connection: &Connection) -> Result<ManagedObjects, String> {
    ObjectManagerProxy::builder(connection)
        .destination(NAME)
        .and_then(|builder| builder.path("/"))
        .map_err(|e| e.to_string())?
        .build()
        .await
        .map_err(|e| e.to_string())?
        .get_managed_objects()
        .await
        .map_err(|e| format!("Bluetooth: {e}"))
}

fn adapter_path(objects: &ManagedObjects) -> Result<&OwnedObjectPath, String> {
    objects
        .iter()
        .filter_map(|(path, interfaces)| interfaces.contains_key(ADAPTER).then_some(path))
        .min_by(|a, b| a.as_str().cmp(b.as_str()))
        .ok_or_else(|| "Bluetooth adapter unavailable".to_owned())
}

pub(super) async fn read() -> Result<(bool, Vec<BluetoothDevice>), String> {
    let connection = super::upower::system_connection().await?;
    let objects = objects(&connection).await?;
    let adapter = adapter_path(&objects)?;
    let powered = objects[adapter][ADAPTER]
        .get("Powered")
        .and_then(|value| bool::try_from(value).ok())
        .ok_or("Bluetooth adapter power state unavailable")?;
    let mut devices = Vec::new();
    for (path, interfaces) in &objects {
        let Some(device) = interfaces.get(DEVICE) else {
            continue;
        };
        if device
            .get("Adapter")
            .and_then(|v| <&zbus::zvariant::ObjectPath<'_>>::try_from(v).ok())
            .is_none_or(|p| p.as_str() != adapter.as_str())
        {
            continue;
        }
        let Some(name) = device
            .get("Alias")
            .or_else(|| device.get("Address"))
            .and_then(|v| <&str>::try_from(v).ok())
        else {
            continue;
        };
        let flag = |key| {
            device
                .get(key)
                .and_then(|v| bool::try_from(v).ok())
                .unwrap_or_default()
        };
        let paired = flag("Paired");
        let connected = flag("Connected");
        if !paired && !connected && !device.contains_key("RSSI") {
            continue;
        }
        let battery = interfaces
            .get("org.bluez.Battery1")
            .and_then(|battery| battery.get("Percentage"))
            .and_then(|value| u8::try_from(value).ok())
            .filter(|percent| *percent <= 100);
        devices.push(BluetoothDevice {
            path: path.to_string(),
            name: name.chars().take(120).collect(),
            paired,
            connected,
            battery,
        });
    }
    devices.sort_by(|a, b| {
        (!a.connected, !a.paired, &a.name, &a.path).cmp(&(
            !b.connected,
            !b.paired,
            &b.name,
            &b.path,
        ))
    });
    devices.truncate(64);
    Ok((powered, devices))
}

pub(super) async fn set_powered(enabled: bool) -> Result<(), String> {
    let connection = super::upower::system_connection_for_action().await?;
    let objects = objects(&connection).await?;
    Proxy::new(&connection, NAME, adapter_path(&objects)?.clone(), ADAPTER)
        .await
        .map_err(|e| e.to_string())?
        .set_property("Powered", enabled)
        .await
        .map_err(|e| format!("Bluetooth: {e}"))
}

pub(super) async fn device_action(
    path: &str,
    action: knave_desktop_api::quick_settings::BluetoothAction,
) -> Result<(), String> {
    use knave_desktop_api::quick_settings::BluetoothAction::*;
    let connection = super::upower::system_connection_for_action().await?;
    let objects = objects(&connection).await?;
    let adapter = adapter_path(&objects)?;
    let path = objects
        .iter()
        .find_map(|(id, interfaces)| {
            (id.as_str() == path
                && interfaces.contains_key(DEVICE)
                && id
                    .as_str()
                    .strip_prefix(adapter.as_str())
                    .is_some_and(|suffix| suffix.starts_with('/')))
            .then_some(id)
        })
        .ok_or("Bluetooth device unavailable")?;
    if action == Remove {
        return Proxy::new(&connection, NAME, adapter.clone(), ADAPTER)
            .await
            .map_err(|e| e.to_string())?
            .call("RemoveDevice", &(path,))
            .await
            .map_err(|e| format!("Bluetooth: {e}"));
    }
    let method = match action {
        Connect => "Connect",
        Disconnect => "Disconnect",
        Pair => "Pair",
        Remove => unreachable!(),
    };
    Proxy::new(&connection, NAME, path.clone(), DEVICE)
        .await
        .map_err(|e| e.to_string())?
        .call(method, &())
        .await
        .map_err(|e| format!("Bluetooth: {e}"))
}

pub(super) async fn discover() -> Result<(), String> {
    let connection = super::upower::system_connection_for_action().await?;
    let objects = objects(&connection).await?;
    let proxy = Proxy::new(&connection, NAME, adapter_path(&objects)?.clone(), ADAPTER)
        .await
        .map_err(|e| e.to_string())?;
    proxy
        .call::<_, _, ()>("StartDiscovery", &())
        .await
        .map_err(|e| format!("Bluetooth discovery: {e}"))?;
    tokio::time::sleep(std::time::Duration::from_secs(8)).await;
    proxy
        .call("StopDiscovery", &())
        .await
        .map_err(|e| format!("Bluetooth discovery: {e}"))
}
