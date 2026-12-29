//! One session process owns controls. Queries run off the compositor/shell frame threads.
mod airplane;
mod bluetooth;
mod config_watch;
mod levels;
mod media;
mod network;
mod pairing;
mod profiles;
mod sleep;
mod status;
mod system;
#[cfg(test)]
pub(crate) mod test_bus;
mod theme;
mod upower;
mod wifi_auth;
use knave_config::{
    Config, ConfigDocument,
    quick_settings::{NightLightConfig, QuickSettingsConfig},
};
use knave_desktop_api::{DesktopCommand, DesktopRequest, DesktopResponse, quick_settings::*};
use std::{
    path::PathBuf,
    sync::{Arc, RwLock},
    thread::JoinHandle,
    time::Duration,
};
pub use system::charge_helper;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{Mutex, MutexGuard, Notify, oneshot},
};
use zbus::{Connection, fdo, interface, object_server::SignalEmitter};
struct Model {
    snapshot: QuickSettingsSnapshot,
    settings: QuickSettingsConfig,
    // The service can restart while Villain retains the previous transform.
    night_synced: bool,
    radios: Option<airplane::Radios>,
}

fn night_state(settings: &QuickSettingsConfig, now: u16) -> NightLight {
    let n = &settings.night_light;
    NightLight {
        enabled: n.enabled,
        active: settings.night_active(now),
        temperature: n.temperature,
        start: n.start,
        end: n.end,
    }
}

fn output_temperature(night: NightLight) -> Option<u16> {
    night.active.then_some(night.temperature)
}

impl Model {
    fn needs_night_update(&self, next: NightLight) -> bool {
        !self.night_synced || output_temperature(self.snapshot.night) != output_temperature(next)
    }
}
struct Service {
    model: Arc<Mutex<Model>>,
    work: Work,
    pairing: pairing::Pairing,
    wifi_auth: wifi_auth::WifiAuth,
    feedback: std::sync::atomic::AtomicU32,
}
#[derive(Default)]
struct Work {
    action: Mutex<()>,
    operation: Mutex<()>,
    wake: Notify,
}

impl Work {
    async fn begin_action(&self) -> fdo::Result<(MutexGuard<'_, ()>, MutexGuard<'_, ()>)> {
        let action = self
            .action
            .try_lock()
            .map_err(|_| failed("A system action is still in progress"))?;
        // Interrupt only read-only polling. A scheduled compositor write finishes first.
        self.wake.notify_one();
        Ok((action, self.operation.lock().await))
    }

    async fn poll<T>(&self, read: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            _ = self.wake.notified() => None,
            result = read => Some(result),
        }
    }
}
fn failed(e: impl ToString) -> fdo::Error {
    fdo::Error::Failed(e.to_string())
}
fn minute() -> u16 {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut out = std::mem::MaybeUninit::<libc::tm>::uninit();
    if unsafe { libc::localtime_r(&now, out.as_mut_ptr()) }.is_null() {
        return 0;
    }
    let t = unsafe { out.assume_init() };
    (t.tm_hour * 60 + t.tm_min) as u16
}
/// The running compositor's control socket. The session moves it when a
/// restarted compositor takes a new display.
static DESKTOP_SOCKET: RwLock<Option<PathBuf>> = RwLock::new(None);

fn desktop_socket() -> Result<PathBuf, String> {
    DESKTOP_SOCKET
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or_else(|| "the compositor is not running".to_owned())
}

