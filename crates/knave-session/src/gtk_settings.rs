//! Session-local mandatory GSettings values without modifying the user's database.
use crate::{SHUTDOWN_REQUESTED, SessionError};
use std::{
    env, fs,
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, atomic::Ordering},
    thread,
    time::{Duration, Instant},
};

const PROFILE_LIMIT: u64 = 64 * 1024;
const COMPILE_TIMEOUT: Duration = Duration::from_secs(5);
const LAYOUT_KEY: &str = "/org/gnome/desktop/wm/preferences/button-layout";

struct PolicyState {
    dir: PathBuf,
    compiler: PathBuf,
    current_layout: String,
    active: bool,
}

#[derive(Clone)]
pub(super) struct PolicyReloader(Arc<Mutex<PolicyState>>);

impl PolicyReloader {
    pub(super) fn update(&self, button_layout: &str) -> Result<(), SessionError> {
        validate_button_layout(button_layout)?;
        let mut state = self.0.lock().map_err(|_| {
            error(
                "lock policy state",
                io::Error::other("policy mutex poisoned"),
            )
        })?;
        if !state.active || state.current_layout == button_layout {
            return Ok(());
        }
        let source = state.dir.join("source");
        write_dconf_source(&source, button_layout)?;
        let tmp_db = tempfile::Builder::new()
            .prefix(".policy.db.tmp-")
            .tempfile_in(&state.dir)
            .map_err(|source| error("create temporary policy database", source))?
            .into_temp_path();
        compile(&state.compiler, &tmp_db, &source)?;
        // Never truncate or overwrite policy.db in place: existing readers mmap it.
        tmp_db
            .persist(state.dir.join("policy.db"))
            .map_err(|persist| error("replace policy database", persist.error))?;
        write_gtk_settings(&state.dir.join("gtk-config"), button_layout)?;
        state.current_layout = button_layout.to_owned();
        Ok(())
    }
}

pub(super) struct Policy {
    profile: PathBuf,
    directory: Option<tempfile::TempDir>,
    state: Arc<Mutex<PolicyState>>,
    base: String,
    fallback_profile: PathBuf,
    original_backend: String,
    original_use_portal: String,
    original_config_dirs: std::ffi::OsString,
    gtk_config_dirs: std::ffi::OsString,
}

impl Policy {
    pub(super) fn start(runtime: &Path, button_layout: &str) -> Result<Self, SessionError> {
        let data_dirs = env::var_os("XDG_DATA_DIRS")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        let base = inherited_profile(
            env::var_os("DCONF_PROFILE").as_deref(),
            runtime,
            Path::new("/etc/dconf/profile"),
            &env::split_paths(&data_dirs).collect::<Vec<_>>(),
        )
        .map_err(|source| error("read inherited profile", source))?;
        Self::create(runtime, &base, Path::new("dconf"), button_layout)
    }

