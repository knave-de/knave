//! Owns Knave compositor and shell process lifecycle.

pub mod notifications;
pub mod quick_settings;
pub mod updates;

use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use knave_config::{Config, ConfigDocument, SessionBackend, StartupCommand};
use knave_desktop_api::{
    DesktopClient, DesktopQuery, DesktopRequest, DesktopResponse, XWaylandStatus,
    socket_path_for_display,
};
use thiserror::Error;

use crate::config_reload::ReloadSubscription;

mod config_reload;
mod graphics;
mod gtk_settings;

// Villain can take many seconds to load and initialize the GPU on a cold disk or
// under memory pressure. Startup waits as long as it is alive, up to this limit
// for a hung compositor, and says so once it is slower than usual.
const COMPOSITOR_START_LIMIT: Duration = Duration::from_secs(120);
const SLOW_START_NOTICE: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
const MAX_RESTARTS: u32 = 3;
const XWAYLAND_WAIT: Duration = Duration::from_secs(60);

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);
#[cfg(unix)]
static WAKE_WRITE_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

#[derive(Debug, Error)]
pub enum SessionError {
    #[error("could not locate XDG_RUNTIME_DIR")]
    MissingRuntimeDirectory,
    #[error("could not read runtime directory {path}: {source}")]
    RuntimeDirectory { path: PathBuf, source: io::Error },
    #[error("could not spawn {component}: {source}")]
    Spawn {
        component: String,
        source: io::Error,
    },
    #[error("{component} exited before the session was ready: {status}")]
    EarlyExit {
        component: String,
        status: ExitStatus,
    },
    #[error("timed out waiting for a new Wayland socket in {0}")]
    SocketTimeout(PathBuf),
    #[error("could not inspect {path}: {source}")]
    SocketMetadata { path: PathBuf, source: io::Error },
    #[error("GTK settings policy {step}: {source}")]
    SettingsPolicy {
        step: &'static str,
        source: io::Error,
    },
    #[error("session process failed: {0}")]
    Process(String),
}

/// Load the canonical configuration and run the desktop session.
pub fn run_default(
    direct_device: impl FnOnce(&SessionBackend) -> Option<PathBuf>,
) -> Result<(), SessionError> {
    let document =
        ConfigDocument::for_startup().map_err(|error| SessionError::Process(error.to_string()))?;
    let executable =
        env::current_exe().map_err(|error| SessionError::Process(error.to_string()))?;
    let route = direct_device(&document.config().session.backend).and_then(graphics::Route::detect);
    supervise(
        document.config().clone(),
        &executable,
        Some(document),
        route.as_ref(),
    )
}

/// Start, supervise, and cleanly stop the compositor and shell processes.
pub fn run(config: Config) -> Result<(), SessionError> {
    let executable =
        env::current_exe().map_err(|error| SessionError::Process(error.to_string()))?;
    run_with_executable(config, &executable)
}

/// Run the supervisor with an explicitly supplied executable (also used by
/// isolated lifecycle fixtures). Production always uses `current_exe`.
#[doc(hidden)]
pub fn run_with_executable(config: Config, executable: &Path) -> Result<(), SessionError> {
    supervise(config, executable, None, None)
}