async fn desktop(command: DesktopCommand) -> Result<(), String> {
    let work = async {
        let mut stream = tokio::net::UnixStream::connect(desktop_socket()?)
            .await
            .map_err(|e| e.to_string())?;
        let mut bytes =
            serde_json::to_vec(&DesktopRequest::Dispatch(command)).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        stream.write_all(&bytes).await.map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .await
            .map_err(|e| e.to_string())?;
        match serde_json::from_str::<DesktopResponse>(&line).map_err(|e| e.to_string())? {
            DesktopResponse::Ok => Ok(()),
            DesktopResponse::Error(e) => Err(e.message),
            _ => Err("unexpected compositor reply".into()),
        }
    };
    tokio::time::timeout(Duration::from_secs(3), work)
        .await
        .map_err(|_| "compositor request timed out".to_owned())?
}
impl Service {
    async fn changed(&self, c: &Connection) -> fdo::Result<()> {
        Self::changed_signal(&SignalEmitter::new(c, OBJECT_PATH).map_err(failed)?)
            .await
            .map_err(failed)
    }
    async fn refresh(&self) -> Result<(), String> {
        let (network, output, input, brightness, bluetooth, power, media) = tokio::join!(
            network::read(true),
            system::volume(false),
            system::volume(true),
            system::brightness(),
            bluetooth::read(),
            profiles::read(),
            media::read()
        );
        let driver_battery = tokio::task::spawn_blocking(|| {
            system::battery_at(std::path::Path::new("/sys/class/power_supply"))
        })
        .await
        .map_err(|e| e.to_string())?;
        let (battery, battery_error) = match upower::system_connection().await {
            Ok(connection) => {
                let (display, threshold) =
                    tokio::join!(upower::display_battery(&connection), async {
                        match driver_battery.as_ref().ok().and_then(Option::as_ref) {
                            Some(driver) => upower::query(&connection, driver).await.map(Some),
                            None => Ok(None),
                        }
                    },);
                let mut error = threshold.as_ref().err().cloned();
                let mut battery = match driver_battery {
                    Ok(driver) => driver,
                    Err(driver_error) => {
                        error.get_or_insert(driver_error);
                        None
                    }
                };
                if let Ok(Some(display)) = display {
                    if let Some(driver) = &mut battery {
                        driver.percent = display.percent;
                        driver.status = display.status;
                    } else {
                        battery = Some(display);
                    }
                }
                if let Some(battery) = &mut battery {
                    battery.charge_limit = threshold.ok().flatten();
                }
                (battery, error)
            }
            Err(error) => match driver_battery {
                Ok(Some(driver)) => (Some(driver), Some(error)),
                Ok(None) => (None, None),
                Err(error) => (None, Some(error)),
            },
        };
        let mut m = self.model.lock().await;
        m.snapshot.errors.clear();
        macro_rules! apply {
            ($field:ident,$result:expr) => {
                match $result {
                    Ok(v) => m.snapshot.$field = Some(v),
                    Err(e) => {
                        m.snapshot.$field = None;
                        m.snapshot.errors.push(e)
                    }
                }
            };
        }
        apply!(network, network);
        apply!(output, output);
        apply!(input, input);
        apply!(brightness, brightness);
        match bluetooth {
            Ok((powered, devices)) => {
                m.snapshot.bluetooth = Some(powered);
                m.snapshot.bluetooth_devices = devices;
            }
            Err(error) => {
                m.snapshot.bluetooth = None;
                m.snapshot.bluetooth_devices.clear();
                m.snapshot.errors.push(error);
            }
        }
        apply!(power, power);
        match media {
            Ok(players) => m.snapshot.media = players,
            Err(error) => {
                m.snapshot.media.clear();
                m.snapshot.errors.push(format!("Media players: {error}"));
            }
        }
        m.snapshot.battery = battery.map(|mut battery| {
            battery.configured_limit = m.settings.charge_limit;
            battery
        });
        if let Some(error) = battery_error {
            m.snapshot.errors.push(format!("battery: {error}"));
        }
        Ok(())
    }
    async fn apply_night(&self, next: NightLight) -> Result<(), String> {
        if self.model.lock().await.needs_night_update(next) {
            desktop(DesktopCommand::SetNightLight {
                temperature: output_temperature(next),
            })
            .await?;
        }
        let mut m = self.model.lock().await;
        m.snapshot.night = next;
        m.night_synced = true;
        Ok(())
    }
    async fn night(&self) -> Result<(), String> {
        let next = night_state(&self.model.lock().await.settings, minute());
        self.apply_night(next).await
    }
    async fn save(&self, settings: QuickSettingsConfig) -> Result<(), String> {
        settings.validate().map_err(|e| e.to_string())?;
        let next = settings.clone();
        tokio::task::spawn_blocking(move || {
            let mut doc = ConfigDocument::at_default_path().map_err(|e| e.to_string())?;
            let mut config = doc.config().clone();
            config.quick_settings = next;
            doc.write(config).map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| e.to_string())??;
        self.model.lock().await.settings = settings;
        Ok(())
    }
    async fn execute(&self, command: QuickSettingsCommand) -> Result<(), String> {
        use QuickSettingsCommand::*;
        match command {
            Toggle | Close | Refresh | RespondBluetooth { .. } | RespondWifi { .. } => {}
            SetAirplaneMode { enabled } => {
                let previous = self.model.lock().await.radios;
                if enabled && previous.is_none() {
                    let radios = airplane::Radios::read().await?;
                    radios.apply(false).await?;
                    let mut model = self.model.lock().await;
                    model.radios = Some(radios);
                    model.snapshot.airplane_mode = true;
                } else if let Some(radios) = previous.filter(|_| !enabled) {
                    radios.apply(true).await?;
                    let mut model = self.model.lock().await;
                    model.radios = None;
                    model.snapshot.airplane_mode = false;
                }
            }
            SetWifi { enabled } => {
                if enabled && self.model.lock().await.radios.is_some() {
                    return Err("Turn off airplane mode to enable Wi-Fi".into());
                }
                network::set_wifi(enabled).await?;
            }
            Connect { uuid } => {
                let m = self.model.lock().await;
                let network = m
                    .snapshot
                    .network
                    .as_ref()
                    .ok_or("NetworkManager unavailable")?;
                if !network.connections.iter().any(|n| n.uuid == uuid) {
                    return Err("saved network no longer available".into());
                }
                drop(m);
                network::connect(&uuid).await?;
            }
            DisconnectWifi => network::disconnect_wifi().await?,
            ScanWifi => network::scan().await?,
            ConnectOpen { path } => network::connect_access_point(&path, None).await?,
            ConnectPersonal { path, password } => {
                network::connect_access_point(&path, Some(&password.0)).await?
            }
            ForgetWifi { uuid } => network::forget(&uuid).await?,
            DisconnectEthernet => {
                let dev = self
                    .model
                    .lock()
                    .await
                    .snapshot
                    .network
                    .as_ref()
                    .and_then(|n| n.ethernet.clone())
                    .ok_or("Ethernet is not connected")?;
                network::disconnect(&dev).await?;
            }
            SetVolume { input, percent } => {
                if percent > 100 {
                    return Err("volume must be 0–100%".into());
                }
                system::run(
                    "wpctl",
                    &[
                        "set-volume",
                        if input {
                            "@DEFAULT_AUDIO_SOURCE@"
                        } else {
                            "@DEFAULT_AUDIO_SINK@"
                        },
                        &format!("{percent}%"),
                    ],
                )
                .await?;
            }
            SetMute { input, muted } => {
                system::run(
                    "wpctl",
                    &[
                        "set-mute",
                        if input {
                            "@DEFAULT_AUDIO_SOURCE@"
                        } else {
                            "@DEFAULT_AUDIO_SINK@"
                        },
                        if muted { "1" } else { "0" },
                    ],
                )
                .await?;
            }
            OpenNetwork => {
                desktop(DesktopCommand::Spawn {
                    argv: vec!["nm-connection-editor".into()],
                })
                .await?;
                self.model.lock().await.snapshot.open = false;
            }
            OpenAudio => {
                desktop(DesktopCommand::Spawn {
                    argv: vec!["pavucontrol".into()],
                })
                .await?;
                self.model.lock().await.snapshot.open = false;
            }
            SetBrightness { percent } => {
                if !(1..=100).contains(&percent) {
                    return Err("brightness must be 1–100%".into());
                }
                system::run("brightnessctl", &["set", &format!("{percent}%")]).await?;
            }
            SetBluetooth { enabled } => {
                if enabled && self.model.lock().await.radios.is_some() {
                    return Err("Turn off airplane mode to enable Bluetooth".into());
                }
                bluetooth::set_powered(enabled).await?;
            }
            ControlMedia {
                bus_name,
                operation,
            } => media::control(&bus_name, operation).await?,
            DiscoverBluetooth => bluetooth::discover().await?,
            BluetoothDevice { path, operation } => {
                bluetooth::device_action(&path, operation).await?
            }
            SetPowerProfile { profile } => {
                if !self
                    .model
                    .lock()
                    .await
                    .snapshot
                    .power
                    .as_ref()
                    .is_some_and(|p| p.available.contains(&profile))
                {
                    return Err("power profile unavailable".into());
                }
                profiles::set(&profile).await?;
            }
            SetChargeLimit { percent } => {
                if !(50..=100).contains(&percent) {
                    return Err("charge limit must be 50–100%".into());
                }
                let battery = self
                    .model
                    .lock()
                    .await
                    .snapshot
                    .battery
                    .clone()
                    .filter(|battery| battery.driver_limit.is_some())
                    .ok_or("Custom battery charge limits are unavailable")?;
                let known_active = battery
                    .charge_limit
                    .as_ref()
                    .is_some_and(|limit| limit.supported && limit.enabled);
                let connection = upower::system_connection_for_action().await.ok();
                let actual =
                    upower::apply_custom_limit(connection.as_ref(), &battery, known_active, || {
                        system::set_charge(&battery.name, percent)
                    })
                    .await?;
                let mut settings = self.model.lock().await.settings.clone();
                settings.charge_limit = Some(percent);
                let save_result = self.save(settings).await;
                if let Some(current) = self.model.lock().await.snapshot.battery.as_mut()
                    && current.name == battery.name
                {
                    current.driver_limit = Some(actual);
                    if let Some(policy) = &mut current.charge_limit {
                        policy.enabled = false;
                    }
                    if save_result.is_ok() {
                        current.configured_limit = Some(percent);
                    }
                }
                save_result?;
            }
            SetNightLight {
                enabled,
                temperature,
                start,
                end,
            } => {
                let mut settings = self.model.lock().await.settings.clone();
                settings.night_light = NightLightConfig {
                    enabled,
                    temperature,
                    start,
                    end,
                };
                settings.validate().map_err(|e| e.to_string())?;
                let old = self.model.lock().await.snapshot.night;
                self.apply_night(night_state(&settings, minute())).await?;
                if let Err(error) = self.save(settings).await {
                    if let Err(rollback) = self.apply_night(old).await {
                        return Err(format!("{error}; restoring Night Light failed: {rollback}"));
                    }
                    return Err(error);
                }
            }
            Logout => {
                desktop(DesktopCommand::Quit).await?;
                self.model.lock().await.snapshot.open = false;
            }
            Lock => {
                desktop(DesktopCommand::Lock).await?;
                self.model.lock().await.snapshot.open = false;
            }
            Suspend | Reboot | PowerOff => {
                if matches!(command, Suspend) {
                    desktop(DesktopCommand::Lock).await?;
                    self.model.lock().await.snapshot.open = false;
                }
                let verb = match command {
                    Suspend => "suspend",
                    Reboot => "reboot",
                    _ => "poweroff",
                };
                let connection = zbus::connection::Builder::system()
                    .map_err(|e| e.to_string())?
                    .method_timeout(Duration::from_secs(8))
                    .build()
                    .await
                    .map_err(|e| e.to_string())?;
                let proxy = zbus::Proxy::new(
                    &connection,
                    "org.freedesktop.login1",
                    "/org/freedesktop/login1",
                    "org.freedesktop.login1.Manager",
                )
                .await
                .map_err(|e| e.to_string())?;
                let method = match verb {
                    "suspend" => "Suspend",
                    "reboot" => "Reboot",
                    _ => "PowerOff",
                };
                proxy
                    .call::<_, _, ()>(method, &(true,))
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
}
#[interface(name = "org.knave.QuickSettings")]
impl Service {
    async fn adjust(&self, action: &str, #[zbus(connection)] c: &Connection) -> fdo::Result<()> {
        let _guards = self.work.begin_action().await?;
        let (label, value) = self.adjust_level(action).await.map_err(failed)?;
        self.changed(c).await?;
        self.show_level(c, label, value).await;
        Ok(())
    }
    async fn snapshot(&self) -> fdo::Result<String> {
        serde_json::to_string(&self.model.lock().await.snapshot).map_err(failed)
    }
    async fn command(&self, json: &str, #[zbus(connection)] c: &Connection) -> fdo::Result<()> {
        if json.len() > 4096 {
            return Err(fdo::Error::InvalidArgs("command exceeds budget".into()));
        }
        let command: QuickSettingsCommand =
            serde_json::from_str(json).map_err(|e| fdo::Error::InvalidArgs(e.to_string()))?;
        if let QuickSettingsCommand::RespondWifi { password } = command {
            self.wifi_auth.respond(password).await;
            return self.changed(c).await;
        }
        if let QuickSettingsCommand::Connect { uuid } = &command {
            let profile = self
                .model
                .lock()
                .await
                .snapshot
                .network
                .as_ref()
                .and_then(|network| {
                    network
                        .connections
                        .iter()
                        .find(|profile| &profile.uuid == uuid)
                })
                .cloned();
            if let Some(profile) = profile.filter(|profile| !profile.wired) {
                self.wifi_auth
                    .start(self.model.clone(), c.clone(), profile)
                    .await
                    .map_err(failed)?;
                return self.changed(c).await;
            }
        }
        if let QuickSettingsCommand::RespondBluetooth { accepted, value } = command {
            self.pairing.respond(accepted, value, &self.model).await;
            return self.changed(c).await;
        }
        if let QuickSettingsCommand::BluetoothDevice {
            path,
            operation: BluetoothAction::Pair,
        } = command
        {
            self.pairing
                .start(self.model.clone(), c.clone(), path)
                .await
                .map_err(failed)?;
            return self.changed(c).await;
        }
        if matches!(command, QuickSettingsCommand::Close) {
            self.wifi_auth.cancel(&self.model).await;
            self.pairing.cancel(&self.model).await;
            self.model.lock().await.snapshot.open = false;
            self.work.wake.notify_one();
            return self.changed(c).await;
        }
        let _guards = self.work.begin_action().await?;
        if matches!(command, QuickSettingsCommand::Toggle) {
            let mut m = self.model.lock().await;
            m.snapshot.open = !m.snapshot.open;
            let closed = !m.snapshot.open;
            drop(m);
            if closed {
                self.wifi_auth.cancel(&self.model).await;
                self.pairing.cancel(&self.model).await;
            }
            self.changed(c).await?;
        }
        let result = self.execute(command).await;
        if self.model.lock().await.snapshot.open {
            self.refresh().await.map_err(failed)?;
        }
        self.changed(c).await?;
        self.work.wake.notify_one();
        result.map_err(failed)
    }
    #[zbus(signal, name = "Changed")]
    async fn changed_signal(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}
/// Quick Settings, served on a session thread for the session's lifetime.
pub(crate) struct QuickSettingsService {
    stop: Option<oneshot::Sender<()>>,
    compositor: Arc<Notify>,
    thread: Option<JoinHandle<()>>,
}

impl QuickSettingsService {
    pub(crate) fn start(
        config: &Config,
        desktop_socket: PathBuf,
        logind_lock: bool,
    ) -> Result<Self, String> {
        *DESKTOP_SOCKET.write().unwrap_or_else(|e| e.into_inner()) = Some(desktop_socket);
        let service = Service {
            model: Arc::new(Mutex::new(Model {
                snapshot: QuickSettingsSnapshot {
                    light: config.appearance.effective_theme().is_light(),
                    high_contrast: config.appearance.high_contrast(),
                    ..Default::default()
                },
                settings: config.quick_settings.clone(),
                night_synced: false,
                radios: None,
            })),
            work: Work::default(),
            pairing: pairing::Pairing::default(),
            wifi_auth: wifi_auth::WifiAuth::default(),
            feedback: Default::default(),
        };
        let (stop, stopped) = oneshot::channel();
        let compositor = Arc::new(Notify::new());
        let restarted = Arc::clone(&compositor);
        let (ready, result) = std::sync::mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("knave-quick-settings".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(e) => {
                        let _ = ready.send(Err(e.to_string()));
                        return;
                    }
                };
                let result =
                    runtime.block_on(serve(service, logind_lock, stopped, restarted, &ready));
                if let Err(error) = result {
                    // After startup, the receiver is gone and the error is only logged.
                    if ready.send(Err(error.clone())).is_err() {
                        eprintln!("knave-session: quick settings stopped: {error}");
                    }
                }
                runtime.shutdown_timeout(Duration::from_secs(1));
            })
            .map_err(|e| e.to_string())?;
        let handle = Self {
            stop: Some(stop),
            compositor,
            thread: Some(thread),
        };
        // Early failures, such as another owner of the bus name, are returned.
        // A slow bus under memory pressure is not a failure: the service keeps
        // starting and logs any later error itself.
        match result.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(handle),
            Ok(Err(error)) => Err(error),
            Err(_) => {
                eprintln!("knave-session: quick settings is still starting");
                Ok(handle)
            }
        }
    }

    /// A restarted compositor starts without the Night Light transform.
    pub(crate) fn compositor_started(&self, desktop_socket: PathBuf) {
        *DESKTOP_SOCKET.write().unwrap_or_else(|e| e.into_inner()) = Some(desktop_socket);
        self.compositor.notify_one();
    }
}

impl Drop for QuickSettingsService {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

async fn serve(
    service: Service,
    logind_lock: bool,
    stopped: oneshot::Receiver<()>,
    compositor: Arc<Notify>,
    ready: &std::sync::mpsc::SyncSender<Result<(), String>>,
) -> Result<(), String> {
    let connection = zbus::connection::Builder::session()
        .map_err(|e| e.to_string())?
        .serve_at(OBJECT_PATH, service)
        .map_err(|e| e.to_string())?
        .build()
        .await
        .map_err(|e| e.to_string())?;
    connection
        .request_name_with_flags(BUS_NAME, zbus::fdo::RequestNameFlags::DoNotQueue.into())
        .await
        .map_err(|e| e.to_string())?;
    let interface = connection
        .object_server()
        .interface::<_, Service>(OBJECT_PATH)
        .await
        .map_err(|e| e.to_string())?;
    let s = interface.get().await;
    let _sleep = logind_lock.then(|| AbortOnDrop(tokio::spawn(sleep::monitor())));
    let _watch = AbortOnDrop(tokio::spawn(config_watch::run(connection.clone())));
    let network = status::Source::Network.listen(&s, &connection);
    let audio = status::Source::Audio.listen(&s, &connection);
    tokio::pin!(network, audio, stopped);
    let (mut net_active, mut audio_active) = (true, true);
    // Owning the name is readiness; the session must not wait on the compositor.
    let _ = ready.send(Ok(()));
    {
        let _startup = s.work.operation.lock().await;
        if let Err(e) = s.night().await {
            s.model.lock().await.snapshot.errors = vec![e]
        }
    }
    loop {
        let m = s.model.lock().await;
        let open = m.snapshot.open;
        let scheduled = m.settings.night_light.enabled && m.settings.night_light.start.is_some();
        drop(m);
        // No hidden hardware polling. An open panel samples external CLI/sysfs changes.
        let delay = if open {
            Some(Duration::from_secs(3))
        } else if scheduled {
            Some(Duration::from_secs(60))
        } else {
            None
        };
        tokio::select! {
            _ = &mut network, if net_active => net_active = false,
            _ = &mut audio, if audio_active => audio_active = false,
            _ = &mut stopped => break,
            _ = s.work.wake.notified() => {},
            _ = compositor.notified() => {
                let _permit = s.work.operation.lock().await;
                s.model.lock().await.night_synced = false;
                if let Err(e) = s.night().await {
                    s.model.lock().await.snapshot.errors = vec![e]
                }
                let _ = s.changed(&connection).await;
            }
            _ = async {
                if let Some(d) = delay {
                    tokio::time::sleep(d).await
                } else {
                    std::future::pending::<()>().await
                }
            } => {
                let work = async {
                    if let Ok(_permit) = s.work.operation.try_lock() {
                        if open {
                            match s.work.poll(s.refresh()).await {
                                None => return,
                                Some(Err(e)) => s.model.lock().await.snapshot.errors = vec![e],
                                Some(Ok(())) => {}
                            }
                        }
                        if let Err(e) = s.night().await {
                            s.model.lock().await.snapshot.errors = vec![e]
                        }
                        let _ = s.changed(&connection).await;
                    }
                };
                tokio::select! { _ = &mut stopped => break, _ = work => {} }
            }
        }
    }
    s.wifi_auth.cancel(&s.model).await;
    s.pairing.cancel(&s.model).await;
    // Release the name now so a later session instance can claim it.
    let _ = connection.release_name(BUS_NAME).await;
    Ok(())
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn action_interrupts_periodic_read_but_another_action_is_rejected() {
        let work = Work::default();
        let periodic = work.operation.lock().await;
        let read = async {
            let result = work.poll(std::future::pending::<()>()).await;
            assert!(result.is_none());
            drop(periodic);
        };
        let action = async {
            let guards = work.begin_action().await.unwrap();
            assert!(work.begin_action().await.is_err());
            drop(guards);
        };
        tokio::time::timeout(Duration::from_secs(1), async {
            tokio::join!(biased; read, action);
        })
        .await
        .unwrap();
        assert_eq!(work.poll(async { 42 }).await, Some(42));
    }

    #[test]
    fn synchronize_once_then_only_when_the_effective_transform_changes() {
        let mut model = Model {
            snapshot: QuickSettingsSnapshot::default(),
            settings: QuickSettingsConfig::default(),
            night_synced: false,
            radios: None,
        };
        assert!(model.needs_night_update(NightLight::default()));
        model.night_synced = true;
        model.settings.night_light = NightLightConfig {
            enabled: true,
            temperature: 3200,
            start: Some(1140),
            end: Some(420),
        };
        let before = night_state(&model.settings, 1139);
        assert!(!model.needs_night_update(before));
        let on = night_state(&model.settings, 1140);
        assert!(model.needs_night_update(on));
        model.snapshot.night = on;
        assert!(!model.needs_night_update(night_state(&model.settings, 419)));
        assert!(model.needs_night_update(night_state(&model.settings, 420)));
        model.settings.night_light.temperature = 4100;
        assert!(model.needs_night_update(night_state(&model.settings, 419)));
    }
}
