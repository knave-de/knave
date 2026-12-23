//! Exercise the real supervisor in isolated processes with socket-owning children.
use std::{
    env, fs,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::Path,
    process::{Child, Command, ExitStatus},
    thread,
    time::{Duration, Instant},
};

fn wait_until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(Instant::now() < deadline, "lifecycle fixture timed out");
        thread::sleep(Duration::from_millis(10));
    }
}

struct Session(Child);
impl Session {
    fn wait(&mut self) -> ExitStatus {
        let mut status = None;
        wait_until(|| {
            status = self.0.try_wait().unwrap();
            status.is_some()
        });
        status.unwrap()
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Fixture {
    directory: tempfile::TempDir,
    user_gtk_settings: std::path::PathBuf,
    user_settings: &'static str,
    _bus: Session,
    session: Session,
}

impl Fixture {
    fn root(&self) -> &Path {
        self.directory.path()
    }
}

fn start_fixture(status: &str, restart: bool, secondary: bool) -> Fixture {
    start_fixture_with_config(
        status,
        restart,
        secondary,
        "",
        "",
        knave_config::GTK_BUTTON_LAYOUT_STANDARD,
        |_| {},
    )
}

fn start_fixture_with_config(
    status: &str,
    restart: bool,
    secondary: bool,
    extra_session_config: &str,
    extra_config: &str,
    expected_button_layout: &str,
    setup: impl FnOnce(&Path),
) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    setup(root);
    let user_gtk = root.join("gtk-4.0");
    fs::create_dir(&user_gtk).unwrap();
    let user_settings = "[Settings]\ngtk-font-name=Sans 13\n";
    let user_gtk_settings = user_gtk.join("settings.ini");
    fs::write(&user_gtk_settings, user_settings).unwrap();
    let inherited_dirs = env::join_paths([root.join("system-a"), root.join("system-b")]).unwrap();
    let wrapper = root.join("component");
    // Shell quoting preserves paths containing spaces or apostrophes.
    let executable = env::current_exe().unwrap();
    let quoted = executable.to_str().unwrap().replace('\'', "'\\''");
    fs::write(
        &wrapper,
        format!("#!/bin/sh\nshift; [ \"$1\" = shell ] && shift\nexport KNAVE_LIFECYCLE_TEST_ROLE=\"$1\"\nexport KNAVE_LIFECYCLE_TEST_ARGS=\"$*\"\nexec '{quoted}' --ignored --exact component --nocapture\n"),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    let config_dir = root.join("knave");
    fs::create_dir(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        format!(
            "[session]\nbackend = \"tty\"\nrestart_on_failure = {restart}\n{extra_session_config}[shell]\nstart_overview_service = false\n[notifications]\nenabled = false\n{extra_config}",
        ),
    )
    .unwrap();
    // Every real session service stays on a private bus, including parallel fixtures.
    let mut bus = Session(
        Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut address = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(bus.0.stdout.take().unwrap()),
        &mut address,
    )
    .unwrap();
    let session = Session(
        Command::new(env::current_exe().unwrap())
            .args(["--ignored", "--exact", "supervisor", "--nocapture"])
            .env("KNAVE_LIFECYCLE_TEST_EXECUTABLE", &wrapper)
            .env("DBUS_SESSION_BUS_ADDRESS", address.trim())
            .env("XDG_RUNTIME_DIR", root)
            .env("XDG_CONFIG_HOME", root)
            .env("XDG_CONFIG_DIRS", inherited_dirs)
            .env("KNAVE_LIFECYCLE_TEST_ROOT", root)
            .env("KNAVE_LIFECYCLE_TEST_EXIT", status)
            .env(
                "KNAVE_LIFECYCLE_TEST_EXPECTED_LAYOUT",
                expected_button_layout,
            )
            .env(
                "KNAVE_LIFECYCLE_TEST_OUTPUTS",
                if secondary { "2" } else { "1" },
            )
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("KNAVE_CONFIG")
            .env_remove("KNAVE_SOCKET")
            .spawn()
            .unwrap(),
    );
    wait_until(|| root.join("shells").exists());
    wait_until(|| root.join("host-started").exists());
    wait_until(|| root.join("host-args").exists());
    Fixture {
        directory,
        user_gtk_settings,
        user_settings,
        _bus: bus,
        session,
    }
}

fn recorded_pids(root: &Path, log: &str) -> Vec<String> {
    fs::read_to_string(root.join(log))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn assert_policy_cleaned(fixture: &Fixture) {
    let policy = fs::read_to_string(fixture.root().join("settings-profile")).unwrap();
    assert!(
        !Path::new(&policy).exists(),
        "session settings policy survived shutdown"
    );
    assert!(
        !Path::new(&policy)
            .parent()
            .unwrap()
            .join("gtk-config")
            .exists(),
        "session GTK fallback survived shutdown"
    );
    assert_eq!(
        fs::read_to_string(&fixture.user_gtk_settings).unwrap(),
        fixture.user_settings
    );
}

fn exercise(status: &str, restart: bool, launches: usize, success: bool, secondary: bool) {
    let mut fixture = start_fixture(status, restart, secondary);
    let root = fixture.root().to_path_buf();
    if status == "bar-crash" {
        let pid = |role: &str| {
            fs::read_to_string(root.join(format!("{role}-started")))
                .ok()?
                .parse::<i32>()
                .ok()
        };
        let host_args = fs::read_to_string(root.join("host-args")).unwrap();
        assert_eq!(
            host_args
                .split_whitespace()
                .any(|arg| arg == "bar-secondary"),
            secondary
        );
        for attempt in 0..=if restart { 3 } else { 0 } {
            let host = pid("host").unwrap();
            assert_eq!(unsafe { libc::kill(host, libc::SIGKILL) }, 0);
            wait_until(|| !Path::new(&format!("/proc/{host}")).exists());
            if restart && attempt < 3 {
                wait_until(|| pid("host").is_some_and(|new| new != host));
            } else {
                thread::sleep(Duration::from_millis(650));
                assert_eq!(pid("host"), Some(host));
            }
        }
        assert!(fixture.session.0.try_wait().unwrap().is_none());
    }
    fs::write(root.join("quit"), "").unwrap();
    assert_eq!(fixture.session.wait().success(), success);
    assert_policy_cleaned(&fixture);
    assert_eq!(recorded_pids(&root, "compositors").len(), launches);
    let host_args = fs::read_to_string(root.join("host-args")).unwrap();
    assert_eq!(
        host_args
            .split_whitespace()
            .any(|arg| arg == "bar-secondary"),
        secondary
    );
    // Wallpapers run inside the host, one per output.
    let roles: Vec<_> = host_args.split_whitespace().collect();
    assert!(roles.contains(&"wallpaper"), "{host_args}");
    assert_eq!(roles.contains(&"wallpaper-secondary"), secondary);
    // Direct sessions host the Polkit agent, so it restarts with the host.
    assert!(
        host_args
            .split_whitespace()
            .any(|arg| arg == "polkit-agent"),
        "host roles lack the Polkit agent: {host_args}"
    );
    for pid in recorded_pids(&root, "shells") {
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists(),
            "unreaped shell {pid}"
        );
    }
}

#[test]
fn exhausted_bar_leaves_session_running() {
    exercise("bar-crash", true, 1, true, true);
}

#[test]
fn disabled_bar_restart_leaves_session_running() {
    exercise("bar-crash", false, 1, true, true);
}

#[test]
fn clean_compositor_exit_ends_session_with_restarts_enabled() {
    exercise("0", true, 1, true, false);
}

#[test]
fn clean_compositor_exit_ends_session_with_restarts_disabled() {
    exercise("0", false, 1, true, false);
}

#[test]
fn compositor_failure_uses_bounded_restart_budget() {
    exercise("1", true, 4, false, false);
}

#[test]
fn compositor_failure_respects_disabled_restarts() {
    exercise("1", false, 1, false, false);
}

#[test]
fn compositor_signal_restarts_on_the_same_stale_socket() {
    exercise("signal", true, 4, false, false);
}

#[test]
fn two_displays_start_two_bars_and_reap_them_on_exit() {
    exercise("0", true, 1, true, true);
}

#[test]
fn sighup_stops_session_and_reaps_children() {
    let mut fixture = start_fixture("0", true, false);
    let root = fixture.root().to_path_buf();
    let pids: Vec<_> = recorded_pids(&root, "compositors")
        .into_iter()
        .chain(recorded_pids(&root, "shells"))
        .collect();
    assert!(!pids.is_empty());
    assert_eq!(
        unsafe { libc::kill(fixture.session.0.id() as libc::pid_t, libc::SIGHUP) },
        0
    );
    assert!(fixture.session.wait().success());
    assert_policy_cleaned(&fixture);
    for pid in pids {
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists(),
            "unreaped child {pid} after SIGHUP"
        );
    }
}

#[test]
fn killed_supervisor_terminates_managed_children_via_pdeathsig() {
    let mut fixture = start_fixture("0", true, false);
    let root = fixture.root().to_path_buf();
    let pids: Vec<_> = recorded_pids(&root, "compositors")
        .into_iter()
        .chain(recorded_pids(&root, "shells"))
        .collect();
    assert!(!pids.is_empty());
    assert_eq!(
        unsafe { libc::kill(fixture.session.0.id() as libc::pid_t, libc::SIGKILL) },
        0
    );
    assert!(!fixture.session.wait().success());
    wait_until(|| {
        pids.iter()
            .all(|pid| !Path::new(&format!("/proc/{pid}")).exists())
    });
}

#[test]
fn disabled_titlebars_hide_gtk_window_controls_in_auto_mode() {
    let mut fixture = start_fixture_with_config(
        "0",
        false,
        false,
        "",
        "[compositor.titlebar]\nenabled = false\n",
        knave_config::GTK_BUTTON_LAYOUT_NONE,
        |_| {},
    );
    fs::write(fixture.root().join("quit"), "").unwrap();
    assert!(fixture.session.wait().success());
    assert_policy_cleaned(&fixture);
}

#[test]
fn explicit_standard_window_controls_decouple_from_disabled_titlebars() {
    let mut fixture = start_fixture_with_config(
        "0",
        false,
        false,
        "window_controls = \"standard\"\n",
        "[compositor.titlebar]\nenabled = false\n",
        knave_config::GTK_BUTTON_LAYOUT_STANDARD,
        |_| {},
    );
    fs::write(fixture.root().join("quit"), "").unwrap();
    assert!(fixture.session.wait().success());
    assert_policy_cleaned(&fixture);
}

#[test]
fn login_sessions_start_configured_and_xdg_autostart_commands() {
    let mut fixture = start_fixture_with_config(
        "0",
        false,
        false,
        "[[session.startup]]\ncommand = [\"/bin/sh\", \"-c\", \"printf configured > \\\"$KNAVE_LIFECYCLE_TEST_ROOT/started-configured\\\"\"]\n",
        "",
        knave_config::GTK_BUTTON_LAYOUT_STANDARD,
        |root| {
            let mark = root.join("mark");
            fs::write(
                &mark,
                "#!/bin/sh\nprintf '%s' \"$XDG_CURRENT_DESKTOP\" > \"$KNAVE_LIFECYCLE_TEST_ROOT/started-$1\"\n",
            )
            .unwrap();
            fs::set_permissions(&mark, fs::Permissions::from_mode(0o700)).unwrap();
            let entry = |dir: &str, name: &str, body: &str| {
                let dir = root.join(dir).join("autostart");
                fs::create_dir_all(&dir).unwrap();
                fs::write(
                    dir.join(format!("{name}.desktop")),
                    format!(
                        "[Desktop Entry]\nType=Application\nName={name}\nExec=\"{}\" {name}\n{body}",
                        mark.display()
                    ),
                )
                .unwrap();
            };
            // XDG_CONFIG_HOME is the fixture root; system-a precedes system-b.
            entry(".", "user", "");
            entry(".", "masked", "Hidden=true\n");
            entry("system-a", "masked", "");
            entry("system-a", "system", "OnlyShowIn=Knave;\n");
            entry("system-b", "system", "Exec=lower-priority-copy\n");
            entry("system-b", "gnome", "OnlyShowIn=GNOME;\n");
            entry("system-b", "off", "X-GNOME-Autostart-enabled=false\n");
        },
    );
    let root = fixture.root().to_path_buf();
    let started = |name: &str| fs::read_to_string(root.join(format!("started-{name}"))).ok();
    wait_until(|| {
        ["configured", "user", "system"]
            .iter()
            .all(|name| started(name).is_some())
    });
    assert_eq!(started("user").as_deref(), Some("Knave:Villain"));
    fs::write(root.join("quit"), "").unwrap();
    assert!(fixture.session.wait().success());
    for name in ["masked", "gnome", "off"] {
        assert_eq!(started(name), None, "{name} must not autostart");
    }
}

#[test]
#[ignore = "subprocess fixture"]
fn component() {
    use std::io::Write;
    let root = env::var_os("KNAVE_LIFECYCLE_TEST_ROOT").unwrap();
    let root = Path::new(&root);
    let pid = std::process::id();
    let policy =
        Path::new(&env::var_os("DCONF_PROFILE").expect("session settings policy")).to_owned();
    assert!(policy.is_file());
    assert_eq!(
        env::var_os("KNAVE_GTK_SETTINGS_PROFILE").as_deref(),
        Some(policy.as_os_str())
    );
    assert_eq!(env::var("GSETTINGS_BACKEND").as_deref(), Ok("dconf"));
    let gtk_config = policy.parent().unwrap().join("gtk-config");
    assert_eq!(
        env::split_paths(&env::var_os("XDG_CONFIG_DIRS").expect("session GTK config path"))
            .collect::<Vec<_>>(),
        vec![
            root.join("system-a"),
            root.join("system-b"),
            gtk_config.clone()
        ],
        "every desktop child must preserve inherited defaults and receive the session fallback"
    );
    let expected_layout = env::var("KNAVE_LIFECYCLE_TEST_EXPECTED_LAYOUT")
        .unwrap_or_else(|_| knave_config::GTK_BUTTON_LAYOUT_STANDARD.into());
    assert_eq!(
        fs::read_to_string(gtk_config.join("gtk-4.0/settings.ini")).unwrap(),
        format!("[Settings]\ngtk-decoration-layout={expected_layout}\n")
    );
    let shell = env::var_os("WAYLAND_DISPLAY");
    let log = if shell.is_some() {
        "shells"
    } else {
        "compositors"
    };
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join(log))
        .unwrap();
    file.write_all(format!("{pid}\n").as_bytes()).unwrap();
    if shell.is_none() {
        fs::write(
            root.join("settings-profile"),
            policy.to_string_lossy().as_bytes(),
        )
        .unwrap();
    }
    if let Some(display) = shell {
        let role = env::var("KNAVE_LIFECYCLE_TEST_ROLE").unwrap();
        let args = env::var("KNAVE_LIFECYCLE_TEST_ARGS").unwrap_or_default();
        if role == "host" {
            fs::write(root.join("host-started"), pid.to_string()).unwrap();
            fs::write(root.join("host-args"), args).unwrap();
        }
        fs::write(root.join(display).with_extension("ready"), "").unwrap();
        thread::sleep(Duration::from_secs(15));
    } else {
        let status = env::var("KNAVE_LIFECYCLE_TEST_EXIT").unwrap();
        let socket = root.join(if status == "signal" {
            "wayland-1".into()
        } else {
            format!("wayland-{pid}")
        });
        let desktop_socket = knave_desktop_api::socket_path_for_display(
            root.as_os_str(),
            socket.file_name().unwrap(),
        );
        fs::create_dir_all(desktop_socket.parent().unwrap()).unwrap();
        if status == "signal" && socket.exists() {
            // Villain replaces both stale endpoints after SIGKILL.
            fs::remove_file(&socket).unwrap();
            fs::remove_file(&desktop_socket).unwrap();
            fs::remove_file(socket.with_extension("ready")).unwrap();
        }
        let desktop = UnixListener::bind(desktop_socket).unwrap();
        let _listener = UnixListener::bind(&socket).unwrap();
        send_workspace_snapshot(&desktop);
        thread::spawn(move || answer_later_requests(&desktop));
        wait_until(|| root.join("quit").exists() && socket.with_extension("ready").exists());
        if status == "signal" {
            unsafe {
                libc::raise(libc::SIGKILL);
            }
        }
        fs::remove_file(socket).unwrap();
        if status == "bar-crash" {
            return;
        }
        std::process::exit(status.parse().unwrap());
    }
}

