use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    process::Command,
    thread,
};

fn knave() -> Command {
    Command::new(env!("CARGO_BIN_EXE_knave"))
}

#[test]
fn internal_dispatch_rejects_malformed_modes_without_starting_a_desktop() {
    for args in [
        vec!["--internal"],
        vec!["--internal", "unknown"],
        vec!["--internal", "compositor", "--bogus"],
        vec!["--internal", "quick-settings-service"],
        vec!["--internal", "charge-limit", "BAT0"],
        vec!["--internal", "charge-limit", "BAT0", "not-a-number"],
        vec!["session", "start", "extra"],
        vec!["config", "init", "extra"],
        vec!["version", "extra"],
        vec!["update", "extra"],
        vec!["update", "--check", "extra"],
        vec!["update", "--bogus"],
    ] {
        let output = knave().args(&args).output().unwrap();
        assert!(!output.status.success(), "unexpected success: {args:?}");
    }
    for args in [
        vec!["--help"],
        vec!["version"],
        vec!["--internal", "compositor", "--help"],
        vec!["--internal", "shell", "--check", "bar"],
        vec!["--internal", "shell", "--check", "overview"],
    ] {
        let output = knave().args(&args).output().unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn checks_reject_configuration_the_compositor_cannot_load() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    let check = |command: &str| {
        knave()
            .args([command, "check"])
            .env("KNAVE_CONFIG", &path)
            .output()
            .unwrap()
    };
    let bind = |keys: &str, dispatch: &str, args: &str| {
        format!("[[compositor.bind]]\nkeys = '{keys}'\ndispatch = '{dispatch}'\nargs = {args}\n")
    };
    for (source, expected) in [
        (bind("MOD+\\", "close", "[]"), "unknown key name"),
        (bind("MOD+B", "workspace", "['']"), "must be a number"),
        (bind("MOD+B", "missing", "[]"), "unknown dispatch"),
        ("[compositor]\nmodkey = 'Hyper'\n".into(), "modkey"),
        (
            "[compositor]\nenvironment_file = 'missing'\n".into(),
            "could not read",
        ),
        (
            "[compositor.keyboard]\nlayout = 'no-such-layout'\n".into(),
            "invalid keyboard map",
        ),
        ("[shell.bar]\nheight = 9000\n".into(), "shell.bar.height"),
    ] {
        std::fs::write(&path, &source).unwrap();
        for command in ["config", "session"] {
            let output = check(command);
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{command} accepted {source}");
            assert!(error.contains(expected), "{source}: {error}");
        }
    }

    std::fs::write(&path, bind("MOD+backslash", "workspace", "['2']")).unwrap();
    for command in ["config", "session"] {
        let output = check(command);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    std::fs::write(directory.path().join("environment"), "NOT VALID=1\n").unwrap();
    assert!(!check("config").status.success());
}

#[test]
fn public_control_commands_adapt_to_private_transport() {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("desktop.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(
            line.trim(),
            r#"{"type":"query","payload":{"query":"windows"}}"#
        );
        stream
            .write_all(b"{\"type\":\"windows\",\"payload\":[]}\n")
            .unwrap();
    });
    let output = knave()
        .arg("windows")
        .env("KNAVE_SOCKET", &socket)
        .output()
        .unwrap();
    server.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("windows"));
}

/// A user-mode install of 0.0.1 and a release site, all under one directory.
struct UpdateFixture {
    directory: tempfile::TempDir,
}

impl UpdateFixture {
    fn new(stable: &str, installer_exit: i32) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        std::fs::create_dir_all(path.join("site/releases")).unwrap();
        std::fs::write(
            path.join("record"),
            "release=0.0.1\nchannel=stable\nmode=user\nsession=no\n",
        )
        .unwrap();
        std::fs::write(path.join("site/releases/stable"), format!("{stable}\n")).unwrap();
        std::fs::write(
            path.join("site/install.sh"),
            format!(
                "echo \"installer: $*\"\necho \"$*\" > {}\nexit {installer_exit}\n",
                path.join("args").display()
            ),
        )
        .unwrap();
        Self { directory }
    }

    fn knave(&self, args: &[&str]) -> std::process::Output {
        let path = self.directory.path();
        knave()
            .args(args)
            .env("KNAVE_UPDATE_RECORD", path.join("record"))
            .env(
                "KNAVE_UPDATE_SITE_URL",
                format!("file://{}", path.join("site").display()),
            )
            .env("XDG_STATE_HOME", path.join("state"))
            .output()
            .unwrap()
    }
}

#[test]
fn update_check_reports_installed_and_available_versions() {
    let newer = UpdateFixture::new("0.0.2", 0).knave(&["update", "--check"]);
    assert!(newer.status.success());
    let text = String::from_utf8_lossy(&newer.stdout);
    assert!(
        text.contains("installed: 0.0.1 (stable, user install)"),
        "{text}"
    );
    assert!(text.contains("available: 0.0.2"), "{text}");
    assert!(text.contains("update available"), "{text}");

    let current = UpdateFixture::new("0.0.1", 0).knave(&["update", "--check"]);
    assert!(current.status.success());
    assert!(String::from_utf8_lossy(&current.stdout).contains("up to date"));
}

#[test]
fn update_check_fails_only_when_it_cannot_find_out() {
    let broken = UpdateFixture::new("0.0.2", 0);
    std::fs::remove_file(broken.directory.path().join("site/releases/stable")).unwrap();
    let output = broken.knave(&["update", "--check"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("could not fetch"));

    // Without an install record there is nothing to check.
    let output = knave()
        .args(["update", "--check"])
        .env_remove("KNAVE_UPDATE_RECORD")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("not installed by install.sh"));
}

#[test]
fn update_runs_the_installer_for_the_recorded_mode_and_channel() {
    let fixture = UpdateFixture::new("0.0.2", 0);
    let output = fixture.knave(&["update"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("installer: --user --yes --no-session --stable"),
        "{text}"
    );
    assert!(text.contains("Knave 0.0.2 installed"), "{text}");
    assert_eq!(
        std::fs::read_to_string(fixture.directory.path().join("args"))
            .unwrap()
            .trim(),
        "--user --yes --no-session --stable"
    );
}

#[test]
fn update_does_nothing_when_current_and_reports_installer_failure() {
    let current = UpdateFixture::new("0.0.1", 0);
    let output = current.knave(&["update"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("up to date"));
    assert!(!current.directory.path().join("args").exists());

    let failing = UpdateFixture::new("0.0.2", 4);
    let output = failing.knave(&["update"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("exit status 4"));
}