    fn create(
        runtime: &Path,
        base: &str,
        compiler: &Path,
        button_layout: &str,
    ) -> Result<Self, SessionError> {
        validate_button_layout(button_layout)?;
        if !runtime.is_absolute() {
            return Err(error(
                "prepare runtime",
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "XDG_RUNTIME_DIR must be absolute",
                ),
            ));
        }
        let directory = tempfile::Builder::new()
            .prefix("knave-gtk-settings-")
            .tempdir_in(runtime)
            .map_err(|source| error("create runtime", source))?;
        let original_config_dirs = env::var_os("XDG_CONFIG_DIRS")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "/etc/xdg".into());
        let gtk_config = directory.path().join("gtk-config");
        let gtk_config_dirs = append_config_dir(&original_config_dirs, &gtk_config)
            .map_err(|source| error("prepare GTK config path", source))?;
        let source = directory.path().join("source");
        fs::create_dir(&source).map_err(|source| error("create source", source))?;
        fs::create_dir(source.join("locks")).map_err(|source| error("create locks", source))?;
        write_dconf_source(&source, button_layout)?;
        fs::write(
            source.join("locks/window-controls"),
            format!("{LAYOUT_KEY}\n"),
        )
        .map_err(|source| error("write lock", source))?;
        // GTK reads settings.ini when no Wayland settings portal is available.
        // Keep this session default after inherited system config directories;
        // XDG_CONFIG_HOME remains untouched and retains user precedence.
        write_gtk_settings(&gtk_config, button_layout)?;
        let database = directory.path().join("policy.db");
        compile(compiler, &database, &source)?;
        let database_name = database
            .to_str()
            .filter(|value| !value.contains(['\n', '\r', '#']))
            .ok_or_else(|| {
                error(
                    "write profile",
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "runtime path must be UTF-8 without newlines or #",
                    ),
                )
            })?;
        let profile = directory.path().join("profile");
        // A lock in the last database overrides this key in every earlier
        // database while retaining the inherited profile for all other keys.
        fs::write(
            &profile,
            format!("{}\nfile-db:{database_name}\n", base.trim_end()),
        )
        .map_err(|source| error("write profile", source))?;
        let state = Arc::new(Mutex::new(PolicyState {
            dir: directory.path().to_owned(),
            compiler: compiler.to_owned(),
            current_layout: button_layout.to_owned(),
            active: true,
        }));
        Ok(Self {
            profile,
            directory: Some(directory),
            state,
            base: base.to_owned(),
            fallback_profile: runtime.join("knave-dconf-base-profile"),
            original_backend: env::var("GSETTINGS_BACKEND").unwrap_or_else(|_| "dconf".into()),
            original_use_portal: env::var("GTK_USE_PORTAL").unwrap_or_default(),
            original_config_dirs,
            gtk_config_dirs,
        })
    }

    pub(super) fn profile(&self) -> &Path {
        &self.profile
    }

    pub(super) fn gtk_config_dirs(&self) -> &std::ffi::OsStr {
        &self.gtk_config_dirs
    }

    pub(super) fn reloader(&self) -> PolicyReloader {
        PolicyReloader(Arc::clone(&self.state))
    }
}

fn validate_button_layout(button_layout: &str) -> Result<(), SessionError> {
    if button_layout.contains(['\n', '\r', '\'']) {
        return Err(error(
            "validate button layout",
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "button layout must not contain newlines or single quotes",
            ),
        ));
    }
    Ok(())
}

fn write_dconf_source(source: &Path, button_layout: &str) -> Result<(), SessionError> {
    fs::write(
        source.join("window-controls"),
        format!("[org/gnome/desktop/wm/preferences]\nbutton-layout='{button_layout}'\n"),
    )
    .map_err(|source| error("write settings", source))
}

fn write_gtk_settings(gtk_config: &Path, button_layout: &str) -> Result<(), SessionError> {
    let contents = format!("[Settings]\ngtk-decoration-layout={button_layout}\n");
    for version in ["gtk-3.0", "gtk-4.0"] {
        let gtk_dir = gtk_config.join(version);
        fs::create_dir_all(&gtk_dir).map_err(|source| error("create GTK config", source))?;
        let mut temp = tempfile::NamedTempFile::new_in(&gtk_dir)
            .map_err(|source| error("create temporary GTK settings", source))?;
        temp.write_all(contents.as_bytes())
            .map_err(|source| error("write GTK settings", source))?;
        temp.persist(gtk_dir.join("settings.ini"))
            .map_err(|persist| error("replace GTK settings", persist.error))?;
    }
    Ok(())
}

pub(super) fn configure(
    command: &mut Command,
    profile: Option<&Path>,
    gtk_config_dirs: Option<&std::ffi::OsStr>,
) {
    if let Some(profile) = profile {
        command
            .env("DCONF_PROFILE", profile)
            .env("GSETTINGS_BACKEND", "dconf")
            // Running processes never reload the policy file-db. GTK3 follows
            // later policy changes only when it reads settings from the portal.
            .env("GTK_USE_PORTAL", "1")
            .env("KNAVE_GTK_SETTINGS_PROFILE", profile);
        if let Some(config_dirs) = gtk_config_dirs {
            command.env("XDG_CONFIG_DIRS", config_dirs);
        }
    }
}