fn supervise(
    config: Config,
    executable: &Path,
    startup: Option<ConfigDocument>,
    graphics: Option<&graphics::Route>,
) -> Result<(), SessionError> {
    SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
    install_signal_handlers();
    let wake_pipe = WakePipe::install();
    let runtime = runtime_directory()?;
    let settings = gtk_settings::Policy::start(&runtime, config.effective_gtk_button_layout())?;
    let profile = Some(settings.profile());
    let gtk_config_dirs = Some(settings.gtk_config_dirs());
    let _notifications = if config.notifications.enabled {
        match notifications::NotificationService::start_session(
            config.clone(),
            startup.as_ref().is_some_and(ConfigDocument::recovered),
        ) {
            Ok(service) => Some(service),
            Err(error) => {
                eprintln!("knave-session: notifications unavailable: {error}");
                None
            }
        }
    } else {
        None
    };

    // Only an install made by install.sh has a record; development builds get no service.
    let updates = updates::UpdateService::start(&config);
    let mut restarts = RestartBudget::default();
    let reloads = Arc::new(ReloadSubscription::default());
    let _reload_guard = ReloadGuard(Arc::clone(&reloads));
    let (mut compositor, mut display, mut shells) = start_components(
        &config,
        &runtime,
        executable,
        profile,
        gtk_config_dirs,
        graphics,
    )?;
    let mut started = Instant::now();
    reloads.retarget(&display.name);
    let quick_settings = start_quick_settings(&config, &runtime, &display);
    let _reload_thread = config_reload::thread(
        runtime.clone(),
        reloads.clone(),
        settings.reloader(),
        updates.as_ref().map(updates::UpdateService::control),
    );
    let launches = session_launches(&config);
    let xwayland_display = if launches.is_empty() {
        None
    } else {
        wait_for_xwayland_display(&runtime, &display.name, &mut compositor)
    };
    let mut startup_commands = start_startup_commands(
        &launches,
        &display.name,
        xwayland_display.as_deref(),
        profile,
        gtk_config_dirs,
    );

    if let Some(document) = startup
        && let Err(error) = document.remember_startup()
    {
        eprintln!("knave-session: could not save recovery copy: {error}");
    }
    loop {
        if SHUTDOWN_REQUESTED.load(Ordering::SeqCst) {
            stop_components(shells, startup_commands, Some(compositor));
            return Ok(());
        }

        let status = match compositor.try_wait() {
            Ok(status) => status,
            Err(error) => {
                stop_components(shells, startup_commands, Some(compositor));
                return Err(SessionError::Process(format!(
                    "villain wait failed: {error}"
                )));
            }
        };
        if let Some(status) = status {
            // A clean compositor exit is the session's logout path, including
            // `knavectl dispatch quit`; only failures consume the restart budget.
            let marker = runtime
                .join("knave")
                .join(format!("locked-{}", compositor.id()));
            let locked = match fs::remove_file(marker) {
                Ok(()) => true,
                Err(e) => e.kind() != io::ErrorKind::NotFound,
            };
            if status.success() || locked {
                stop_components(shells, startup_commands, None);
                if !status.success() {
                    return Err(SessionError::EarlyExit {
                        component: "locked compositor".into(),
                        status,
                    });
                }
                return Ok(());
            }
            stop_components(shells, startup_commands, None);
            let Some(delay) = restarts.next(config.session.restart_on_failure, started.elapsed())
            else {
                return Err(SessionError::EarlyExit {
                    component: "villain".into(),
                    status,
                });
            };
            if wait_restart_delay(delay) {
                return Ok(());
            }
            let (new_compositor, new_display, new_shells) = start_components(
                &config,
                &runtime,
                executable,
                profile,
                gtk_config_dirs,
                graphics,
            )?;
            compositor = new_compositor;
            started = Instant::now();
            display = new_display;
            shells = new_shells;
            // The reload subscription follows the possibly new display.
            reloads.retarget(&display.name);
            if let Some(service) = &quick_settings {
                service.compositor_started(desktop_socket(&runtime, &display));
            }
            let xwayland_display = if launches.is_empty() {
                None
            } else {
                wait_for_xwayland_display(&runtime, &display.name, &mut compositor)
            };
            startup_commands = start_startup_commands(
                &launches,
                &display.name,
                xwayland_display.as_deref(),
                profile,
                gtk_config_dirs,
            );
        }

        reap_startup_commands(&mut startup_commands);

        let restart = config.session.restart_on_failure;
        let mut next_retry: Option<Instant> = None;
        for shell in &mut shells {
            shell.poll(restart);
            if let Some(at) = shell.retry_at {
                next_retry = Some(next_retry.map_or(at, |best| best.min(at)));
            }
        }
        wake_pipe.wait(next_retry);
    }
}

struct ReloadGuard(Arc<ReloadSubscription>);

