//! Session environment and desktop-portal activation.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::state::Villain;

const ACTIVATION_KEYS: &[&str] = &[
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_DESKTOP",
    "XDG_SESSION_TYPE",
    "XDG_DATA_DIRS",
    "XDG_CONFIG_DIRS",
    "PATH",
    "XDP_KNAVE_SHELL_BINARY",
    "XDP_KNAVE_ENABLED",
    "DCONF_PROFILE",
    "GSETTINGS_BACKEND",
    "GTK_USE_PORTAL",
];
/// Removes the Wayland socket owned by one Villain process on every exit path.
pub struct SocketCleanup {
    socket: PathBuf,
    lock: PathBuf,
}

impl SocketCleanup {
    pub fn new(socket_name: &OsStr) -> Option<Self> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
        let socket = runtime.join(socket_name);
        let lock = PathBuf::from(format!("{}.lock", socket.display()));
        Some(Self { socket, lock })
    }
}

impl Drop for SocketCleanup {
    fn drop(&mut self) {
        let removed = match fs::symlink_metadata(&self.socket) {
            Ok(metadata) if metadata.file_type().is_socket() => {
                fs::remove_file(&self.socket).is_ok()
            }
            Ok(_) => false,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(_) => false,
        };
        if removed {
            let _ = fs::remove_file(&self.lock);
        }
    }
}

