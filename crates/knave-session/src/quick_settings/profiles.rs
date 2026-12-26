use knave_desktop_api::quick_settings::Power;
use std::collections::HashMap;
use zbus::{Connection, Proxy, fdo::DBusProxy, names::BusName, zvariant::OwnedValue};

async fn proxy(connection: &Connection) -> Result<Proxy<'_>, String> {
    let bus = DBusProxy::new(connection)
        .await
        .map_err(|e| e.to_string())?;
    for name in [
        "org.freedesktop.UPower.PowerProfiles",
        "net.hadess.PowerProfiles",
    ] {
        let owned = bus
            .name_has_owner(BusName::try_from(name).map_err(|e| e.to_string())?)
            .await
            .map_err(|e| e.to_string())?;
        if owned {
            let path = if name == "net.hadess.PowerProfiles" {
                "/net/hadess/PowerProfiles"
            } else {
                "/org/freedesktop/UPower/PowerProfiles"
            };
            return Proxy::new(connection, name, path, name)
                .await
                .map_err(|e| e.to_string());
        }
    }
    Err("Power profiles service unavailable".into())
}

pub(super) async fn read() -> Result<Power, String> {
    let connection = super::upower::system_connection().await?;
    let proxy = proxy(&connection).await?;
    let (active, profiles) = tokio::try_join!(
        proxy.get_property::<String>("ActiveProfile"),
        proxy.get_property::<Vec<HashMap<String, OwnedValue>>>("Profiles"),
    )
    .map_err(|e| format!("Power profiles: {e}"))?;
    let available = profiles
        .iter()
        .filter_map(|profile| <&str>::try_from(profile.get("Profile")?).ok())
        .filter(|profile| matches!(*profile, "power-saver" | "balanced" | "performance"))
        .map(str::to_owned)
        .collect();
    Ok(Power { active, available })
}

pub(super) async fn set(profile: &str) -> Result<(), String> {
    let connection = super::upower::system_connection_for_action().await?;
    proxy(&connection)
        .await?
        .set_property("ActiveProfile", profile)
        .await
        .map_err(|e| format!("Power profiles: {e}"))
}