impl Drop for ReloadGuard {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

#[derive(Default)]
struct RestartBudget(u32);

impl RestartBudget {
    fn next(&mut self, enabled: bool, uptime: Duration) -> Option<Duration> {
        if uptime >= Duration::from_secs(60) {
            self.0 = 0;
        }
        if !enabled || self.0 >= MAX_RESTARTS {
            return None;
        }
        self.0 += 1;
        Some(restart_delay(self.0))
    }
}

pub(crate) struct ManagedChild {
    role: &'static str,
    command: Command,
    child: Option<Child>,
    started: Instant,
    budget: RestartBudget,
    retry_at: Option<Instant>,
}

impl ManagedChild {
    fn poll(&mut self, enabled: bool) {
        let uptime = if let Some(child) = &mut self.child {
            match child.try_wait() {
                Ok(None) => return,
                Ok(Some(status)) => eprintln!("knave-session: {} exited: {status}", self.role),
                Err(error) => {
                    eprintln!("knave-session: {} wait failed: {error}", self.role);
                    terminate_child(child);
                }
            }
            self.child = None;
            self.started.elapsed()
        } else if self.retry_at.is_some_and(|at| Instant::now() >= at) {
            self.retry_at = None;
            match self.command.spawn() {
                Ok(child) => {
                    self.child = Some(child);
                    self.started = Instant::now();
                    return;
                }
                Err(error) => eprintln!("knave-session: {} restart failed: {error}", self.role),
            }
            Duration::ZERO
        } else {
            return;
        };
        self.retry_at = self
            .budget
            .next(enabled, uptime)
            .map(|delay| Instant::now() + delay);
        if self.retry_at.is_none() {
            eprintln!("knave-session: leaving {} stopped", self.role);
        }
    }
}

#[derive(Clone, Default)]
struct SessionDisplay {
    name: String,
    output_count: usize,
}

impl SessionDisplay {
    fn discover(runtime: &Path, name: String) -> Result<Self, SessionError> {
        let socket = socket_path_for_display(runtime.as_os_str(), OsStr::new(&name));
        let response = DesktopClient::connect_to_path(&socket)
            .and_then(|mut client| client.request(&DesktopRequest::Query(DesktopQuery::Workspaces)))
            .map_err(|error| {
                SessionError::Process(format!("could not query display outputs: {error}"))
            })?;
        let DesktopResponse::Workspaces(workspaces) = response else {
            return Err(SessionError::Process(
                "unexpected workspace query response".into(),
            ));
        };
        Ok(Self {
            name,
            output_count: workspaces
                .iter()
                .filter(|workspace| workspace.output.is_some())
                .count()
                .max(1),
        })
    }
}

fn wait_for_xwayland_display(
    runtime: &Path,
    wayland_display: &str,
    compositor: &mut Child,
) -> Option<String> {
    let started = Instant::now();
    let deadline = started + XWAYLAND_WAIT;
    let mut noticed = false;
    let socket = socket_path_for_display(runtime.as_os_str(), OsStr::new(wayland_display));
    loop {
        // The supervision loop reports a dead compositor; startup commands need not wait.
        if SHUTDOWN_REQUESTED.load(Ordering::SeqCst) || !matches!(compositor.try_wait(), Ok(None)) {
            return None;
        }
        if !noticed && started.elapsed() >= SLOW_START_NOTICE {
            noticed = true;
            eprintln!("knave-session: still waiting for XWayland");
        }
        if let Ok(mut client) = DesktopClient::connect_to_path(&socket) {
            match client.request(&DesktopRequest::Query(DesktopQuery::XWaylandStatus)) {
                Ok(DesktopResponse::XWaylandStatus(XWaylandStatus::Available { display })) => {
                    return Some(display);
                }
                Ok(DesktopResponse::XWaylandStatus(XWaylandStatus::Unavailable)) => return None,
                Ok(DesktopResponse::XWaylandStatus(XWaylandStatus::Starting)) => {}
                Err(_) if Instant::now() < deadline => {}
                Ok(response) => {
                    eprintln!("knave-session: unexpected XWayland status response: {response:?}");
                    return None;
                }
                Err(error) => {
                    eprintln!("knave-session: XWayland status query failed: {error}");
                    return None;
                }
            }
        }
        if Instant::now() >= deadline {
            eprintln!(
                "knave-session: timed out waiting for XWayland; startup commands will use Wayland only"
            );
            return None;
        }
        thread::sleep(POLL_INTERVAL);
    }
}

/// Configured startup commands followed by XDG autostart entries.
///
/// Autostart is login behavior: a nested desktop runs inside a session whose
/// own autostart already ran, so it starts only configured commands.
fn session_launches(config: &Config) -> Vec<StartupCommand> {
    let mut launches = config.session.startup.clone();
    if !polkit_session(&config.session.backend, inherited_display()) {
        return launches;
    }
    // Matches the XDG_CURRENT_DESKTOP that launched commands receive.
    let environment =
        knave_apps::autostart::AutostartEnvironment::from_process(&["Knave", "Villain"]);
    let autostart = knave_apps::autostart::resolve(&environment);
    for id in &autostart.rejected {
        eprintln!("knave-session: autostart entry {id} cannot be launched");
    }
    if autostart.truncated {
        eprintln!(
            "knave-session: autostart limited to {} entries",
            knave_apps::autostart::MAX_COMMANDS
        );
    }
    launches.extend(autostart.entries.into_iter().map(|entry| StartupCommand {
        command: entry.argv,
    }));
    launches
}

fn start_startup_commands(
    commands: &[StartupCommand],
    display: &str,
    xwayland_display: Option<&str>,
    profile: Option<&Path>,
    gtk_config_dirs: Option<&OsStr>,
) -> Vec<Child> {
    let mut children = Vec::with_capacity(commands.len());
    for (index, startup) in commands.iter().enumerate() {
        let mut command = Command::new(&startup.command[0]);
        gtk_settings::configure(&mut command, profile, gtk_config_dirs);
        command
            .args(&startup.command[1..])
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env_remove("KNAVE_SOCKET")
            .envs(knave_config::wayland_application_environment())
            .env("WAYLAND_DISPLAY", display)
            .env("KNAVE_SESSION", "1")
            .env("XDG_CURRENT_DESKTOP", "Knave:Villain")
            .env("XDG_SESSION_DESKTOP", "knave")
            .env("XDG_SESSION_TYPE", "wayland");
        if let Some(xwayland_display) = xwayland_display {
            command.env("DISPLAY", xwayland_display);
        }
        match spawn_with_brief_retry(&mut command) {
            Ok(child) => children.push(child),
            Err(error) => {
                eprintln!(
                    "knave-session: startup command {index} ({}) could not be started: {error}",
                    startup.command[0]
                )
            }
        }
    }
    children
}

fn reap_startup_commands(children: &mut Vec<Child>) {
    let mut index = 0;
    while index < children.len() {
        match children[index].try_wait() {
            Ok(Some(_)) => {
                let mut child = children.swap_remove(index);
                let _ = child.wait();
            }
            Ok(None) => index += 1,
            Err(error) => {
                eprintln!("knave-session: startup process wait failed: {error}");
                let mut child = children.swap_remove(index);
                terminate_child(&mut child);
            }
        }
    }
}

fn start_components(
    config: &Config,
    runtime: &Path,
    executable: &Path,
    profile: Option<&Path>,
    gtk_config_dirs: Option<&OsStr>,
    graphics: Option<&graphics::Route>,
) -> Result<(Child, SessionDisplay, Vec<ManagedChild>), SessionError> {
    let before = wayland_sockets(runtime)?;
    let mut compositor = spawn_compositor(config, executable, profile, gtk_config_dirs, graphics)?;
    let display = match wait_for_display(runtime, &before, &mut compositor) {
        Ok(display) => display,
        Err(SessionError::EarlyExit { .. }) if graphics.is_some() => {
            terminate_child(&mut compositor);
            eprintln!("knave-session: retrying compositor with unrestricted EGL discovery");
            return start_components(config, runtime, executable, profile, gtk_config_dirs, None);
        }
        Err(error) => {
            terminate_child(&mut compositor);
            return Err(error);
        }
    };
    let shells = match spawn_shells(
        config,
        &display,
        executable,
        profile,
        gtk_config_dirs,
        graphics,
    ) {
        Ok(shells) => shells,
        Err(error) => {
            terminate_child(&mut compositor);
            return Err(error);
        }
    };
    Ok((compositor, display, shells))
}

/// A just-replaced binary can still be pinned briefly (ETXTBSY) by the
/// previous instance's dying descriptors; wait that out before failing.
fn spawn_with_brief_retry(command: &mut Command) -> io::Result<Child> {
    let mut attempt = 0;
    loop {
        match command.spawn() {
            Ok(child) => return Ok(child),
            Err(error) if error.kind() == io::ErrorKind::ExecutableFileBusy && attempt < 10 => {
                attempt += 1;
                thread::sleep(Duration::from_millis(25));
            }
            Err(error) => return Err(error),
        }
    }
}

fn spawn_compositor(
    config: &Config,
    executable: &Path,
    profile: Option<&Path>,
    gtk_config_dirs: Option<&OsStr>,
    graphics: Option<&graphics::Route>,
) -> Result<Child, SessionError> {
    let mut command = Command::new(executable);
    gtk_settings::configure(&mut command, profile, gtk_config_dirs);
    command.args(["--internal", "compositor"]);
    if let Some(graphics) = graphics {
        graphics.compositor(&mut command);
    }
    if let Some(profile) = profile {
        command.env(
            "KNAVE_SESSION_TARGET",
            gtk_settings::session_target(profile),
        );
    }
    match config.session.backend {
        SessionBackend::Auto => {}
        SessionBackend::Tty => {
            command.arg("--tty");
        }
        SessionBackend::Winit => {
            command.arg("--winit");
        }
    }
    command
        .env("KNAVE_SESSION", "1")
        .env("XDG_CURRENT_DESKTOP", "Knave:Villain")
        .env("XDG_SESSION_DESKTOP", "knave")
        .env("XDG_SESSION_TYPE", "wayland")
        .env(
            "XDP_KNAVE_ENABLED",
            if config.portal.enabled { "1" } else { "0" },
        )
        .env("XDP_KNAVE_SHELL_BINARY", executable);
    bind_to_parent_lifetime(&mut command);
    spawn_with_brief_retry(&mut command).map_err(|source| SessionError::Spawn {
        component: "villain".into(),
        source,
    })
}

fn spawn_shells(
    config: &Config,
    display: &SessionDisplay,
    executable: &Path,
    profile: Option<&Path>,
    gtk_config_dirs: Option<&OsStr>,
    graphics: Option<&graphics::Route>,
) -> Result<Vec<ManagedChild>, SessionError> {
    let output_count = display.output_count.max(1);
    let display = &display.name;
    let start_polkit = polkit_session(&config.session.backend, inherited_display());
    let mut shells = Vec::new();
    let panel = config.shell.start_bar || config.shell.start_overview_service;
    let mut host_roles = Vec::new();
    if panel {
        host_roles.push("quick-settings".to_owned());
    }
    if config.notifications.enabled {
        host_roles.push("notifications".to_owned());
    }
    if config.shell.start_bar {
        host_roles.push("bar".to_owned());
        if output_count > 1 {
            host_roles.push("bar-secondary".to_owned());
            host_roles.extend((2..output_count).map(|index| format!("bar@{index}")));
        }
    }
    if config.shell.start_overview_service {
        host_roles.push("overview".to_owned());
    }
    // Each wallpaper runs on its own host thread and follows config reloads.
    host_roles.push("wallpaper".to_owned());
    if output_count > 1 {
        host_roles.push("wallpaper-secondary".to_owned());
        host_roles.extend((2..output_count).map(|index| format!("wallpaper@{index}")));
    }
    // The agent shares the host's process and GPU context; it restarts with it.
    if start_polkit {
        host_roles.push("polkit-agent".to_owned());
    }
    if !host_roles.is_empty() {
        match spawn_shell_host(
            config,
            &host_roles,
            display,
            executable,
            profile,
            gtk_config_dirs,
            graphics,
        ) {
            Ok(shell) => shells.push(shell),
            Err(error) => return Err(cleanup_shell_startup(shells, error)),
        }
    }
    Ok(shells)
}

/// Quick Settings serves the Shell panel and, in direct sessions, locks the
/// desktop before sleep. It outlives compositor restarts in this process.
fn start_quick_settings(
    config: &Config,
    runtime: &Path,
    display: &SessionDisplay,
) -> Option<quick_settings::QuickSettingsService> {
    let logind_lock = polkit_session(&config.session.backend, inherited_display());
    let panel = config.shell.start_bar || config.shell.start_overview_service;
    if !panel && !logind_lock {
        return None;
    }
    quick_settings::QuickSettingsService::start(
        config,
        desktop_socket(runtime, display),
        logind_lock,
    )
    .inspect_err(|error| eprintln!("knave-session: quick settings unavailable: {error}"))
    .ok()
}

fn desktop_socket(runtime: &Path, display: &SessionDisplay) -> PathBuf {
    knave_desktop_api::socket_path_for_display(runtime.as_os_str(), OsStr::new(&display.name))
}

fn inherited_display() -> bool {
    ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|key| env::var_os(key).is_some_and(|value| !value.is_empty()))
}