fn inherited_profile(
    name: Option<&std::ffi::OsStr>,
    runtime: &Path,
    system: &Path,
    data_dirs: &[PathBuf],
) -> io::Result<String> {
    if let Some(name) = name.filter(|name| Path::new(name).is_absolute()) {
        return read_profile(Some(Path::new(name)), true);
    }
    if name.is_none() {
        match read_profile(Some(&runtime.join("dconf/profile")), true) {
            Ok(profile) => return Ok(profile),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    let profile_name = name.unwrap_or_else(|| std::ffi::OsStr::new("user"));
    let paths = std::iter::once(system.join(profile_name)).chain(
        data_dirs
            .iter()
            .map(|data| data.join("dconf/profile").join(profile_name)),
    );
    for path in paths {
        match read_profile(Some(&path), true) {
            Ok(profile) => return Ok(profile),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    if name.is_none() {
        Ok("user-db:user\n".into())
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "named dconf profile was not found in /etc or XDG_DATA_DIRS",
        ))
    }
}

fn read_profile(path: Option<&Path>, required: bool) -> io::Result<String> {
    let Some(path) = path else {
        return Ok("user-db:user\n".into());
    };
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound && !required => {
            return Ok("user-db:user\n".into());
        }
        Err(error) => return Err(error),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "dconf profile must be a regular file",
        ));
    }
    let mut data = Vec::new();
    file.take(PROFILE_LIMIT + 1).read_to_end(&mut data)?;
    if data.len() as u64 > PROFILE_LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "dconf profile exceeds 64 KiB",
        ));
    }
    String::from_utf8(data).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn compile(compiler: &Path, database: &Path, source: &Path) -> Result<(), SessionError> {
    let mut command = Command::new(compiler);
    command.arg("compile").arg(database).arg(source);
    run_command(command, true).map_err(|source| error("compile policy (install dconf)", source))
}

fn run_command(mut command: Command, cancellable: bool) -> io::Result<()> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).spawn()?;
    let deadline = Instant::now() + COMPILE_TIMEOUT;
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break Ok(()),
            Ok(Some(status)) => {
                break Err(io::Error::other(format!("settings helper exited {status}")));
            }
            Err(error) => break Err(error),
            Ok(None) if cancellable && SHUTDOWN_REQUESTED.load(Ordering::SeqCst) => {
                break Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "session shutdown requested",
                ));
            }
            Ok(None) if Instant::now() >= deadline => {
                break Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "settings helper exceeded five seconds",
                ));
            }
            Ok(None) => thread::sleep(Duration::from_millis(25)),
        }
    };
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

// The profile directory is unique to this supervisor, including across compositor restarts.
pub(super) fn session_target(profile: &Path) -> String {
    let instance = profile
        .parent()
        .and_then(Path::file_name)
        .expect("session profile directory");
    format!("knave-session@{}.target", instance.to_string_lossy())
}

const SESSION_KEYS: &[&str] = &[
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "XDP_KNAVE_SHELL_BINARY",
    "XDP_KNAVE_ENABLED",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_DESKTOP",
    "XDG_SESSION_TYPE",
];

fn owns_activation(profile: &Path, display: &str, environment: &[String]) -> bool {
    let has = |key: &str, value: &str| {
        environment
            .iter()
            .any(|entry| entry.split_once('=') == Some((key, value)))
    };
    !display.is_empty()
        && has("WAYLAND_DISPLAY", display)
        && has("XDG_CURRENT_DESKTOP", "Knave:Villain")
        && profile
            .to_str()
            .is_some_and(|path| has("DCONF_PROFILE", path))
}

fn manager_environment() -> io::Result<Vec<String>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        tokio::time::timeout(COMPILE_TIMEOUT, async {
            let bus = zbus::Connection::session().await?;
            let manager = zbus::Proxy::new(
                &bus,
                "org.freedesktop.systemd1",
                "/org/freedesktop/systemd1",
                "org.freedesktop.systemd1.Manager",
            )
            .await?;
            manager.get_property::<Vec<String>>("Environment").await
        })
        .await
        .map_err(io::Error::other)?
        .map_err(io::Error::other)
    })
}

