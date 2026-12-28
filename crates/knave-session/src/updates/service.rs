//! The session's update service: a periodic check, one notification per
//! release, and the update that notification's action starts.
//!
//! One thread with a current-thread runtime owns everything. While checks
//! are off and nothing is pending it waits on two channels and holds no
//! timer or bus connection. Stopping the service cancels an in-flight check
//! and joins the thread; an installer that is already running is left to
//! finish (see [`install::run`]).
use std::{collections::HashMap, pin::Pin, sync::Arc, thread::JoinHandle, time::Duration};

use futures_util::StreamExt;
use knave_config::Config;
use tokio::{
    sync::{oneshot, watch},
    task::JoinHandle as TaskHandle,
    time::Instant,
};
use zbus::{Connection, MatchRule, MessageStream, zvariant::Value};

use super::{
    UpdateError,
    check::{self, Endpoints, Latest},
    cli::run_installer,
    install::{Finish, Output},
    record::{self, InstallRecord, Search},
    schedule::{Schedule, Timing, random_unit},
    state::StateDir,
    version::should_announce,
};

const NOTIFICATIONS_INTERFACE: &str = "org.freedesktop.Notifications";
const NOTIFICATIONS_PATH: &str = "/org/freedesktop/Notifications";
const APP_NAME: &str = "Knave";
const DESKTOP_ENTRY: &str = "knave";
const UPDATE_ACTION: &str = "update";
const SIGNAL_QUEUE: usize = 16;
const BUS_TIMEOUT: Duration = Duration::from_secs(2);
const THREAD_NAME: &str = "knave-updates";

/// Turns checks on or off after a configuration reload.
#[derive(Clone)]
pub struct Control(Arc<watch::Sender<bool>>);

impl Control {
    pub fn set_enabled(&self, enabled: bool) {
        self.0.send_replace(enabled);
    }
}

/// Dropping the service stops it and joins its thread.
pub struct UpdateService {
    stop: Option<oneshot::Sender<()>>,
    control: Control,
    thread: Option<JoinHandle<()>>,
}

impl UpdateService {
    /// Starts the service when this Knave has an install record; a
    /// development build has none and gets no service.
    pub fn start(config: &Config) -> Option<Self> {
        let record_path = match Search::from_environment().locate() {
            Ok(Some((path, _))) => path,
            Ok(None) => return None,
            Err(error) => {
                eprintln!("knave-session: update checks unavailable: {error}");
                return None;
            }
        };
        let state = match StateDir::from_environment() {
            Ok(state) => state,
            Err(error) => {
                eprintln!("knave-session: update checks unavailable: {error}");
                return None;
            }
        };
        let (enabled, enabled_rx) = watch::channel(config.updates.check);
        let (stop, stopped) = oneshot::channel();
        let settings = Settings {
            record_path,
            state,
            endpoints: Endpoints::from_environment(),
            timing: Timing::from_environment(),
            bus_address: None,
        };
        let thread = std::thread::Builder::new()
            .name(THREAD_NAME.into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        eprintln!("knave-session: update checks unavailable: {error}");
                        return;
                    }
                };
                runtime.block_on(Worker::new(settings, enabled_rx).run(stopped));
                runtime.shutdown_timeout(Duration::from_secs(1));
            })
            .inspect_err(|error| {
                eprintln!("knave-session: update checks unavailable: {error}");
            })
            .ok()?;
        Some(Self {
            stop: Some(stop),
            control: Control(Arc::new(enabled)),
            thread: Some(thread),
        })
    }

    pub fn control(&self) -> Control {
        self.control.clone()
    }
}