// Nested desktops must not register an agent for their enclosing login session.
fn polkit_session(backend: &SessionBackend, inherited_display: bool) -> bool {
    match backend {
        SessionBackend::Tty => true,
        SessionBackend::Winit => false,
        SessionBackend::Auto => !inherited_display,
    }
}

fn cleanup_shell_startup(mut shells: Vec<ManagedChild>, error: SessionError) -> SessionError {
    terminate_children(&mut shells);
    error
}

fn spawn_shell_host(
    config: &Config,
    host_roles: &[String],
    display: &str,
    executable: &Path,
    profile: Option<&Path>,
    gtk_config_dirs: Option<&OsStr>,
    graphics: Option<&graphics::Route>,
) -> Result<ManagedChild, SessionError> {
    let mut command = shell_command(
        config,
        "host",
        display,
        executable,
        profile,
        gtk_config_dirs,
    );
    command.args(host_roles);
    if let Some(graphics) = graphics {
        graphics.shell(&mut command);
    }
    if host_roles.iter().any(|role| role == "overview") {
        command.env("KNAVE_OVERVIEW_SERVICE", "1");
    }
    let child = spawn_with_brief_retry(&mut command).map_err(|source| SessionError::Spawn {
        component: "knave-shell host".into(),
        source,
    })?;
    Ok(ManagedChild {
        role: "shell-host",
        command,
        child: Some(child),
        started: Instant::now(),
        budget: RestartBudget::default(),
        retry_at: None,
    })
}