impl Drop for Policy {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() {
            state.active = false;
        }
        // Only direct compositor activation creates this marker. Nested sessions
        // must never change the enclosing desktop's activation environment.
        let Ok(display) = fs::read_to_string(self.profile.with_extension("activated")) else {
            return;
        };
        let mut stop = Command::new("systemctl");
        stop.args(["--user", "stop", &session_target(&self.profile)]);
        if let Err(error) = run_command(stop, false) {
            eprintln!("knave-session: could not stop graphical session target: {error}");
        }
        match manager_environment() {
            Ok(environment) if !owns_activation(&self.profile, &display, &environment) => return,
            Err(error) => {
                eprintln!("knave-session: cannot verify activation ownership: {error}");
                if let Some(directory) = self.directory.take() {
                    let _ = directory.keep();
                }
                return;
            }
            Ok(_) => {}
        }
        if let Err(error) = self.restore_activation() {
            eprintln!(
                "knave-session: could not restore GTK activation settings: {error}; retaining {}",
                self.profile.display()
            );
            if let Some(directory) = self.directory.take() {
                let _ = directory.keep();
            }
        }
    }
}

impl Policy {
    fn restore_activation(&self) -> io::Result<()> {
        let restore = self.restore_activation_with(Path::new("dbus-update-activation-environment"));
        let mut unset = Command::new("systemctl");
        unset
            .args(["--user", "unset-environment"])
            .args(SESSION_KEYS);
        let cleanup = run_command(unset, false);
        restore.and(cleanup)
    }

    fn restore_activation_with(&self, updater: &Path) -> io::Result<()> {
        // D-Bus cannot unset activation variables. Keep one bounded runtime
        // fallback profile containing the original databases without our lock.
        let mut fallback = tempfile::NamedTempFile::new_in(
            self.fallback_profile
                .parent()
                .ok_or_else(|| io::Error::other("fallback profile parent missing"))?,
        )?;
        fallback.write_all(self.base.as_bytes())?;
        fallback
            .persist(&self.fallback_profile)
            .map_err(|error| error.error)?;
        let mut command = Command::new(updater);
        command
            .arg("--systemd")
            // The D-Bus activation API can overwrite but cannot delete keys.
            .args(SESSION_KEYS.iter().map(|key| format!("{key}=")))
            .arg(format!("DCONF_PROFILE={}", self.fallback_profile.display()))
            .arg(format!("GSETTINGS_BACKEND={}", self.original_backend))
            // GTK only enables portals for a value starting with `1`, so an
            // empty value restores the default when nothing was inherited.
            .arg(format!("GTK_USE_PORTAL={}", self.original_use_portal))
            .arg({
                let mut assignment = std::ffi::OsString::from("XDG_CONFIG_DIRS=");
                assignment.push(&self.original_config_dirs);
                assignment
            });
        run_command(command, false)
    }
}

fn append_config_dir(original: &std::ffi::OsStr, policy: &Path) -> io::Result<std::ffi::OsString> {
    let mut dirs: Vec<PathBuf> = env::split_paths(original).collect();
    dirs.push(policy.to_owned());
    env::join_paths(dirs).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}

