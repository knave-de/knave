use super::{bluetooth, network, upower};
use zbus::{Connection, Proxy};

#[derive(Clone, Copy)]
pub(super) struct Radios {
    wifi: bool,
    wwan: bool,
    bluetooth: Option<bool>,
}

impl Radios {
    pub(super) async fn read() -> Result<Self, String> {
        let connection = upower::system_connection().await?;
        let manager = network_manager(&connection).await?;
        let (wifi, wwan, bluetooth) = tokio::join!(
            manager.get_property("WirelessEnabled"),
            manager.get_property("WwanEnabled"),
            bluetooth::read(),
        );
        Ok(Self {
            wifi: wifi.map_err(|e| e.to_string())?,
            wwan: wwan.map_err(|e| e.to_string())?,
            bluetooth: bluetooth.ok().map(|(enabled, _)| enabled),
        })
    }

    pub(super) async fn apply(self, restore: bool) -> Result<(), String> {
        let connection = upower::system_connection_for_action().await?;
        let manager = network_manager(&connection).await?;
        let wifi = restore && self.wifi;
        let wwan = restore && self.wwan;
        manager
            .set_property("WirelessEnabled", wifi)
            .await
            .map_err(|e| e.to_string())?;
        if let Err(error) = manager.set_property("WwanEnabled", wwan).await {
            let _ = manager
                .set_property("WirelessEnabled", !restore && self.wifi)
                .await;
            return Err(error.to_string());
        }
        if let Some(powered) = self.bluetooth
            && let Err(error) = bluetooth::set_powered(restore && powered).await
        {
            let _ = manager
                .set_property("WwanEnabled", !restore && self.wwan)
                .await;
            let _ = manager
                .set_property("WirelessEnabled", !restore && self.wifi)
                .await;
            return Err(error);
        }
        Ok(())
    }
}

async fn network_manager(connection: &Connection) -> Result<Proxy<'_>, String> {
    Proxy::new(
        connection,
        network::NAME,
        "/org/freedesktop/NetworkManager",
        network::NAME,
    )
    .await
    .map_err(|e| e.to_string())
}