fn shell_command(
    config: &Config,
    role: &'static str,
    display: &str,
    executable: &Path,
    profile: Option<&Path>,
    gtk_config_dirs: Option<&OsStr>,
) -> Command {
    let mut command = Command::new(executable);
    gtk_settings::configure(&mut command, profile, gtk_config_dirs);
    command.arg("--internal");
    command
        .arg("shell")
        .arg(role)
        .env("WAYLAND_DISPLAY", display)
        .env("KNAVE_SESSION", "1")
        .env(
            "KNAVE_NOTIFICATIONS_ENABLED",
            if config.notifications.enabled {
                "1"
            } else {
                "0"
            },
        )
        .env("XDG_CURRENT_DESKTOP", "Knave:Villain")
        .env("XDG_SESSION_DESKTOP", "knave")
        .env("XDG_SESSION_TYPE", "wayland");
    if role == "overview" {
        command.env("KNAVE_OVERVIEW_SERVICE", "1");
    }
    bind_to_parent_lifetime(&mut command);
    command
}

fn runtime_directory() -> Result<PathBuf, SessionError> {
    env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .ok_or(SessionError::MissingRuntimeDirectory)
}

// Keep an O_PATH handle during discovery so even immediate inode reuse
// cannot make a replacement socket look like the previous listener.
struct DisplaySocket {
    _handle: fs::File,
    identity: (u64, u64),
}
type DisplaySockets = BTreeMap<OsString, DisplaySocket>;