fn error(step: &'static str, source: io::Error) -> SessionError {
    SessionError::SettingsPolicy { step, source }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_locks_only_layout_and_removes_runtime_on_drop() {
        let runtime = tempfile::tempdir().unwrap();
        let policy = Policy::create(
            runtime.path(),
            "user-db:user\n",
            Path::new("dconf"),
            knave_config::GTK_BUTTON_LAYOUT_STANDARD,
        )
        .unwrap();
        let path = policy.profile().to_owned();
        for version in ["gtk-3.0", "gtk-4.0"] {
            assert_eq!(
                fs::read_to_string(
                    path.parent()
                        .unwrap()
                        .join("gtk-config")
                        .join(version)
                        .join("settings.ini")
                )
                .unwrap(),
                "[Settings]\ngtk-decoration-layout=:minimize,maximize,close\n"
            );
        }
        let config = tempfile::tempdir().unwrap();
        let user_source = config.path().join("source");
        fs::create_dir(&user_source).unwrap();
        fs::create_dir(config.path().join("dconf")).unwrap();
        fs::write(user_source.join("user-settings"), "[org/gnome/desktop/wm/preferences]\nbutton-layout=':close'\n[org/gnome/desktop/interface]\nfont-name='Knave Test 12'\n").unwrap();
        compile(
            Path::new("dconf"),
            &config.path().join("dconf/user"),
            &user_source,
        )
        .unwrap();
        let query = |args: &[&str], profile: Option<&Path>| {
            let mut command = Command::new("gsettings");
            command
                .args(args)
                .env("XDG_CONFIG_HOME", config.path())
                .env_remove("DCONF_PROFILE");
            configure(&mut command, profile, Some(policy.gtk_config_dirs()));
            command.output().unwrap()
        };
        let args = ["get", "org.gnome.desktop.wm.preferences", "button-layout"];
        let original = query(&args, None).stdout;
        assert_eq!(original, b"':close'\n");
        assert_eq!(
            query(
                &["get", "org.gnome.desktop.interface", "font-name"],
                Some(&path)
            )
            .stdout,
            b"'Knave Test 12'\n"
        );
        assert_eq!(
            query(&args, Some(&path)).stdout,
            b"':minimize,maximize,close'\n"
        );
        assert_eq!(
            query(
                &[
                    "writable",
                    "org.gnome.desktop.wm.preferences",
                    "button-layout"
                ],
                Some(&path)
            )
            .stdout,
            b"false\n"
        );
        assert!(
            !query(
                &[
                    "set",
                    "org.gnome.desktop.wm.preferences",
                    "button-layout",
                    ":close"
                ],
                Some(&path)
            )
            .status
            .success()
        );
        assert_eq!(
            query(
                &["writable", "org.gnome.desktop.interface", "font-name"],
                Some(&path)
            )
            .stdout,
            b"true\n"
        );
        assert_eq!(query(&args, None).stdout, original);
        drop(policy);
        assert!(!path.exists());
    }
    #[cfg(unix)]
    #[test]
    fn invalid_runtime_config_path_is_a_typed_error_and_cleans_up() {
        let runtime = tempfile::tempdir().unwrap();
        let bad_runtime = runtime.path().join("bad:runtime");
        fs::create_dir(&bad_runtime).unwrap();
        let error = match Policy::create(
            &bad_runtime,
            "user-db:user\n",
            Path::new("dconf"),
            knave_config::GTK_BUTTON_LAYOUT_STANDARD,
        ) {
            Ok(_) => panic!("a colon in XDG_CONFIG_DIRS must be rejected"),
            Err(error) => error,
        };
        assert!(matches!(
            error,
            SessionError::SettingsPolicy {
                step: "prepare GTK config path",
                ..
            }
        ));
        assert_eq!(fs::read_dir(bad_runtime).unwrap().count(), 0);
    }

    #[test]
    fn logout_requires_the_same_session_even_if_the_socket_name_is_reused() {
        let profile = Path::new("/run/user/42/knave-gtk-settings-abc/profile");
        let mut environment = vec![
            format!("DCONF_PROFILE={}", profile.display()),
            "WAYLAND_DISPLAY=wayland-0".into(),
            "XDG_CURRENT_DESKTOP=Knave:Villain".into(),
        ];
        assert!(owns_activation(profile, "wayland-0", &environment));
        assert!(!owns_activation(profile, "wayland-1", &environment));
        assert!(!owns_activation(
            Path::new("/other/profile"),
            "wayland-0",
            &environment
        ));
        environment.pop();
        assert!(!owns_activation(profile, "wayland-0", &environment));
        assert_eq!(
            session_target(profile),
            "knave-session@knave-gtk-settings-abc.target"
        );
    }

    #[test]
    fn direct_logout_clears_activation_only_for_its_owner() {
        use std::os::unix::fs::PermissionsExt;
        const CHILD: &str = "KNAVE_TEST_PRIVATE_ACTIVATION";
        if env::var_os(CHILD).is_none() {
            let root = tempfile::tempdir().unwrap();
            for helper in ["systemctl", "dbus-update-activation-environment"] {
                let path = root.path().join(helper);
                fs::write(
                    &path,
                    "#!/bin/sh\necho \"${0##*/} $*\" >> \"$KNAVE_TEST_PRIVATE_ACTIVATION/calls\"\n",
                )
                .unwrap();
                fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
            }
            let status = Command::new("dbus-run-session")
                .arg("--")
                .arg(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "gtk_settings::tests::direct_logout_clears_activation_only_for_its_owner",
                    "--nocapture",
                ])
                .env(CHILD, root.path())
                .env(
                    "PATH",
                    env::join_paths(
                        std::iter::once(root.path().to_owned())
                            .chain(env::split_paths(&env::var_os("PATH").unwrap())),
                    )
                    .unwrap(),
                )
                .status()
                .unwrap();
            assert!(status.success());
            assert!(root.path().join("calls").is_file());
            return;
        }

        struct Manager(Vec<String>);
        #[zbus::interface(name = "org.freedesktop.systemd1.Manager")]
        impl Manager {
            #[zbus(property)]
            fn environment(&self) -> Vec<String> {
                self.0.clone()
            }
        }

        let root = PathBuf::from(env::var_os(CHILD).unwrap());
        let calls = root.join("calls");
        let new_policy = || {
            Policy::create(
                &root,
                "user-db:user\n",
                Path::new("dconf"),
                knave_config::GTK_BUTTON_LAYOUT_STANDARD,
            )
            .unwrap()
        };
        drop(new_policy());
        assert!(!calls.exists());
        println!("Nested session left activation untouched");

        let owner = new_policy();
        let other = new_policy();
        let manager = Manager(vec![
            format!("DCONF_PROFILE={}", owner.profile.display()),
            "WAYLAND_DISPLAY=wayland-1".into(),
            "XDG_CURRENT_DESKTOP=Knave:Villain".into(),
        ]);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _manager = runtime.block_on(async {
            zbus::connection::Builder::session()
                .unwrap()
                .name("org.freedesktop.systemd1")
                .unwrap()
                .serve_at("/org/freedesktop/systemd1", manager)
                .unwrap()
                .build()
                .await
                .unwrap()
        });
        runtime.block_on(async {
            tokio::task::spawn_blocking(move || {
                for policy in [&owner, &other] {
                    fs::write(policy.profile.with_extension("activated"), "wayland-1").unwrap();
                }
                let unit = session_target(&other.profile);
                drop(other);
                assert_eq!(
                    fs::read_to_string(&calls).unwrap().trim(),
                    format!("systemctl --user stop {unit}")
                );
                println!("Older session preserved the current owner's environment");
                let unit = session_target(&owner.profile);
                drop(owner);
                let actual = fs::read_to_string(calls).unwrap();
                assert!(actual.contains(&format!("systemctl --user stop {unit}")));
                assert!(actual.contains(&format!(
                    "systemctl --user unset-environment {}",
                    SESSION_KEYS.join(" ")
                )));
                for key in SESSION_KEYS {
                    assert!(actual.contains(&format!(" {key}= ")));
                }
                assert!(actual.contains(" GTK_USE_PORTAL="));
                println!(
                    "Logout stopped its target and cleared {}",
                    SESSION_KEYS.join(", ")
                );
            })
            .await
            .unwrap();
        });
    }

    #[test]
    fn configured_children_read_gtk_settings_from_the_portal() {
        let mut command = Command::new("true");
        configure(&mut command, Some(Path::new("/run/profile")), None);
        assert!(
            command
                .get_envs()
                .any(|(key, value)| key == "GTK_USE_PORTAL" && value == Some("1".as_ref()))
        );
        let mut command = Command::new("true");
        configure(&mut command, None, None);
        assert_eq!(command.get_envs().count(), 0);
    }

    #[test]
    fn activation_fallback_retains_only_the_original_profile() {
        let runtime = tempfile::tempdir().unwrap();
        let base = "user-db:user\nsystem-db:site\n";
        let policy = Policy::create(
            runtime.path(),
            base,
            Path::new("dconf"),
            knave_config::GTK_BUTTON_LAYOUT_STANDARD,
        )
        .unwrap();
        policy
            .restore_activation_with(Path::new("/bin/true"))
            .unwrap();
        assert_eq!(fs::read_to_string(&policy.fallback_profile).unwrap(), base);
        let active_profile = policy.profile().to_owned();
        let fallback = policy.fallback_profile.clone();
        drop(policy);
        assert!(!active_profile.exists());
        assert_eq!(fs::read_to_string(fallback).unwrap(), base);
    }

    #[test]
    fn named_and_default_profiles_follow_dconf_search_order() {
        let root = tempfile::tempdir().unwrap();
        let system = root.path().join("etc");
        let data = root.path().join("share");
        let runtime = root.path().join("runtime");
        fs::create_dir_all(&system).unwrap();
        fs::create_dir_all(data.join("dconf/profile")).unwrap();
        fs::create_dir_all(&runtime).unwrap();
        let dirs = [data.clone()];
        fs::write(data.join("dconf/profile/site"), "user-db:xdg\n").unwrap();
        assert_eq!(
            inherited_profile(Some(std::ffi::OsStr::new("site")), &runtime, &system, &dirs)
                .unwrap(),
            "user-db:xdg\n"
        );
        fs::write(system.join("site"), "user-db:etc\n").unwrap();
        assert_eq!(
            inherited_profile(Some(std::ffi::OsStr::new("site")), &runtime, &system, &dirs)
                .unwrap(),
            "user-db:etc\n"
        );
        assert_eq!(
            inherited_profile(None, &runtime, &system, &dirs).unwrap(),
            "user-db:user\n"
        );
        fs::write(data.join("dconf/profile/user"), "user-db:default\n").unwrap();
        assert_eq!(
            inherited_profile(None, &runtime, &system, &dirs).unwrap(),
            "user-db:default\n"
        );
        fs::create_dir(runtime.join("dconf")).unwrap();
        fs::write(runtime.join("dconf/profile"), "user-db:runtime\n").unwrap();
        assert_eq!(
            inherited_profile(None, &runtime, &system, &dirs).unwrap(),
            "user-db:runtime\n"
        );
    }

    #[test]
    fn runtime_comment_delimiter_cannot_disable_the_lock() {
        let root = tempfile::tempdir().unwrap();
        let runtime = root.path().join("runtime#comment");
        fs::create_dir(&runtime).unwrap();
        assert!(
            Policy::create(
                &runtime,
                "user-db:user\n",
                Path::new("dconf"),
                knave_config::GTK_BUTTON_LAYOUT_STANDARD,
            )
            .is_err()
        );
        assert_eq!(fs::read_dir(runtime).unwrap().count(), 0);
    }

    #[test]
    fn inherited_profile_is_bounded_and_compiler_errors_clean_up() {
        let runtime = tempfile::tempdir().unwrap();
        let path = runtime.path().join("base");
        fs::write(&path, "user-db:custom\nsystem-db:site\n").unwrap();
        assert_eq!(
            read_profile(Some(&path), true).unwrap(),
            "user-db:custom\nsystem-db:site\n"
        );
        fs::write(&path, vec![b'x'; PROFILE_LIMIT as usize + 1]).unwrap();
        assert!(read_profile(Some(&path), true).is_err());
        assert!(read_profile(Some(&runtime.path().join("missing")), true).is_err());
        assert!(
            Policy::create(
                runtime.path(),
                "user-db:user",
                Path::new("/bin/false"),
                knave_config::GTK_BUTTON_LAYOUT_STANDARD,
            )
            .is_err()
        );
        assert_eq!(fs::read_dir(runtime.path()).unwrap().count(), 1);
    }

    #[test]
    fn policy_reloader_updates_locked_layout_and_gtk_ini_atomically() {
        let runtime = tempfile::tempdir().unwrap();
        let policy = Policy::create(
            runtime.path(),
            "user-db:user\n",
            Path::new("dconf"),
            knave_config::GTK_BUTTON_LAYOUT_STANDARD,
        )
        .unwrap();
        let reloader = policy.reloader();
        let path = policy.profile().to_owned();
        let dir = path.parent().unwrap().to_owned();
        let config = tempfile::tempdir().unwrap();

        let query = |args: &[&str]| {
            let mut command = Command::new("gsettings");
            command
                .args(args)
                .env("XDG_CONFIG_HOME", config.path())
                .env_remove("DCONF_PROFILE");
            configure(&mut command, Some(&path), Some(policy.gtk_config_dirs()));
            command.output().unwrap()
        };
        let get_args = ["get", "org.gnome.desktop.wm.preferences", "button-layout"];
        let writable_args = [
            "writable",
            "org.gnome.desktop.wm.preferences",
            "button-layout",
        ];

        assert_eq!(query(&get_args).stdout, b"':minimize,maximize,close'\n");
        assert_eq!(query(&writable_args).stdout, b"false\n");

        reloader
            .update(knave_config::GTK_BUTTON_LAYOUT_NONE)
            .unwrap();
        assert_eq!(query(&get_args).stdout, b"':'\n");
        assert_eq!(query(&writable_args).stdout, b"false\n");
        for version in ["gtk-3.0", "gtk-4.0"] {
            assert_eq!(
                fs::read_to_string(dir.join("gtk-config").join(version).join("settings.ini"))
                    .unwrap(),
                "[Settings]\ngtk-decoration-layout=:\n"
            );
        }

        reloader
            .update(knave_config::GTK_BUTTON_LAYOUT_STANDARD)
            .unwrap();
        assert_eq!(query(&get_args).stdout, b"':minimize,maximize,close'\n");
        assert_eq!(query(&writable_args).stdout, b"false\n");
        for version in ["gtk-3.0", "gtk-4.0"] {
            assert_eq!(
                fs::read_to_string(dir.join("gtk-config").join(version).join("settings.ini"))
                    .unwrap(),
                "[Settings]\ngtk-decoration-layout=:minimize,maximize,close\n"
            );
        }

        for invalid in ["bad'quote", "bad\nline", "bad\rreturn"] {
            assert!(reloader.update(invalid).is_err());
            assert!(
                Policy::create(
                    runtime.path(),
                    "user-db:user\n",
                    Path::new("dconf"),
                    invalid
                )
                .is_err()
            );
        }

        drop(policy);
        assert!(!dir.exists());
        // Updating after Policy::drop is a clean no-op and does not recreate files.
        reloader
            .update(knave_config::GTK_BUTTON_LAYOUT_NONE)
            .unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn policy_can_start_with_none_button_layout() {
        let runtime = tempfile::tempdir().unwrap();
        let policy = Policy::create(
            runtime.path(),
            "user-db:user\n",
            Path::new("dconf"),
            knave_config::GTK_BUTTON_LAYOUT_NONE,
        )
        .unwrap();
        let path = policy.profile().to_owned();
        for version in ["gtk-3.0", "gtk-4.0"] {
            assert_eq!(
                fs::read_to_string(
                    path.parent()
                        .unwrap()
                        .join("gtk-config")
                        .join(version)
                        .join("settings.ini")
                )
                .unwrap(),
                "[Settings]\ngtk-decoration-layout=:\n"
            );
        }
        let config = tempfile::tempdir().unwrap();
        let mut command = Command::new("gsettings");
        command
            .args(["get", "org.gnome.desktop.wm.preferences", "button-layout"])
            .env("XDG_CONFIG_HOME", config.path())
            .env_remove("DCONF_PROFILE");
        configure(&mut command, Some(&path), Some(policy.gtk_config_dirs()));
        assert_eq!(command.output().unwrap().stdout, b"':'\n");
    }
}
