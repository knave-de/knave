//! Reload-driven wallpaper assignment. The session keeps one wallpaper
//! child per configured output and reconciles them with the effective wallpaper (the
//! configured image or the active theme's default) after each successful
//! desktop reload: a new assignment spawns the process, a
//! cleared one stops it, and image or fit changes on a running process
//! stay entirely the shell's own reload handling.

use std::{
    env,
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use knave_config::{Config, ConfigDocument, DataDirectories, WallpaperFit};
use knave_desktop_api::{
    DesktopEvent, DesktopSubscription, SOCKET_ENVIRONMENT_VARIABLE, SubscriptionCancel,
    socket_path_for_display,
};

use crate::{ManagedChild, SessionDisplay, SessionError, gtk_settings::PolicyReloader};

const INITIAL_BACKOFF: Duration = Duration::from_millis(250);
const MAX_BACKOFF: Duration = Duration::from_secs(5);

/// A wallpaper assignment freshly read from configuration; `None` unassigns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Assignment {
    image: String,
    fit: WallpaperFit,
}

/// The session-owned wallpaper children. Spawning and stopping serialize
/// through the slot so the supervisor loop, the assignment thread, and
/// shutdown always agree on the live process.
pub(super) struct AssignmentSlot {
    executable: PathBuf,
    settings_profile: Option<PathBuf>,
    gtk_config_dirs: Option<std::ffi::OsString>,
    children: Mutex<Vec<ManagedChild>>,
    cancel: Mutex<Option<SubscriptionCancel>>,
    stopped: AtomicBool,
    display: Mutex<SessionDisplay>,
}

impl AssignmentSlot {
    pub(super) fn new(
        executable: PathBuf,
        settings_profile: Option<PathBuf>,
        gtk_config_dirs: Option<std::ffi::OsString>,
    ) -> Self {
        Self {
            executable,
            settings_profile,
            gtk_config_dirs,
            children: Mutex::new(Vec::new()),
            cancel: Mutex::new(None),
            stopped: AtomicBool::new(false),
            display: Mutex::new(SessionDisplay::default()),
        }
    }

    /// Records the compositor display the subscription follows. A compositor
    /// restart may return a different display; the next reconnect picks it
    /// up.
    pub(super) fn retarget(&self, display: &SessionDisplay) {
        *self.display.lock().unwrap() = display.clone();
    }

    fn current_display(&self) -> SessionDisplay {
        self.display.lock().unwrap().clone()
    }

    /// Spawns per the startup or shell-respawn configuration; an unassigned
    /// configuration leaves the slot empty. Spawn failures abort the
    /// procedure, exactly like the other shell roles.
    pub(super) fn reset(
        &self,
        config: &Config,
        display: &SessionDisplay,
    ) -> Result<(), SessionError> {
        if self.stopped.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.stop_children();
        let desired = config
            .effective_wallpaper(&DataDirectories::from_environment())
            .map(|effective| Assignment {
                image: effective.image,
                fit: config.shell.wallpaper.fit,
            });
        self.apply(config, display, desired.as_ref())
    }