fn wayland_sockets(runtime: &Path) -> Result<DisplaySockets, SessionError> {
    let entries = fs::read_dir(runtime).map_err(|source| SessionError::RuntimeDirectory {
        path: runtime.to_path_buf(),
        source,
    })?;
    let mut sockets = DisplaySockets::new();
    for entry in entries {
        let entry = entry.map_err(|source| SessionError::RuntimeDirectory {
            path: runtime.to_path_buf(),
            source,
        })?;
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("wayland-") {
            continue;
        }
        let path = entry.path();
        let handle = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open(&path)
        {
            Ok(handle) => handle,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(source) => return Err(SessionError::SocketMetadata { path, source }),
        };
        let metadata = handle
            .metadata()
            .map_err(|source| SessionError::SocketMetadata { path, source })?;
        if metadata.file_type().is_socket() {
            sockets.insert(
                name,
                DisplaySocket {
                    _handle: handle,
                    identity: (metadata.dev(), metadata.ino()),
                },
            );
        }
    }
    Ok(sockets)
}

fn wait_for_display(
    runtime: &Path,
    before: &DisplaySockets,
    compositor: &mut Child,
) -> Result<SessionDisplay, SessionError> {
    let started = Instant::now();
    let deadline = started + COMPOSITOR_START_LIMIT;
    let mut noticed = false;
    let mut discovery_error = None;
    loop {
        if SHUTDOWN_REQUESTED.load(Ordering::SeqCst) {
            return Err(SessionError::Process(
                "shutdown requested during startup".into(),
            ));
        }
        if let Some(status) = compositor
            .try_wait()
            .map_err(|error| SessionError::Process(format!("villain wait failed: {error}")))?
        {
            return Err(SessionError::EarlyExit {
                component: "villain".into(),
                status,
            });
        }

        if Instant::now() >= deadline {
            return Err(discovery_error
                .unwrap_or_else(|| SessionError::SocketTimeout(runtime.to_path_buf())));
        }
        if !noticed && started.elapsed() >= SLOW_START_NOTICE {
            noticed = true;
            eprintln!("knave-session: still waiting for villain to start");
        }
        let current = wayland_sockets(runtime)?;
        for (display, socket) in current {
            if before
                .get(&display)
                .is_some_and(|old| old.identity == socket.identity)
            {
                continue;
            }
            match SessionDisplay::discover(runtime, display.to_string_lossy().into_owned()) {
                Ok(display) => return Ok(display),
                Err(error) => discovery_error = Some(error),
            }
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn terminate_children(children: &mut Vec<ManagedChild>) {
    terminate_group(
        children
            .iter_mut()
            .filter_map(|managed| managed.child.as_mut()),
    );
    children.clear();
}

fn terminate_child(child: &mut Child) {
    terminate_group(std::iter::once(child));
}

fn terminate_group<'a>(children: impl Iterator<Item = &'a mut Child>) {
    let mut pending: Vec<_> = children.collect();
    let deadline = Instant::now() + SHUTDOWN_GRACE;
    pending.retain_mut(|child| match child.try_wait() {
        Ok(None) => {
            #[cfg(unix)]
            unsafe {
                libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
            }
            true
        }
        Ok(Some(_)) => false,
        Err(error) => {
            eprintln!("knave-session: cannot verify child before shutdown: {error}");
            false
        }
    });
    while !pending.is_empty() {
        pending.retain_mut(|child| match child.try_wait() {
            Ok(Some(_)) => false,
            Ok(None) => true,
            Err(error) => {
                eprintln!("knave-session: wait failed: {error}");
                false
            }
        });
        if pending.is_empty() {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        thread::sleep(POLL_INTERVAL.min(remaining));
    }
    for child in &mut pending {
        let _ = child.kill();
    }
    for child in pending {
        if let Err(error) = child.wait() {
            eprintln!("knave-session: failed to reap child: {error}");
        }
    }
}

fn stop_components(
    mut shells: Vec<ManagedChild>,
    mut startup: Vec<Child>,
    compositor: Option<Child>,
) {
    startup.extend(shells.iter_mut().filter_map(|managed| managed.child.take()));
    startup.extend(compositor);
    terminate_group(startup.iter_mut());
}

fn restart_delay(count: u32) -> Duration {
    Duration::from_millis(100 * (1_u64 << count.saturating_sub(1).min(4)))
}

fn wait_restart_delay(delay: Duration) -> bool {
    let deadline = Instant::now() + delay;
    loop {
        if SHUTDOWN_REQUESTED.load(Ordering::SeqCst) {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        thread::sleep(POLL_INTERVAL.min(remaining));
    }
}

#[cfg(target_os = "linux")]
fn bind_to_parent_lifetime(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    let parent_pid = unsafe { libc::getpid() };
    // SAFETY: pre_exec runs between fork and exec; prctl, getppid, and
    // raise are async-signal-safe.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(io::Error::last_os_error());
            }
            // Close the race where the supervisor exited between fork and prctl.
            if libc::getppid() != parent_pid {
                libc::raise(libc::SIGTERM);
            }
            Ok(())
        });
    }
}

