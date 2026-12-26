use super::{AbortOnDrop, Model, Service, network, upower};
use futures_util::StreamExt;
use knave_desktop_api::quick_settings::{NetworkConnection, OBJECT_PATH, WifiPassword};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::{Mutex, oneshot};
use zbus::{
    Connection, Proxy,
    fdo::DBusProxy,
    message::Header,
    names::{BusName, OwnedUniqueName},
    object_server::SignalEmitter,
    zvariant::{ObjectPath, OwnedValue, Str},
};

const AGENT_PATH: &str = "/org/freedesktop/NetworkManager/SecretAgent";
const SECURITY: &str = "802-11-wireless-security";
type Settings = HashMap<String, HashMap<String, OwnedValue>>;
type Response = Arc<Mutex<Option<oneshot::Sender<Option<WifiPassword>>>>>;

#[derive(Default)]
pub(super) struct WifiAuth {
    task: Mutex<Option<AbortOnDrop>>,
    response: Response,
}

#[derive(zbus::DBusError, Debug)]
#[zbus(prefix = "org.freedesktop.NetworkManager.SecretAgent.Error")]
enum SecretError {
    NotAuthorized(String),
    NoSecrets(String),
    UserCanceled(String),
    AgentCanceled(String),
}

struct Agent {
    owner: OwnedUniqueName,
    profile: NetworkConnection,
    model: Arc<Mutex<Model>>,
    session: Connection,
    response: Response,
}

async fn changed(session: &Connection) {
    if let Ok(emitter) = SignalEmitter::new(session, OBJECT_PATH) {
        let _ = Service::changed_signal(&emitter).await;
    }
}

impl Agent {
    fn authorize(&self, header: &Header<'_>) -> Result<(), SecretError> {
        if header
            .sender()
            .is_some_and(|sender| sender.as_str() == self.owner.as_str())
        {
            Ok(())
        } else {
            Err(SecretError::NotAuthorized(
                "The request did not come from NetworkManager".into(),
            ))
        }
    }
}

#[zbus::interface(name = "org.freedesktop.NetworkManager.SecretAgent")]
impl Agent {
    async fn get_secrets(
        &self,
        connection: Settings,
        _path: ObjectPath<'_>,
        setting: &str,
        _hints: Vec<String>,
        flags: u32,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<Settings, SecretError> {
        self.authorize(&header)?;
        let uuid = connection
            .get("connection")
            .and_then(|properties| properties.get("uuid"))
            .and_then(|value| <&str>::try_from(value).ok());
        let security = connection.get(SECURITY);
        let key_mgmt = security
            .and_then(|properties| properties.get("key-mgmt"))
            .and_then(|value| <&str>::try_from(value).ok());
        let psk_flags = security
            .and_then(|properties| properties.get("psk-flags"))
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or_default();
        // Let the owner's secret service handle profiles whose credentials are agent-owned.
        if uuid != Some(self.profile.uuid.as_str())
            || setting != SECURITY
            || flags & 1 == 0
            || psk_flags & 1 != 0
            || !matches!(key_mgmt, Some("wpa-psk" | "sae"))
        {
            return Err(SecretError::NoSecrets(
                "No matching interactive Wi-Fi password request".into(),
            ));
        }

        let (send, receive) = oneshot::channel();
        let mut response = self.response.lock().await;
        if response.is_some() {
            return Err(SecretError::AgentCanceled(
                "A password request is already pending".into(),
            ));
        }
        *response = Some(send);
        self.model.lock().await.snapshot.wifi_password_prompt = Some(self.profile.name.clone());
        drop(response);
        changed(&self.session).await;
        let answer = tokio::time::timeout(Duration::from_secs(45), receive).await;
        self.response.lock().await.take();
        self.model.lock().await.snapshot.wifi_password_prompt = None;
        changed(&self.session).await;
        match answer {
            Ok(Ok(Some(password))) if network::valid_password(&password.0) => {
                Ok(HashMap::from([(
                    SECURITY.into(),
                    HashMap::from([("psk".into(), OwnedValue::from(Str::from(password.0)))]),
                )]))
            }
            Ok(Ok(Some(_))) => Err(SecretError::NoSecrets(
                "The Wi-Fi password format is invalid".into(),
            )),
            Ok(Ok(None)) => Err(SecretError::UserCanceled(
                "Wi-Fi authentication was canceled".into(),
            )),
            _ => Err(SecretError::AgentCanceled(
                "Wi-Fi password prompt expired".into(),
            )),
        }
    }

    async fn cancel_get_secrets(
        &self,
        _path: ObjectPath<'_>,
        setting: &str,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), SecretError> {
        self.authorize(&header)?;
        if setting == SECURITY {
            self.response.lock().await.take();
        }
        Ok(())
    }

    async fn save_secrets(
        &self,
        _connection: Settings,
        _path: ObjectPath<'_>,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), SecretError> {
        self.authorize(&header)?;
        Err(SecretError::NoSecrets(
            "Knave does not own credentials for this profile".into(),
        ))
    }

    async fn delete_secrets(
        &self,
        _connection: Settings,
        _path: ObjectPath<'_>,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), SecretError> {
        self.authorize(&header)
    }
}

impl WifiAuth {
    pub(super) async fn start(
        &self,
        model: Arc<Mutex<Model>>,
        session: Connection,
        profile: NetworkConnection,
    ) -> Result<(), String> {
        let mut task = self.task.lock().await;
        if task.as_ref().is_some_and(|task| !task.0.is_finished()) {
            return Err("A Wi-Fi connection is already in progress".into());
        }
        {
            let mut model = model.lock().await;
            model.snapshot.wifi_connecting = Some(profile.name.clone());
            model.snapshot.wifi_error = None;
        }
        let response = self.response.clone();
        *task = Some(AbortOnDrop(tokio::spawn(async move {
            let result = connect(profile, model.clone(), session.clone(), response.clone()).await;
            response.lock().await.take();
            let snapshot = network::read(true).await.ok();
            {
                let mut model = model.lock().await;
                model.snapshot.wifi_connecting = None;
                model.snapshot.wifi_password_prompt = None;
                model.snapshot.wifi_error = result.err();
                if let Some(snapshot) = snapshot {
                    model.snapshot.network = Some(snapshot);
                }
            }
            changed(&session).await;
        })));
        Ok(())
    }

