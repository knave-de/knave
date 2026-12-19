//! The service against a private session bus with a fake notification
//! daemon, a `file://` release site and a stub installer. Everything the
//! real flow does runs except the network and `pkexec`.
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::sync::{oneshot, watch};
use zbus::{fdo, interface, message::Header, zvariant::OwnedValue};

use super::{
    check::Endpoints,
    schedule::Timing,
    service::{Settings, Worker},
    state::StateDir,
};
use crate::quick_settings::test_bus::PrivateBus;

#[derive(Clone, Debug)]
struct Seen {
    id: u32,
    replaces: u32,
    summary: String,
    actions: Vec<String>,
    sender: String,
}

#[derive(Clone, Default)]
struct Daemon {
    seen: Arc<Mutex<Vec<Seen>>>,
}

#[interface(name = "org.freedesktop.Notifications")]
impl Daemon {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        _app: &str,
        replaces_id: u32,
        _icon: &str,
        summary: &str,
        _body: &str,
        actions: Vec<String>,
        _hints: HashMap<String, OwnedValue>,
        _timeout: i32,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<u32> {
        let mut seen = self.seen.lock().unwrap();
        let id = if replaces_id != 0 {
            replaces_id
        } else {
            seen.len() as u32 + 100
        };
        seen.push(Seen {
            id,
            replaces: replaces_id,
            summary: summary.to_owned(),
            actions,
            sender: header.sender().unwrap().to_string(),
        });
        Ok(id)
    }
}

struct Fixture {
    _bus: PrivateBus,
    directory: tempfile::TempDir,
    daemon: Daemon,
    daemon_connection: zbus::Connection,
    enable: watch::Sender<bool>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
    state: StateDir,
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

impl Fixture {
    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    fn url(&self, name: &str) -> String {
        format!("file://{}", self.path(name).display())
    }

    /// An installed `release` on `channel` and the published stable version.
    async fn start(record: &str, stable: &str, installer_exit: i32) -> Self {
        let bus = PrivateBus::new();
        let daemon = Daemon::default();
        let daemon_connection = zbus::connection::Builder::address(bus.address.as_str())
            .unwrap()
            .name("org.freedesktop.Notifications")
            .unwrap()
            .serve_at("/org/freedesktop/Notifications", daemon.clone())
            .unwrap()
            .build()
            .await
            .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let mut fixture = Self {
            _bus: bus,
            directory,
            daemon,
            daemon_connection,
            enable: watch::channel(true).0,
            stop: None,
            task: None,
            state: StateDir::at(PathBuf::new()),
        };
        write(&fixture.path("record"), record);
        write(&fixture.path("site/releases/stable"), stable);
        write(
            &fixture.path("site/install.sh"),
            &format!(
                "echo \"$@\" > {}\nexit {installer_exit}\n",
                fixture.path("installer-args").display()
            ),
        );
        fixture.state = StateDir::at(fixture.path("state/knave"));
        fixture.launch(true);
        fixture
    }

    fn launch(&mut self, enabled: bool) {
        let (enable, enabled_rx) = watch::channel(enabled);
        self.enable = enable;
        let (stop, stopped) = oneshot::channel();
        let worker = Worker::new(
            Settings {
                record_path: self.path("record"),
                state: self.state.clone(),
                endpoints: Endpoints {
                    stable: self.url("site/releases/stable"),
                    nightly: self.url("site/nightly.toml"),
                    installer: self.url("site/install.sh"),
                },
                timing: Timing {
                    initial: Duration::from_millis(100),
                    interval: Duration::from_millis(150),
                    retry_base: Duration::from_millis(150),
                },
                bus_address: Some(self._bus.address.clone()),
            },
            enabled_rx,
        );
        self.stop = Some(stop);
        self.task = Some(tokio::spawn(worker.run(stopped)));
    }

    async fn shut_down(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.take() {
            tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .expect("the worker stops promptly")
                .unwrap();
        }
    }

    fn summaries(&self) -> Vec<String> {
        self.daemon
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|seen| seen.summary.clone())
            .collect()
    }