#[cfg(not(target_os = "linux"))]
fn bind_to_parent_lifetime(_command: &mut Command) {}

extern "C" fn notify_supervisor_signal(_: i32) {
    #[cfg(unix)]
    {
        let fd = WAKE_WRITE_FD.load(Ordering::Relaxed);
        if fd >= 0 {
            let byte = 1u8;
            unsafe {
                #[cfg(target_os = "linux")]
                let saved_errno = *libc::__errno_location();
                let _ = libc::write(fd, (&byte as *const u8).cast(), 1);
                #[cfg(target_os = "linux")]
                {
                    *libc::__errno_location() = saved_errno;
                }
            }
        }
    }
}

extern "C" fn request_shutdown(sig: i32) {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
    notify_supervisor_signal(sig);
}

fn install_signal_handlers() {
    #[cfg(unix)]
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = request_shutdown as *const () as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut());
        libc::sigaction(libc::SIGHUP, &action, std::ptr::null_mut());

        // Wake the supervisor on child exit instead of polling every 50 ms.
        let mut chld: libc::sigaction = std::mem::zeroed();
        chld.sa_sigaction = notify_supervisor_signal as *const () as libc::sighandler_t;
        chld.sa_flags = libc::SA_RESTART | libc::SA_NOCLDSTOP;
        libc::sigemptyset(&mut chld.sa_mask);
        libc::sigaction(libc::SIGCHLD, &chld, std::ptr::null_mut());
    }
}

#[cfg(unix)]
struct WakePipe {
    read_fd: i32,
    write_fd: i32,
}