impl Drop for UpdateService {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A pending "update available" notification.
struct Offer {
    id: u32,
    version: String,
}

struct Running {
    task: TaskHandle<Outcome>,
    progress: u32,
    version: String,
}

enum Outcome {
    Installed,
    Cancelled,
    Failed,
    Busy,
}

/// The session-bus connection and its notification signals, held only while
/// an offer or an update needs them.
struct Bus {
    connection: Connection,
    signals: MessageStream,
}

type CheckFuture = Pin<Box<dyn Future<Output = Result<Option<Found>, UpdateError>> + Send>>;

struct Found {
    record: InstallRecord,
    latest: Latest,
}

/// Everything that varies between production and tests.
pub(super) struct Settings {
    pub record_path: std::path::PathBuf,
    pub state: StateDir,
    pub endpoints: Endpoints,
    pub timing: Timing,
    /// A private bus for tests; production uses the session bus.
    pub bus_address: Option<String>,
}

pub(super) struct Worker {
    record_path: std::path::PathBuf,
    endpoints: Endpoints,
    state: StateDir,
    bus_address: Option<String>,
    schedule: Schedule,
    enabled: watch::Receiver<bool>,
    next_check: Option<Instant>,
    check: Option<CheckFuture>,
    bus: Option<Bus>,
    offer: Option<Offer>,
    running: Option<Running>,
    last_logged: Option<String>,
}

impl Worker {
    pub(super) fn new(settings: Settings, enabled: watch::Receiver<bool>) -> Self {
        Self {
            record_path: settings.record_path,
            endpoints: settings.endpoints,
            state: settings.state,
            bus_address: settings.bus_address,
            schedule: Schedule::new(settings.timing),
            enabled,
            next_check: None,
            check: None,
            bus: None,
            offer: None,
            running: None,
            last_logged: None,
        }
    }

    pub(super) async fn run(mut self, mut stopped: oneshot::Receiver<()>) {
        if *self.enabled.borrow_and_update() {
            self.next_check = Some(Instant::now() + self.schedule.first(random_unit()));
        }
        loop {
            tokio::select! {
                _ = &mut stopped => break,
                changed = self.enabled.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    self.apply_enabled();
                }
                _ = wait_until(self.next_check), if self.check.is_none() => {
                    self.next_check = None;
                    self.check = Some(self.begin_check());
                }
                result = poll_check(&mut self.check), if self.check.is_some() => {
                    self.check = None;
                    self.checked(result).await;
                }
                message = next_signal(&mut self.bus), if self.bus.is_some() => {
                    match message {
                        Some(Ok(message)) => self.signal(&message).await,
                        Some(Err(error)) => {
                            self.log(format!("notification signals failed: {error}"));
                            self.bus = None;
                            // The offer's button is gone with the connection.
                            self.offer = None;
                        }
                        None => {
                            self.bus = None;
                            self.offer = None;
                        }
                    }
                }
                outcome = poll_update(&mut self.running), if self.running.is_some() => {
                    if let Some(running) = self.running.take() {
                        self.finished(running, outcome).await;
                    }
                }
            }
        }
        // A cancelled check kills its curl. A running installer is abandoned,
        // not killed: its task is detached when the runtime shuts down.
    }

    /// Reload: off cancels the check and its timer; on starts over.
    fn apply_enabled(&mut self) {
        if *self.enabled.borrow_and_update() {
            if self.check.is_none() && self.next_check.is_none() {
                self.next_check = Some(Instant::now() + self.schedule.first(random_unit()));
            }
        } else {
            self.next_check = None;
            self.check = None;
        }
    }

    /// The record is read again for every check so an update installed by
    /// `knave update` or another session is taken into account.
    fn begin_check(&self) -> CheckFuture {
        let path = self.record_path.clone();
        let endpoints = self.endpoints.clone();
        Box::pin(async move {
            let record = record::read(&path)?;
            Ok(check::latest(&record, &endpoints)
                .await?
                .map(|latest| Found { record, latest }))
        })
    }

    async fn checked(&mut self, result: Result<Option<Found>, UpdateError>) {
        let delay = match result {
            Ok(found) => {
                self.last_logged = None;
                let announced = match found {
                    Some(found) => self.consider(found).await,
                    None => true,
                };
                if announced {
                    self.schedule.after_success(random_unit())
                } else {
                    self.schedule.after_failure(random_unit())
                }
            }
            Err(error) => {
                self.log(format!("update check failed: {error}"));
                self.schedule.after_failure(random_unit())
            }
        };
        if *self.enabled.borrow() {
            self.next_check = Some(Instant::now() + delay);
        }
    }