    async fn wait_for(&self, what: &str, done: impl Fn(&[Seen]) -> bool) -> Vec<Seen> {
        for _ in 0..300 {
            let seen = self.daemon.seen.lock().unwrap().clone();
            if done(&seen) {
                return seen;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for {what}: {:?}", self.summaries());
    }

    async fn click_update(&self, offer: &Seen) {
        self.daemon_connection
            .emit_signal(
                Some(offer.sender.as_str()),
                "/org/freedesktop/Notifications",
                "org.freedesktop.Notifications",
                "ActionInvoked",
                &(offer.id, "update"),
            )
            .await
            .unwrap();
    }
}

const USER_STABLE: &str = "release=0.0.1\nchannel=stable\nmode=user\nsession=yes\n";

#[tokio::test(flavor = "current_thread")]
async fn announces_once_then_updates_on_click_and_reports_the_result() {
    let mut fixture = Fixture::start(USER_STABLE, "0.0.2\n", 0).await;
    let seen = fixture.wait_for("the offer", |seen| !seen.is_empty()).await;
    assert_eq!(seen[0].summary, "Knave 0.0.2 is available");
    assert_eq!(seen[0].actions, ["update", "Update"]);
    assert_eq!(fixture.state.announced().as_deref(), Some("0.0.2"));

    // Several more check intervals pass without a second announcement.
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(fixture.summaries(), ["Knave 0.0.2 is available"]);

    fixture.click_update(&seen[0]).await;
    let seen = fixture.wait_for("the result", |seen| seen.len() >= 3).await;
    assert_eq!(seen[1].summary, "Updating Knave…");
    assert_eq!(seen[1].replaces, 0);
    assert_eq!(
        seen[2].summary,
        "Knave 0.0.2 installed — log out and back in to finish"
    );
    assert_eq!(
        seen[2].replaces, seen[1].id,
        "the result replaces the progress"
    );
    assert_eq!(
        fs::read_to_string(fixture.path("installer-args"))
            .unwrap()
            .trim(),
        "--user --yes --stable"
    );
    fixture.shut_down().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_installer_is_reported_as_a_failure() {
    let mut fixture = Fixture::start(USER_STABLE, "0.0.2", 7).await;
    let seen = fixture.wait_for("the offer", |s| !s.is_empty()).await;
    fixture.click_update(&seen[0]).await;
    let seen = fixture.wait_for("the result", |s| s.len() >= 3).await;
    assert_eq!(seen[2].summary, "Knave update failed");
    fixture.shut_down().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_second_click_while_updating_starts_nothing_more() {
    let mut fixture = Fixture::start(USER_STABLE, "0.0.2", 0).await;
    let seen = fixture.wait_for("the offer", |s| !s.is_empty()).await;
    fixture.click_update(&seen[0]).await;
    fixture.click_update(&seen[0]).await;
    fixture.wait_for("the result", |s| s.len() >= 3).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.summaries().len(), 3);
    fixture.shut_down().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_newer_release_replaces_the_pending_offer_and_a_restart_does_not_repeat_it() {
    let mut fixture = Fixture::start(USER_STABLE, "0.0.2", 0).await;
    let first = fixture.wait_for("the offer", |s| !s.is_empty()).await;
    write(&fixture.path("site/releases/stable"), "0.0.3\n");
    let seen = fixture.wait_for("the newer offer", |s| s.len() >= 2).await;
    assert_eq!(seen[1].summary, "Knave 0.0.3 is available");
    assert_eq!(seen[1].replaces, first[0].id);
    fixture.shut_down().await;

    // A new session (same state directory) does not announce 0.0.3 again.
    fixture.daemon.seen.lock().unwrap().clear();
    fixture.launch(true);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(fixture.summaries().is_empty(), "{:?}", fixture.summaries());
    fixture.shut_down().await;
}

#[tokio::test(flavor = "current_thread")]
async fn nothing_is_announced_when_installed_is_current_or_checks_are_off() {
    let mut fixture = Fixture::start(USER_STABLE, "0.0.1", 0).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(fixture.summaries().is_empty());
    fixture.shut_down().await;

    let mut fixture = Fixture::start(USER_STABLE, "0.0.2", 0).await;
    fixture.shut_down().await;
    fixture.launch(false);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        fixture.summaries().is_empty(),
        "disabled checks must stay quiet"
    );
    // A reload that turns checks on starts them.
    fixture.enable.send_replace(true);
    fixture
        .wait_for("the offer after enabling", |s| !s.is_empty())
        .await;
    // And turning them off again cancels the schedule.
    fixture.enable.send_replace(false);
    write(&fixture.path("site/releases/stable"), "0.0.9\n");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(fixture.summaries().len(), 1);
    fixture.shut_down().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_missing_nightly_manifest_is_quiet_and_a_failing_fetch_backs_off() {
    // Nightly install: the manifest does not exist, so curl fails with a file
    // error, which backs off but announces nothing and never panics.
    let nightly = "release=0.0.1-nightly.20261219.1\nchannel=nightly\n\
        date=2026-12-19T19:45:24Z\nmode=user\n";
    let mut fixture = Fixture::start(nightly, "unused", 0).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(fixture.summaries().is_empty());
    // Publishing it later produces the offer.
    write(
        &fixture.path("site/nightly.toml"),
        "[release]\nversion = \"0.0.1-nightly.20261220.3\"\ndate = \"2026-12-20T00:12:34Z\"\n",
    );
    let seen = fixture
        .wait_for("the nightly offer", |s| !s.is_empty())
        .await;
    assert_eq!(
        seen[0].summary,
        "Knave 0.0.1-nightly.20261220.3 is available"
    );
    fixture.click_update(&seen[0]).await;
    fixture.wait_for("the result", |s| s.len() >= 3).await;
    assert_eq!(
        fs::read_to_string(fixture.path("installer-args"))
            .unwrap()
            .trim(),
        "--user --yes --nightly"
    );
    fixture.shut_down().await;
}