/// Complete the environment inherited by compositor-launched applications.
pub fn prepare_environment(state: &mut Villain) {
    if std::env::var_os("KNAVE_SESSION").as_deref() == Some(OsStr::new("1")) {
        state
            .config
            .environment
            .insert("XDG_CURRENT_DESKTOP".into(), "Knave:Villain".into());
        state
            .config
            .environment
            .insert("XDG_SESSION_DESKTOP".into(), "knave".into());
        for key in [
            "PATH",
            "XDP_KNAVE_SHELL_BINARY",
            "XDP_KNAVE_ENABLED",
            "DCONF_PROFILE",
            "GSETTINGS_BACKEND",
            "GTK_USE_PORTAL",
            "XDG_CONFIG_DIRS",
        ] {
            if let Ok(value) = std::env::var(key) {
                state.config.environment.insert(key.into(), value);
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            let data = PathBuf::from(home).join(".local/share");
            let current = state
                .config
                .environment
                .get("XDG_DATA_DIRS")
                .cloned()
                .or_else(|| std::env::var("XDG_DATA_DIRS").ok())
                .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
            if !current.split(':').any(|entry| Path::new(entry) == data) {
                state.config.environment.insert(
                    "XDG_DATA_DIRS".into(),
                    format!("{}:{current}", data.display()),
                );
            }
        }
    }
    state.config.environment.insert(
        "WAYLAND_DISPLAY".into(),
        state.socket_name.to_string_lossy().into_owned(),
    );
    state.config.environment.remove("WAYLAND_SOCKET");
    if let Some(display) = state.xwayland_display {
        state
            .config
            .environment
            .insert("DISPLAY".into(), format!(":{display}"));
    } else {
        state.config.environment.remove("DISPLAY");
    }

    if let Some(data_dir) = villain_data_dir() {
        let current = state
            .config
            .environment
            .get("XDG_DATA_DIRS")
            .cloned()
            .or_else(|| std::env::var("XDG_DATA_DIRS").ok())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        let data_dir = data_dir.to_string_lossy();
        if !current.split(':').any(|entry| entry == data_dir) {
            state
                .config
                .environment
                .insert("XDG_DATA_DIRS".into(), format!("{data_dir}:{current}"));
        }
    }
}

enum ActivationCommand {
    Run {
        environment: BTreeMap<String, String>,
        restart_portal: bool,
    },
}

/// Keeps session activation off the compositor loop with one bounded request
/// slot. The stop flag lets shutdown cancel a command child before joining.
pub(crate) struct ActivationWorker {
    pending: Arc<(Mutex<Option<ActivationCommand>>, Condvar)>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ActivationWorker {
    pub(crate) fn new() -> Self {
        Self {
            pending: Arc::new((Mutex::new(None), Condvar::new())),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        }
    }

    fn start(&mut self) {
        if self.thread.is_some() {
            return;
        }
        let worker_stop = Arc::clone(&self.stop);
        let worker_pending = Arc::clone(&self.pending);
        self.thread = thread::Builder::new()
            .name("villain-session-activation".into())
            .spawn(move || {
                loop {
                    let command = {
                        let (pending, ready) = &*worker_pending;
                        let mut pending = pending.lock().unwrap();
                        while pending.is_none() && !worker_stop.load(Ordering::Acquire) {
                            pending = ready.wait(pending).unwrap();
                        }
                        if worker_stop.load(Ordering::Acquire) {
                            break;
                        }
                        pending.take()
                    };
                    let Some(command) = command else { continue };
                    match command {
                        ActivationCommand::Run {
                            environment,
                            restart_portal,
                        } => {
                            if worker_stop.load(Ordering::Acquire) {
                                break;
                            }
                            activate_in_background(environment, restart_portal, &worker_stop);
                            if worker_stop.load(Ordering::Acquire) {
                                break;
                            }
                        }
                    }
                }
            })
            .map_err(|error| {
                tracing::warn!(%error, "could not start session activation worker");
            })
            .ok();
    }

    pub(crate) fn submit(&mut self, environment: BTreeMap<String, String>, restart_portal: bool) {
        self.start();
        self.queue(environment, restart_portal);
    }

    fn queue(&self, environment: BTreeMap<String, String>, restart_portal: bool) {
        let (pending, ready) = &*self.pending;
        let mut pending = pending.lock().unwrap();
        // A later XWayland environment update must not cancel login recovery.
        let restart_portal = restart_portal
            || matches!(
                *pending,
                Some(ActivationCommand::Run {
                    restart_portal: true,
                    ..
                })
            );
        *pending = Some(ActivationCommand::Run {
            environment,
            restart_portal,
        });
        ready.notify_one();
    }
}

impl Drop for ActivationWorker {
    fn drop(&mut self) {
        let (pending, ready) = &*self.pending;
        let pending = pending.lock().unwrap();
        self.stop.store(true, Ordering::Release);
        ready.notify_all();
        drop(pending);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Publish Villain's environment to D-Bus/systemd activation.
///
/// This is only called for the TTY backend. A nested development compositor
/// must not replace the host desktop's activation environment.
pub fn activate(state: &mut Villain, restart_portal: bool) {
    let mut environment = activation_environment(state);
    if let Some(profile) = std::env::var_os("KNAVE_GTK_SETTINGS_PROFILE")
        && environment.get("DCONF_PROFILE").map(OsStr::new) == Some(profile.as_os_str())
    {
        let marker = Path::new(&profile).with_extension("activated");
        if let Err(error) = fs::write(marker, state.socket_name.as_encoded_bytes()) {
            tracing::warn!(%error, "could not register GTK policy activation cleanup");
            environment.remove("DCONF_PROFILE");
            environment.remove("GSETTINGS_BACKEND");
            environment.remove("GTK_USE_PORTAL");
            environment.remove("XDG_CONFIG_DIRS");
        }
    }
    state.activation.submit(environment, restart_portal);
}

fn activate_in_background(
    environment: BTreeMap<String, String>,
    restart_portal: bool,
    stop: &AtomicBool,
) {
    run(
        Command::new("systemctl")
            .args(["--user", "import-environment"])
            .args(
                ACTIVATION_KEYS
                    .iter()
                    .filter(|key| environment.contains_key(**key)),
            )
            .envs(&environment),
        "import the Villain systemd activation environment",
        stop,
    );

    let assignments = ACTIVATION_KEYS
        .iter()
        .filter_map(|key| environment.get(*key).map(|value| format!("{key}={value}")));
    if !run(
        Command::new("dbus-update-activation-environment")
            .arg("--systemd")
            .args(assignments)
            .envs(&environment),
        "import the Villain D-Bus activation environment",
        stop,
    ) {
        return;
    }

    if restart_portal {
        if let Ok(target) = std::env::var("KNAVE_SESSION_TARGET")
            && target.starts_with("knave-session@")
            && target.ends_with(".target")
        {
            run(
                Command::new("systemctl").args(["--user", "start", &target]),
                "start the Knave graphical session target",
                stop,
            );
        }
        restart_portals(
            environment
                .get("XDP_KNAVE_ENABLED")
                .is_some_and(|value| value == "1"),
            |action, unit| {
                run(
                    Command::new("systemctl")
                        .args(["--user", action, unit])
                        .envs(&environment),
                    &format!("{action} {unit}"),
                    stop,
                )
            },
        );
    }
}

fn restart_portals(enabled: bool, mut systemctl: impl FnMut(&str, &str) -> bool) {
    const BACKEND: &str = "xdg-desktop-portal-knave.service";
    // GTK is optional. Its absence must not prevent Knave activation.
    systemctl("try-restart", "xdg-desktop-portal-gtk.service");
    if enabled {
        systemctl("reset-failed", BACKEND);
        // Type=dbus makes a blocking restart wait for ownership of the backend name.
        if !systemctl("restart", BACKEND) {
            return;
        }
    }
    systemctl("restart", "xdg-desktop-portal.service");
}

fn activation_environment(state: &Villain) -> BTreeMap<String, String> {
    let mut environment = state.config.environment.clone();
    if let Some(display) = state.xwayland_display {
        environment.insert("DISPLAY".into(), format!(":{display}"));
    } else {
        // An empty value replaces a stale host DISPLAY in both activation
        // environments until Villain's own XWayland is ready.
        environment.insert("DISPLAY".into(), String::new());
    }
    environment
}

fn run(command: &mut Command, purpose: &str, stop: &AtomicBool) -> bool {
    if stop.load(Ordering::Acquire) {
        return false;
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            tracing::warn!(%purpose, "session integration command is not installed");
            return false;
        }
        Err(error) => {
            tracing::warn!(%error, %purpose, "could not run session integration command");
            return false;
        }
    };

    loop {
        if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
            tracing::warn!(%purpose, "session integration cancelled or timed out");
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }

        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                tracing::debug!(%purpose, "session integration succeeded");
                return true;
            }
            Ok(Some(status)) => {
                tracing::warn!(%status, %purpose, "session integration command failed");
                return false;
            }
            Ok(None) => thread::sleep(Duration::from_millis(25)),
            Err(error) => {
                tracing::warn!(%error, %purpose, "could not wait for session integration command");
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

fn villain_data_dir() -> Option<PathBuf> {
    if let Some(path) = option_env!("VILLAIN_DATA_DIR") {
        let path = PathBuf::from(path);
        if has_portal_config(&path) {
            return Some(path);
        }
    }

    if let Ok(executable) = std::env::current_exe()
        && let Some(prefix) = executable.parent().and_then(Path::parent)
    {
        let path = prefix.join("share");
        if has_portal_config(&path) {
            return Some(path);
        }
    }

    if cfg!(debug_assertions) {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("share");
        if has_portal_config(&path) {
            return Some(path);
        }
    }
    None
}

fn has_portal_config(path: &Path) -> bool {
    path.join("xdg-desktop-portal/villain-portals.conf")
        .is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xwayland_update_preserves_pending_login_restart() {
        let worker = ActivationWorker::new();
        worker.queue(BTreeMap::new(), true);
        let latest = BTreeMap::from([("DISPLAY".into(), ":42".into())]);
        worker.queue(latest.clone(), false);
        let Some(ActivationCommand::Run {
            environment,
            restart_portal,
        }) = worker.pending.0.lock().unwrap().take()
        else {
            panic!("lost login request")
        };
        assert_eq!(environment, latest);
        assert!(restart_portal);
    }

    #[test]
    fn activation_orders_backend_before_broker() {
        let mut calls = Vec::new();
        restart_portals(true, |action, unit| {
            println!("mock systemctl --user {action} {unit}");
            calls.push(format!("{action} {unit}"));
            !unit.contains("gtk")
        });
        assert_eq!(
            calls,
            [
                "try-restart xdg-desktop-portal-gtk.service",
                "reset-failed xdg-desktop-portal-knave.service",
                "restart xdg-desktop-portal-knave.service",
                "restart xdg-desktop-portal.service",
            ]
        );
    }

    #[test]
    fn failed_backend_leaves_broker_alone() {
        restart_portals(true, |_, unit| {
            assert_ne!(unit, "xdg-desktop-portal.service");
            false
        });
    }

    #[test]
    fn disabled_backend_is_not_started() {
        restart_portals(false, |_, unit| {
            assert!(!unit.contains("knave"));
            true
        });
    }

    #[test]
    fn command_failure_is_observable() {
        let stop = AtomicBool::new(false);
        assert!(!run(&mut Command::new("/bin/false"), "nonzero", &stop));
        assert!(!run(
            &mut Command::new("/nonexistent/knave-test"),
            "missing",
            &stop
        ));
        assert!(run(&mut Command::new("/bin/true"), "success", &stop));
    }

    #[test]
    fn shipped_portal_configuration_selects_gtk() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("share");
        assert!(has_portal_config(&path));
        let contents =
            std::fs::read_to_string(path.join("xdg-desktop-portal/villain-portals.conf")).unwrap();
        assert!(contents.contains("[preferred]"));
        assert!(contents.contains("default=gtk"));
    }
}
