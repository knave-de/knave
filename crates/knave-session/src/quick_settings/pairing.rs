use super::{AbortOnDrop, Model, Service, bluetooth, upower};
use knave_desktop_api::quick_settings::{BluetoothPrompt, BluetoothPromptKind, OBJECT_PATH};
use std::{sync::Arc, time::Duration};
use tokio::sync::{Mutex, oneshot};
use zbus::{Connection, Proxy, object_server::SignalEmitter, zvariant::ObjectPath};

const AGENT: &str = "/org/knave/BluetoothAgent";

#[derive(Default)]
pub(super) struct Pairing {
    task: Mutex<Option<AbortOnDrop>>,
    reply: Arc<Mutex<Option<oneshot::Sender<Option<String>>>>>,
}

#[derive(zbus::DBusError, Debug)]
#[zbus(prefix = "org.bluez.Error")]
enum AgentError {
    Rejected(String),
    Canceled(String),
}

struct Agent {
    target: String,
    model: Arc<Mutex<Model>>,
    session: Connection,
    reply: Arc<Mutex<Option<oneshot::Sender<Option<String>>>>>,
}

async fn changed(session: &Connection) {
    if let Ok(emitter) = SignalEmitter::new(session, OBJECT_PATH) {
        let _ = Service::changed_signal(&emitter).await;
    }
}

impl Agent {
    fn check(&self, device: &ObjectPath<'_>) -> Result<(), AgentError> {
        if device.as_str() == self.target {
            Ok(())
        } else {
            Err(AgentError::Rejected(
                "Pairing request belongs to another device".into(),
            ))
        }
    }

    async fn ask(
        &self,
        device: &ObjectPath<'_>,
        kind: BluetoothPromptKind,
    ) -> Result<String, AgentError> {
        self.check(device)?;
        let (send, receive) = oneshot::channel();
        let mut reply = self.reply.lock().await;
        if reply.is_some() {
            return Err(AgentError::Rejected(
                "Another Bluetooth confirmation is pending".into(),
            ));
        }
        *reply = Some(send);
        self.model.lock().await.snapshot.bluetooth_prompt = Some(BluetoothPrompt { kind });
        drop(reply);
        changed(&self.session).await;
        let answer = tokio::time::timeout(Duration::from_secs(45), receive).await;
        self.reply.lock().await.take();
        self.model.lock().await.snapshot.bluetooth_prompt = None;
        changed(&self.session).await;
        match answer {
            Ok(Ok(Some(value))) => Ok(value),
            _ => Err(AgentError::Canceled("Pairing was canceled".into())),
        }
    }

    async fn display(&self, device: &ObjectPath<'_>, code: String) -> Result<(), AgentError> {
        self.check(device)?;
        self.model.lock().await.snapshot.bluetooth_prompt = Some(BluetoothPrompt {
            kind: BluetoothPromptKind::Display(code),
        });
        changed(&self.session).await;
        Ok(())
    }
}

#[zbus::interface(name = "org.bluez.Agent1")]
impl Agent {
    async fn release(&self) {
        self.cancel().await;
    }

    async fn cancel(&self) {
        self.reply.lock().await.take();
        self.model.lock().await.snapshot.bluetooth_prompt = None;
        changed(&self.session).await;
    }

    async fn request_pin_code(&self, device: ObjectPath<'_>) -> Result<String, AgentError> {
        let pin = self.ask(&device, BluetoothPromptKind::Pin).await?;
        if !pin.is_empty() && pin.len() <= 16 {
            Ok(pin)
        } else {
            Err(AgentError::Rejected("Invalid PIN".into()))
        }
    }

    async fn request_passkey(&self, device: ObjectPath<'_>) -> Result<u32, AgentError> {
        self.ask(&device, BluetoothPromptKind::Passkey)
            .await?
            .parse::<u32>()
            .ok()
            .filter(|value| *value <= 999999)
            .ok_or_else(|| AgentError::Rejected("Invalid passkey".into()))
    }

    async fn display_pin_code(
        &self,
        device: ObjectPath<'_>,
        pincode: String,
    ) -> Result<(), AgentError> {
        self.display(&device, pincode).await
    }