    /// Applies a reconciliation result: spawn on a new assignment, stop on
    /// a cleared one, and neither when the assignment already matches.
    /// Spawn failures leave the slot empty so the next reload event retries.
    pub(super) fn apply(
        &self,
        config: &Config,
        display: &SessionDisplay,
        desired: Option<&Assignment>,
    ) -> Result<(), SessionError> {
        let mut assigned = self.children.lock().unwrap();
        if self.stopped.load(Ordering::SeqCst) {
            return Ok(());
        }
        let Some(request) = desired else {
            let mut children = std::mem::take(&mut *assigned);
            drop(assigned);
            crate::terminate_children(&mut children);
            return Ok(());
        };
        let mut spawn_config = config.clone();
        spawn_config.shell.wallpaper.image = Some(request.image.clone());
        spawn_config.shell.wallpaper.fit = request.fit;
        // Live surfaces reload themselves. A later retry needs the new image too.
        if !assigned.is_empty() {
            for managed in assigned.iter_mut() {
                managed.command = crate::shell_command(
                    &spawn_config,
                    managed.role,
                    &display.name,
                    &self.executable,
                    self.settings_profile.as_deref(),
                    self.gtk_config_dirs.as_deref(),
                );
            }
            return Ok(());
        }
        let roles: &[&str] = if display.has_secondary {
            &["wallpaper", "wallpaper-secondary"]
        } else {
            &["wallpaper"]
        };
        for role in roles {
            match crate::spawn_shell(
                &spawn_config,
                role,
                &display.name,
                &self.executable,
                self.settings_profile.as_deref(),
                self.gtk_config_dirs.as_deref(),
            ) {
                Ok(child) => assigned.push(child),
                Err(error) => {
                    crate::terminate_children(&mut assigned);
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    pub(super) fn poll(&self, restart: bool) {
        for managed in self.children.lock().unwrap().iter_mut() {
            managed.poll(restart);
        }
    }

    /// Blocks further reconciliation, disconnects the subscription, and
    /// stops the live child. Safe to call repeatedly and alongside a
    /// concurrent reconcile, which then observes the stopped state.
    pub(super) fn shutdown(&self) {
        crate::terminate_children(&mut self.take_for_shutdown());
    }

    pub(super) fn take_for_shutdown(&self) -> Vec<ManagedChild> {
        self.stopped.store(true, Ordering::SeqCst);
        if let Some(cancel) = self.cancel.lock().unwrap().take() {
            let _ = cancel.cancel();
        }
        self.take_children()
    }

    pub(super) fn take_children(&self) -> Vec<ManagedChild> {
        std::mem::take(&mut *self.children.lock().unwrap())
    }

    fn stop_children(&self) {
        crate::terminate_children(&mut self.take_children());
    }

    #[cfg(test)]
    fn pid(&self) -> Option<u32> {
        self.children
            .lock()
            .unwrap()
            .first()
            .and_then(|managed| managed.child.as_ref().map(std::process::Child::id))
    }
}

/// The assignment thread is process-scoped: subscription breaks reconnect
/// with the same backoff as the shell's reload worker, while the slot's
/// stopped flag and revoke handle end the loop at shutdown. The thread
/// resolves the desktop socket itself: the session process environment does
/// not carry the compositor display its children receive.
pub(super) fn thread(
    config: Config,
    runtime: PathBuf,
    slot: Arc<AssignmentSlot>,
    gtk_policy: PolicyReloader,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("knave-wallpaper-assignment".into())
        .spawn(move || serve(config, runtime, slot, gtk_policy))
        .expect("wallpaper assignment thread spawns")
}

/// Resolves the desktop socket the way clients do, but with the compositor
/// display known to the session instead of from the environment.
fn subscription_address(runtime: &Path, display: &str) -> PathBuf {
    if let Some(override_path) = env::var_os(SOCKET_ENVIRONMENT_VARIABLE) {
        return override_path.into();
    }
    socket_path_for_display(runtime.as_os_str(), OsStr::new(display))
}

fn serve(config: Config, runtime: PathBuf, slot: Arc<AssignmentSlot>, gtk_policy: PolicyReloader) {
    let mut backoff = INITIAL_BACKOFF;
    let mut last_error: Option<String> = None;
    loop {
        if slot.stopped.load(Ordering::SeqCst) {
            return;
        }
        let socket = subscription_address(&runtime, &slot.current_display().name);
        let connection: Result<(), String> = (|| {
            let mut subscription =
                DesktopSubscription::connect_to_path(&socket).map_err(|error| error.to_string())?;
            let cancel = subscription
                .cancel_handle()
                .map_err(|error| error.to_string())?;
            *slot.cancel.lock().unwrap() = Some(cancel);
            loop {
                if matches!(
                    subscription
                        .next_event()
                        .map_err(|error| error.to_string())?,
                    DesktopEvent::ConfigurationReloaded
                ) {
                    match load_reloaded_config() {
                        Ok(reloaded) => {
                            let desired = reloaded
                                .effective_wallpaper(&DataDirectories::from_environment())
                                .map(|effective| Assignment {
                                    image: effective.image,
                                    fit: effective.fit,
                                });
                            if let Err(error) =
                                slot.apply(&config, &slot.current_display(), desired.as_ref())
                            {
                                eprintln!(
                                    "knave-session: wallpaper assignment: {error}; retrying at the next reload"
                                );
                            }
                            if let Err(error) =
                                gtk_policy.update(reloaded.effective_gtk_button_layout())
                            {
                                eprintln!(
                                    "knave-session: GTK window-controls policy reload failed: {error}; keeping the current policy"
                                );
                            }
                        }
                        Err(error) => eprintln!(
                            "knave-session: configuration reload: {error}; keeping the current assignment and GTK policy"
                        ),
                    }
                }
                backoff = INITIAL_BACKOFF;
                last_error = None;
            }
        })();
        *slot.cancel.lock().unwrap() = None;
        if slot.stopped.load(Ordering::SeqCst) {
            return;
        }
        if let Err(error) = connection {
            let message = format!("desktop subscription unavailable: {error}");
            if last_error.as_ref() != Some(&message) {
                eprintln!("knave-session: wallpaper assignment: {message}");
                last_error = Some(message);
            }
        }
        thread::sleep(backoff);
        backoff = backoff.saturating_mul(2).min(MAX_BACKOFF);
    }
}

/// Reads the canonical configuration after a reload event. Read or validation
/// failures keep the current wallpaper assignment and GTK policy.
fn load_reloaded_config() -> Result<Config, String> {
    let path = ConfigDocument::default_path().map_err(|error| error.to_string())?;
    let document = ConfigDocument::load(path).map_err(|error| error.to_string())?;
    Ok(document.config().clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, path::Path};

    fn long_running_stub(directory: &Path) -> String {
        // The stub records its arguments next to itself and lingers, so a
        // spawn can be verified without reading /proc.
        script(
            directory,
            "stub-shell",
            &format!(
                "printf '%s\\n' \"$@\" > \"{}/argv.txt\"\nwhile true; do sleep 1; done",
                directory.display()
            ),
        )
    }

    /// A recording stub started just before an assertion may not have
    /// reached the write yet; wait for the marker instead.
    fn recorded_arguments(directory: &Path) -> Vec<String> {
        let marker = directory.join("argv.txt");
        for _ in 0..100 {
            if let Ok(text) = fs::read_to_string(&marker) {
                return text
                    .lines()
                    .filter(|argument| !argument.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("stub did not record its arguments");
    }

    fn script(directory: &Path, name: &str, body: &str) -> String {
        let binary = directory.join(name);
        fs::write(&binary, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        binary.to_string_lossy().into_owned()
    }

    fn config_with(image: Option<String>) -> Config {
        let mut config = Config::default();
        config.shell.wallpaper.image = image;
        config
    }

    /// A reaped pid has no /proc entry; a live or zombie pid does.
    fn exited_and_cleared(pid: u32) -> bool {
        for _ in 0..40 {
            if !Path::new(&format!("/proc/{pid}")).exists() {
                return true;
            }
            thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn an_assignment_spawns_the_configured_wallpaper() {
        let directory = tempfile::tempdir().unwrap();
        let image = directory.path().join("assigned.png");
        fs::write(&image, b"png").unwrap();
        let slot = AssignmentSlot::new(long_running_stub(directory.path()).into(), None, None);
        let config = config_with(Some(image.to_string_lossy().into_owned()));

        slot.apply(
            &config,
            &SessionDisplay::default(),
            Some(&Assignment {
                image: image.to_string_lossy().into_owned(),
                fit: WallpaperFit::Contain,
            }),
        )
        .unwrap();

        let argv = recorded_arguments(directory.path());
        assert!(argv.contains(&image.to_str().unwrap().to_string()));
        assert!(argv.contains(&"contain".to_string()));

        slot.shutdown();
    }

    #[test]
    fn an_unchanged_assignment_is_untouched() {
        let directory = tempfile::tempdir().unwrap();
        let image = directory.path().join("assigned.png");
        fs::write(&image, b"png").unwrap();
        let slot = AssignmentSlot::new(long_running_stub(directory.path()).into(), None, None);
        let config = config_with(Some(image.to_string_lossy().into_owned()));

        slot.apply(
            &config,
            &SessionDisplay::default(),
            Some(&Assignment {
                image: image.to_string_lossy().into_owned(),
                fit: WallpaperFit::Cover,
            }),
        )
        .unwrap();
        let first = slot.pid();
        slot.apply(
            &config,
            &SessionDisplay::default(),
            Some(&Assignment {
                image: image.to_string_lossy().into_owned(),
                fit: WallpaperFit::Cover,
            }),
        )
        .unwrap();
        assert_eq!(slot.pid(), first);

        slot.shutdown();
    }

    #[test]
    fn a_cleared_assignment_stops_and_reaps_the_wallpaper() {
        let directory = tempfile::tempdir().unwrap();
        let image = directory.path().join("assigned.png");
        fs::write(&image, b"png").unwrap();
        let slot = AssignmentSlot::new(long_running_stub(directory.path()).into(), None, None);
        let config = config_with(Some(image.to_string_lossy().into_owned()));

        slot.apply(
            &config,
            &SessionDisplay::default(),
            Some(&Assignment {
                image: image.to_string_lossy().into_owned(),
                fit: WallpaperFit::Cover,
            }),
        )
        .unwrap();
        let pid = slot.pid().expect("assigned child");
        slot.apply(&config, &SessionDisplay::default(), None)
            .unwrap();

        assert_eq!(slot.pid(), None);
        assert!(
            exited_and_cleared(pid),
            "child {pid} was stopped and reaped"
        );

        slot.shutdown();
    }

    #[test]
    fn a_spawn_failure_keeps_the_slot_empty_for_the_next_reload() {
        let directory = tempfile::tempdir().unwrap();
        let image = directory.path().join("assigned.png");
        fs::write(&image, b"png").unwrap();
        let slot = AssignmentSlot::new("./definitely-not-a-shell-binary".into(), None, None);
        let config = config_with(None);

        let error = slot
            .apply(
                &config,
                &SessionDisplay::default(),
                Some(&Assignment {
                    image: image.to_string_lossy().into_owned(),
                    fit: WallpaperFit::Cover,
                }),
            )
            .expect_err("assignment spawn succeeds");
        assert!(matches!(error, SessionError::Spawn { .. }));
        assert_eq!(slot.pid(), None);

        slot.shutdown();
    }

    #[test]
    fn shutdown_blocks_late_reconcile_results() {
        let directory = tempfile::tempdir().unwrap();
        let image = directory.path().join("assigned.png");
        fs::write(&image, b"png").unwrap();
        let slot = AssignmentSlot::new(long_running_stub(directory.path()).into(), None, None);
        let config = config_with(Some(image.to_string_lossy().into_owned()));

        slot.shutdown();
        slot.apply(
            &config,
            &SessionDisplay::default(),
            Some(&Assignment {
                image: image.to_string_lossy().into_owned(),
                fit: WallpaperFit::Cover,
            }),
        )
        .unwrap();
        assert_eq!(slot.pid(), None);
    }
}