    pub(super) async fn respond(&self, password: Option<WifiPassword>) {
        if let Some(response) = self.response.lock().await.take() {
            let _ = response.send(password);
        }
    }

    pub(super) async fn cancel(&self, model: &Mutex<Model>) {
        self.task.lock().await.take();
        self.response.lock().await.take();
        let mut model = model.lock().await;
        model.snapshot.wifi_password_prompt = None;
        model.snapshot.wifi_connecting = None;
    }
}

async fn connect(
    profile: NetworkConnection,
    model: Arc<Mutex<Model>>,
    session: Connection,
    response: Response,
) -> Result<(), String> {
    let connection = upower::system_connection_for_action().await?;
    let bus = DBusProxy::new(&connection)
        .await
        .map_err(|e| e.to_string())?;
    let owner = bus
        .get_name_owner(BusName::try_from(network::NAME).map_err(|e| e.to_string())?)
        .await
        .map_err(|e| e.to_string())?;
    let uuid = profile.uuid.clone();
    connection
        .object_server()
        .at(
            AGENT_PATH,
            Agent {
                owner,
                profile,
                model,
                session,
                response,
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    let manager = Proxy::new(
        &connection,
        network::NAME,
        "/org/freedesktop/NetworkManager/AgentManager",
        "org.freedesktop.NetworkManager.AgentManager",
    )
    .await
    .map_err(|e| e.to_string())?;
    manager
        .call::<_, _, ()>("Register", &("org.knave.QuickSettings",))
        .await
        .map_err(|e| format!("Wi-Fi authentication: {e}"))?;
    let result = tokio::time::timeout(Duration::from_secs(60), async {
        let active = network::activate(&connection, &uuid).await?;
        let active = Proxy::new(
            &connection,
            network::NAME,
            active,
            "org.freedesktop.NetworkManager.Connection.Active",
        )
        .await
        .map_err(|e| e.to_string())?;
        let mut state = active.receive_property_changed::<u32>("State").await;
        loop {
            match active
                .get_property::<u32>("State")
                .await
                .map_err(|e| e.to_string())?
            {
                2 => return Ok(()),
                3 | 4 => return Err("Could not connect to the Wi-Fi network".into()),
                _ => {}
            }
            if state.next().await.is_none() {
                return Err("NetworkManager stopped reporting connection status".into());
            }
        }
    })
    .await
    .unwrap_or_else(|_| Err("Wi-Fi connection timed out".into()));
    let _ = manager.call::<_, _, ()>("Unregister", &()).await;
    result
}