#[cfg(unix)]
impl WakePipe {
    fn install() -> Option<Self> {
        let mut fds = [0i32; 2];
        // SAFETY: creating a private non-blocking self-pipe for signal wakeups.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            return None;
        }
        WAKE_WRITE_FD.store(fds[1], Ordering::Release);
        Some(Self {
            read_fd: fds[0],
            write_fd: fds[1],
        })
    }

    fn wait(&self, next_retry: Option<Instant>) {
        let timeout_ms = match next_retry {
            Some(at) => {
                let remaining = at.saturating_duration_since(Instant::now());
                remaining.as_millis().min(i32::MAX as u128) as i32
            }
            None => -1,
        };
        if SHUTDOWN_REQUESTED.load(Ordering::SeqCst) {
            return;
        }
        let mut pfd = libc::pollfd {
            fd: self.read_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` points to a valid single-element pollfd referencing our open read fd.
        unsafe {
            let _ = libc::poll(&mut pfd, 1, timeout_ms);
        }
        let mut buf = [0u8; 64];
        loop {
            // SAFETY: draining our non-blocking pipe read fd into a local stack buffer.
            let n = unsafe { libc::read(self.read_fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }
}

#[cfg(unix)]
impl Drop for WakePipe {
    fn drop(&mut self) {
        WAKE_WRITE_FD.store(-1, Ordering::Release);
        unsafe {
            libc::close(self.read_fd);
            libc::close(self.write_fd);
        }
    }
}

#[cfg(unix)]
trait WaitOrSleep {
    fn wait(&self, next_retry: Option<Instant>);
}

#[cfg(unix)]
impl WaitOrSleep for Option<WakePipe> {
    fn wait(&self, next_retry: Option<Instant>) {
        match self {
            Some(pipe) => pipe.wait(next_retry),
            None => thread::sleep(POLL_INTERVAL),
        }
    }
}

#[cfg(not(unix))]
struct WakePipe;

#[cfg(not(unix))]
impl WakePipe {
    fn install() -> Self {
        Self
    }
    fn wait(&self, _next_retry: Option<Instant>) {
        thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn nested_sessions_cannot_claim_the_host_polkit_agent() {
        assert!(!polkit_session(&SessionBackend::Winit, false));
        assert!(!polkit_session(&SessionBackend::Winit, true));
        assert!(!polkit_session(&SessionBackend::Auto, true));
        assert!(polkit_session(&SessionBackend::Auto, false));
        assert!(polkit_session(&SessionBackend::Tty, true));
        assert!(polkit_session(&SessionBackend::Tty, false));
    }

    #[test]
    fn nested_sessions_start_only_configured_commands() {
        let mut config = Config::default();
        config.session.backend = SessionBackend::Winit;
        config.session.startup = vec![StartupCommand {
            command: vec!["kitty".into()],
        }];
        assert_eq!(session_launches(&config), config.session.startup);
    }

    #[test]
    fn stubborn_children_share_one_grace_period() {
        use std::io::{BufRead, BufReader};
        let mut children = Vec::new();
        for _ in 0..3 {
            let mut child = Command::new("sh")
                .args(["-c", "trap '' TERM; echo ready; exec sleep 15"])
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut ready = String::new();
            BufReader::new(child.stdout.take().unwrap())
                .read_line(&mut ready)
                .unwrap();
            assert_eq!(ready.trim(), "ready");
            children.push(child);
        }
        let start = Instant::now();
        terminate_group(children.iter_mut());
        assert!(start.elapsed() >= SHUTDOWN_GRACE);
        assert!(start.elapsed() < SHUTDOWN_GRACE * 2);
        for child in &mut children {
            use std::os::unix::process::ExitStatusExt;
            assert_eq!(
                child.try_wait().unwrap().unwrap().signal(),
                Some(libc::SIGKILL)
            );
        }
    }

    #[test]
    fn stable_runtime_restores_the_budget() {
        let mut budget = RestartBudget::default();
        for _ in 0..3 {
            assert!(budget.next(true, Duration::ZERO).is_some());
        }
        assert_eq!(budget.next(true, Duration::from_secs(59)), None);
        assert_eq!(
            budget.next(true, Duration::from_secs(60)),
            Some(restart_delay(1))
        );
    }

    #[test]
    fn restart_delay_is_bounded_exponential_backoff() {
        assert_eq!(restart_delay(1), Duration::from_millis(100));
        assert_eq!(restart_delay(3), Duration::from_millis(400));
        assert_eq!(restart_delay(99), Duration::from_millis(1_600));
    }

    #[test]
    fn startup_commands_receive_the_session_xwayland_display() {
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("display");
        let command = StartupCommand {
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '%s\\n' \"$DISPLAY\" > \"$1\"".into(),
                "sh".into(),
                output.to_string_lossy().into_owned(),
            ],
        };
        let mut children =
            start_startup_commands(&[command], "wayland-test", Some(":42"), None, None);
        assert_eq!(children.len(), 1);
        assert!(children[0].wait().unwrap().success());
        assert_eq!(fs::read_to_string(output).unwrap().trim(), ":42");
    }

    #[test]
    fn same_name_replacement_is_distinct_from_unchanged_host_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wayland-1");
        let _host = UnixListener::bind(dir.path().join("wayland-0")).unwrap();
        drop(UnixListener::bind(&path).unwrap());
        let before = wayland_sockets(dir.path()).unwrap();
        fs::remove_file(&path).unwrap();
        let _new = UnixListener::bind(&path).unwrap();
        let after = wayland_sockets(dir.path()).unwrap();
        let key = OsStr::new("wayland-1");
        assert_ne!(before[key].identity, after[key].identity);
        let host = OsStr::new("wayland-0");
        assert_eq!(before[host].identity, after[host].identity);
    }

    #[test]
    fn only_wayland_sockets_are_discovered() {
        let directory = tempfile::tempdir().unwrap();
        let socket_path = directory.path().join("wayland-test");
        let _listener = UnixListener::bind(&socket_path).unwrap();
        fs::write(directory.path().join("wayland-not-a-socket"), "x").unwrap();
        fs::write(directory.path().join("unrelated"), "x").unwrap();

        let sockets = wayland_sockets(directory.path()).unwrap();

        assert!(sockets.contains_key(&OsString::from("wayland-test")));
        assert!(!sockets.contains_key(&OsString::from("wayland-not-a-socket")));
        assert!(!sockets.contains_key(&OsString::from("unrelated")));
    }
}