    /// Announces a newer release once. Returns false when delivery failed
    /// and the check should be retried with backoff.
    async fn consider(&mut self, found: Found) -> bool {
        let version = found.latest.version.clone();
        if !found.latest.is_newer_than(&found.record)
            || !should_announce(self.state.announced().as_deref(), &version)
        {
            return true;
        }
        let replaces = self.offer.as_ref().map_or(0, |offer| offer.id);
        let sent = async {
            let bus = self.ensure_bus().await?;
            notify(
                &bus.connection,
                replaces,
                &format!("Knave {version} is available"),
                "",
                &[UPDATE_ACTION, "Update"],
                0,
            )
            .await
            .map_err(|error| error.to_string())
        }
        .await;
        match sent {
            Ok(id) => {
                if let Err(error) = self.state.record_announced(&version) {
                    self.log(format!("could not remember the announcement: {error}"));
                }
                self.offer = Some(Offer { id, version });
                true
            }
            Err(error) => {
                self.log(format!("could not announce the update: {error}"));
                self.release_bus_if_idle();
                false
            }
        }
    }

    async fn signal(&mut self, message: &zbus::Message) {
        let header = message.header();
        let body = message.body();
        match header.member().map(|member| member.as_str()) {
            Some("ActionInvoked") => {
                if let Ok((id, key)) = body.deserialize::<(u32, String)>()
                    && key == UPDATE_ACTION
                    && self.offer.as_ref().is_some_and(|offer| offer.id == id)
                    && self.running.is_none()
                    && let Some(offer) = self.offer.take()
                {
                    self.start_update(offer.version).await;
                }
            }
            Some("NotificationClosed") => {
                if let Ok((id, _)) = body.deserialize::<(u32, u32)>()
                    && self.offer.as_ref().is_some_and(|offer| offer.id == id)
                    && self.running.is_none()
                {
                    // Dismissed: the version stays announced, nothing is pending.
                    self.offer = None;
                    self.release_bus_if_idle();
                }
            }
            _ => {}
        }
    }

    async fn start_update(&mut self, version: String) {
        let progress = match self.ensure_bus().await {
            Ok(bus) => notify(
                &bus.connection,
                0,
                "Updating Knave…",
                &format!("Installing {version}. Keep working; this can take a few minutes."),
                &[],
                0,
            )
            .await
            .unwrap_or(0),
            Err(_) => 0,
        };
        let record_path = self.record_path.clone();
        let endpoints = self.endpoints.clone();
        let state = self.state.clone();
        let task = tokio::spawn(async move { perform(&record_path, &endpoints, &state).await });
        self.running = Some(Running {
            task,
            progress,
            version,
        });
    }

    async fn finished(
        &mut self,
        running: Running,
        outcome: Result<Outcome, tokio::task::JoinError>,
    ) {
        let outcome = outcome.unwrap_or_else(|error| {
            self.log(format!("the update task failed: {error}"));
            Outcome::Failed
        });
        let (summary, body) = match outcome {
            Outcome::Installed => (
                format!(
                    "Knave {} installed — log out and back in to finish",
                    running.version
                ),
                String::new(),
            ),
            Outcome::Cancelled => ("Knave update cancelled".to_owned(), String::new()),
            Outcome::Busy => (
                "Knave update failed".to_owned(),
                "Another update is already running.".to_owned(),
            ),
            Outcome::Failed => (
                "Knave update failed".to_owned(),
                "Run `knave update` in a terminal to see why.".to_owned(),
            ),
        };
        let sent = async {
            let bus = self.ensure_bus().await?;
            notify(&bus.connection, running.progress, &summary, &body, &[], -1)
                .await
                .map_err(|error| error.to_string())
        }
        .await;
        if let Err(error) = sent {
            self.log(format!("could not report the update result: {error}"));
        }
        self.release_bus_if_idle();
    }