/// Answer post-startup queries the way a compositor without XWayland does.
fn answer_later_requests(listener: &UnixListener) {
    use knave_desktop_api::{DesktopQuery, DesktopRequest, DesktopResponse, XWaylandStatus};
    use std::io::{BufRead, BufReader, Write};
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { return };
        // Clients such as the reload subscription hold their connection open.
        thread::spawn(move || {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            while matches!(reader.read_line(&mut request), Ok(1..)) {
                let response = match serde_json::from_str(&request) {
                    Ok(DesktopRequest::Query(DesktopQuery::XWaylandStatus)) => {
                        DesktopResponse::XWaylandStatus(XWaylandStatus::Unavailable)
                    }
                    Ok(DesktopRequest::Dispatch(_)) => DesktopResponse::Ok,
                    _ => {
                        request.clear();
                        continue;
                    }
                };
                request.clear();
                let _ = serde_json::to_writer(&mut stream, &response);
                let _ = writeln!(stream);
            }
        });
    }
}

fn send_workspace_snapshot(listener: &UnixListener) {
    use knave_desktop_api::{
        DesktopQuery, DesktopRequest, DesktopResponse, WorkspaceId, WorkspaceSummary,
    };
    use std::io::{BufRead, BufReader, Write};
    // In-session services such as Quick Settings may reach a new compositor
    // before the supervisor's output query; acknowledge their commands.
    let mut stream = loop {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(&stream).read_line(&mut request).unwrap();
        match serde_json::from_str(&request).unwrap() {
            DesktopRequest::Query(DesktopQuery::Workspaces) => break stream,
            DesktopRequest::Dispatch(_) => {
                serde_json::to_writer(&mut stream, &DesktopResponse::Ok).unwrap();
                writeln!(stream).unwrap();
            }
            other => panic!("unexpected desktop request before the output query: {other:?}"),
        }
    };
    let outputs: u32 = env::var("KNAVE_LIFECYCLE_TEST_OUTPUTS")
        .unwrap()
        .parse()
        .unwrap();
    let workspaces = (1..=outputs)
        .map(|number| WorkspaceSummary {
            workspace: WorkspaceId(number),
            number,
            owner: None,
            active: number == 1,
            output: Some(format!("output-{number}")),
            window_count: 0,
            visible_window_count: 0,
        })
        .collect();
    serde_json::to_writer(&mut stream, &DesktopResponse::Workspaces(workspaces)).unwrap();
    writeln!(stream).unwrap();
}

#[test]
#[ignore = "subprocess supervisor fixture"]
fn supervisor() {
    let config = knave_config::ConfigDocument::at_default_path().unwrap();
    let executable = env::var_os("KNAVE_LIFECYCLE_TEST_EXECUTABLE").unwrap();
    if let Err(error) =
        knave_session::run_with_executable(config.config().clone(), Path::new(&executable))
    {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