    async fn display_passkey(
        &self,
        device: ObjectPath<'_>,
        passkey: u32,
        _entered: u16,
    ) -> Result<(), AgentError> {
        self.display(&device, format!("{passkey:06}")).await
    }

    async fn request_confirmation(
        &self,
        device: ObjectPath<'_>,
        passkey: u32,
    ) -> Result<(), AgentError> {
        self.ask(
            &device,
            BluetoothPromptKind::Confirm(format!("{passkey:06}")),
        )
        .await
        .map(drop)
    }

    async fn request_authorization(&self, device: ObjectPath<'_>) -> Result<(), AgentError> {
        self.ask(&device, BluetoothPromptKind::Authorize)
            .await
            .map(drop)
    }

    async fn authorize_service(
        &self,
        device: ObjectPath<'_>,
        _uuid: String,
    ) -> Result<(), AgentError> {
        self.request_authorization(device).await
    }
}

impl Pairing {
    pub(super) async fn start(
        &self,
        model: Arc<Mutex<Model>>,
        session: Connection,
        path: String,
    ) -> Result<(), String> {
        let mut task = self.task.lock().await;
        if task.as_ref().is_some_and(|task| !task.0.is_finished()) {
            return Err("Bluetooth pairing is already in progress".into());
        }
        {
            let mut state = model.lock().await;
            if !state.snapshot.open
                || !state
                    .snapshot
                    .bluetooth_devices
                    .iter()
                    .any(|device| device.path == path && !device.paired)
            {
                return Err("Bluetooth device is unavailable for pairing".into());
            }
            state.snapshot.bluetooth_pairing = true;
            state.snapshot.bluetooth_pairing_error = None;
        }
        let reply = self.reply.clone();
        *task = Some(AbortOnDrop(tokio::spawn(async move {
            let agent = Agent {
                target: path,
                model: model.clone(),
                session: session.clone(),
                reply: reply.clone(),
            };
            let result = pair(agent).await;
            let devices = bluetooth::read().await.ok();
            reply.lock().await.take();
            {
                let mut state = model.lock().await;
                state.snapshot.bluetooth_pairing = false;
                state.snapshot.bluetooth_prompt = None;
                state.snapshot.bluetooth_pairing_error = result.err();
                if let Some((enabled, devices)) = devices {
                    state.snapshot.bluetooth = Some(enabled);
                    state.snapshot.bluetooth_devices = devices;
                }
            }
            changed(&session).await;
        })));
        Ok(())
    }

    pub(super) async fn respond(&self, accepted: bool, value: String, model: &Mutex<Model>) {
        let sender = self.reply.lock().await.take();
        if let Some(sender) = sender {
            let _ = sender.send(accepted.then_some(value));
        } else if !accepted {
            self.cancel(model).await;
        }
    }

    pub(super) async fn cancel(&self, model: &Mutex<Model>) {
        self.task.lock().await.take();
        self.reply.lock().await.take();
        let mut model = model.lock().await;
        model.snapshot.bluetooth_pairing = false;
        model.snapshot.bluetooth_prompt = None;
        model.snapshot.bluetooth_pairing_error = None;
    }
}

async fn pair(agent: Agent) -> Result<(), String> {
    let target = agent.target.clone();
    let connection = upower::system_connection_for_action().await?;
    connection
        .object_server()
        .at(AGENT, agent)
        .await
        .map_err(|e| e.to_string())?;
    let manager = Proxy::new(
        &connection,
        "org.bluez",
        "/org/bluez",
        "org.bluez.AgentManager1",
    )
    .await
    .map_err(|e| e.to_string())?;
    let path = ObjectPath::try_from(AGENT).map_err(|e| e.to_string())?;
    manager
        .call::<_, _, ()>("RegisterAgent", &(&path, "KeyboardDisplay"))
        .await
        .map_err(|e| format!("Bluetooth pairing agent: {e}"))?;
    let result = match Proxy::new(&connection, "org.bluez", target, "org.bluez.Device1").await {
        Ok(device) => device
            .call::<_, _, ()>("Pair", &())
            .await
            .map_err(|e| format!("Bluetooth pairing: {e}")),
        Err(error) => Err(error.to_string()),
    };
    let _ = manager.call::<_, _, ()>("UnregisterAgent", &(&path,)).await;
    result
}