    async fn ensure_bus(&mut self) -> Result<&Bus, String> {
        if self
            .bus
            .as_ref()
            .is_none_or(|bus| bus.connection.is_closed())
        {
            self.bus = Some(
                connect(self.bus_address.as_deref())
                    .await
                    .map_err(|error| error.to_string())?,
            );
        }
        Ok(self.bus.as_ref().expect("connected above"))
    }

    fn release_bus_if_idle(&mut self) {
        if self.offer.is_none() && self.running.is_none() {
            self.bus = None;
        }
    }

    /// Repeated identical failures (an offline machine) are logged once.
    fn log(&mut self, message: String) {
        if self.last_logged.as_ref() != Some(&message) {
            eprintln!("knave-session: {message}");
            self.last_logged = Some(message);
        }
    }
}

async fn wait_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

async fn poll_check(check: &mut Option<CheckFuture>) -> Result<Option<Found>, UpdateError> {
    match check {
        Some(check) => check.await,
        None => std::future::pending().await,
    }
}

async fn poll_update(running: &mut Option<Running>) -> Result<Outcome, tokio::task::JoinError> {
    match running {
        Some(running) => (&mut running.task).await,
        None => std::future::pending().await,
    }
}

async fn next_signal(bus: &mut Option<Bus>) -> Option<zbus::Result<zbus::Message>> {
    match bus {
        Some(bus) => bus.signals.next().await,
        None => std::future::pending().await,
    }
}

async fn connect(address: Option<&str>) -> zbus::Result<Bus> {
    let builder = match address {
        Some(address) => zbus::connection::Builder::address(address)?,
        None => zbus::connection::Builder::session()?,
    };
    let connection = builder.method_timeout(BUS_TIMEOUT).build().await?;
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(NOTIFICATIONS_INTERFACE)?
        .path(NOTIFICATIONS_PATH)?
        .build();
    let signals = MessageStream::for_match_rule(rule, &connection, Some(SIGNAL_QUEUE)).await?;
    Ok(Bus {
        connection,
        signals,
    })
}

/// `replaces` updates a live notification in place; 0 shows a new one.
async fn notify(
    connection: &Connection,
    replaces: u32,
    summary: &str,
    body: &str,
    actions: &[&str],
    timeout_ms: i32,
) -> zbus::Result<u32> {
    let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
    hints.insert("desktop-entry", Value::from(DESKTOP_ENTRY));
    let reply = connection
        .call_method(
            Some(NOTIFICATIONS_INTERFACE),
            NOTIFICATIONS_PATH,
            Some(NOTIFICATIONS_INTERFACE),
            "Notify",
            &(
                APP_NAME,
                replaces,
                "knave",
                summary,
                body,
                actions.to_vec(),
                hints,
                timeout_ms,
            ),
        )
        .await?;
    reply.body().deserialize::<u32>()
}

/// Runs one update under the cross-process lock and classifies the result.
/// The installer's last lines go to the journal.
async fn perform(
    record_path: &std::path::Path,
    endpoints: &Endpoints,
    state: &StateDir,
) -> Outcome {
    let record = match record::read(record_path) {
        Ok(record) => record,
        Err(error) => {
            eprintln!("knave-session: update failed: {error}");
            return Outcome::Failed;
        }
    };
    match run_installer(&record, endpoints, state, Output::Captured).await {
        Ok(run) => match run.finish {
            Finish::Installed => {
                eprintln!("knave-session: Knave update installed");
                Outcome::Installed
            }
            Finish::Cancelled => {
                eprintln!("knave-session: Knave update cancelled at the authorization prompt");
                Outcome::Cancelled
            }
            Finish::Failed(code) => {
                eprintln!("knave-session: installer failed ({code:?}); last output:");
                for line in &run.tail {
                    eprintln!("knave-session:   {line}");
                }
                Outcome::Failed
            }
        },
        Err(UpdateError::Busy) => Outcome::Busy,
        Err(error) => {
            eprintln!("knave-session: update failed: {error}");
            Outcome::Failed
        }
    }
}
