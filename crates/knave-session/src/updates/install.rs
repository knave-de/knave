//! Runs the downloaded installer.
//!
//! The script reaches `bash` on stdin (the installer's documented
//! `curl | bash` mode) instead of a temporary file. A file the user can
//! write would be a race between the download and a root `pkexec` run;
//! bytes already in memory are not.
use std::{
    ffi::OsString,
    process::Stdio,
    sync::{Arc, Mutex},
};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};

use super::{
    UpdateError,
    record::{InstallRecord, Mode},
};

/// pkexec: 126 when the dialog was dismissed, 127 when not authorized or
/// the authentication could not be obtained.
const PKEXEC_CANCELLED: &[i32] = &[126, 127];
/// Bound on retained installer output: enough for the last lines.
const TAIL_BYTES: usize = 16 * 1024;
const TAIL_LINES: usize = 20;
const TAIL_LINE_CHARS: usize = 400;

/// Where the installer's output goes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Output {
    /// The caller's terminal, for `knave update`.
    Terminal,
    /// Captured, for the session, which has no terminal.
    Captured,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Invocation {
    pub program: OsString,
    pub args: Vec<OsString>,
    /// Exit statuses that mean the user declined, not that the install failed.
    pub cancelled: &'static [i32],
}

/// The command for a record's install mode. A system install is root's:
/// `pkexec` authorizes it through the session's polkit agent, and the
/// installer then treats user-scope services as manual steps. A per-user
/// install runs as the user.
pub fn invocation(record: &InstallRecord) -> Invocation {
    let flags: Vec<OsString> = match record.mode {
        Mode::System => ["--system", "--yes"].map(OsString::from).into(),
        Mode::User => {
            let mut flags: Vec<OsString> = ["--user", "--yes"].map(OsString::from).into();
            // Keep the installer from changing what the record says about
            // the login session when the original install skipped it.
            if !record.session_registered {
                flags.push("--no-session".into());
            }
            flags
        }
    };
    let channel = format!("--{}", record.channel.as_str());
    let script_arguments = ["-s".into(), "--".into()]
        .into_iter()
        .chain(flags)
        .chain([OsString::from(channel)]);
    match record.mode {
        Mode::System => Invocation {
            program: "pkexec".into(),
            args: ["/bin/bash".into()]
                .into_iter()
                .chain(script_arguments)
                .collect(),
            cancelled: PKEXEC_CANCELLED,
        },
        Mode::User => Invocation {
            program: "/bin/bash".into(),
            args: script_arguments.collect(),
            cancelled: &[],
        },
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Finish {
    Installed,
    Cancelled,
    Failed(Option<i32>),
}

#[derive(Debug)]
pub struct Run {
    pub finish: Finish,
    /// The last lines the installer printed; empty on a terminal.
    pub tail: Vec<String>,
}

/// Runs `script` through `invocation` and waits for it.
///
/// In a session the installer gets its own process group and is never
/// killed: ending the session while it runs abandons it to finish, because
/// stopping an installer half way is worse than letting it complete.
pub async fn run(
    invocation: &Invocation,
    script: &[u8],
    output: Output,
) -> Result<Run, UpdateError> {
    let mut command = Command::new(&invocation.program);
    command
        .args(&invocation.args)
        .stdin(Stdio::piped())
        .kill_on_drop(false);
    if output == Output::Captured {
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
    }
    let spawn_error = |source| UpdateError::Spawn {
        program: invocation.program.to_string_lossy().into_owned(),
        source,
    };
    let mut child = command.spawn().map_err(spawn_error)?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let tail = Arc::new(Mutex::new(Vec::<u8>::new()));
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let reads = async {
        if let (Some(stdout), Some(stderr)) = (stdout, stderr) {
            tokio::join!(collect(stdout, &tail), collect(stderr, &tail));
        }
    };
    // An installer may exit before reading everything; that is its result,
    // not a write error.
    let feed = async {
        let _ = stdin.write_all(script).await;
        drop(stdin);
    };
    let (status, (), ()) = tokio::join!(child.wait(), reads, feed);
    let status = status.map_err(spawn_error)?;
    let code = status.code();
    let finish = match code {
        Some(0) => Finish::Installed,
        Some(code) if invocation.cancelled.contains(&code) => Finish::Cancelled,
        code => Finish::Failed(code),
    };
    let tail = tail.lock().unwrap_or_else(|e| e.into_inner());
    Ok(Run {
        finish,
        tail: last_lines(&tail),
    })
}

/// Drains one output stream into the shared bounded buffer, so a chatty
/// installer cannot grow memory.
async fn collect(mut stream: impl AsyncRead + Unpin, tail: &Mutex<Vec<u8>>) {
    let mut chunk = [0_u8; 4096];
    while let Ok(read) = stream.read(&mut chunk).await {
        if read == 0 {
            break;
        }
        let mut tail = tail.lock().unwrap_or_else(|e| e.into_inner());
        tail.extend_from_slice(&chunk[..read]);
        if tail.len() > TAIL_BYTES {
            let excess = tail.len() - TAIL_BYTES;
            tail.drain(..excess);
        }
    }
}

fn last_lines(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut lines: Vec<String> = text
        .lines()
        .map(|line| {
            line.chars()
                .filter(|c| !c.is_control())
                .take(TAIL_LINE_CHARS)
                .collect::<String>()
        })
        .filter(|line| !line.trim().is_empty())
        .collect();
    let skip = lines.len().saturating_sub(TAIL_LINES);
    lines.drain(..skip);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(text: &str) -> InstallRecord {
        InstallRecord::parse(text).unwrap()
    }

    fn strings(invocation: &Invocation) -> Vec<String> {
        invocation
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn system_installs_run_through_pkexec_with_the_recorded_channel() {
        let stable = invocation(&record("release=0.0.1\nmode=system\nsession=yes\n"));
        assert_eq!(stable.program, "pkexec");
        assert_eq!(
            strings(&stable),
            ["/bin/bash", "-s", "--", "--system", "--yes", "--stable"]
        );
        assert_eq!(stable.cancelled, [126, 127]);
        let nightly = invocation(&record(
            "release=0.0.1-nightly.1\nchannel=nightly\nmode=system\n",
        ));
        assert_eq!(strings(&nightly).last().unwrap(), "--nightly");
    }

    #[test]
    fn user_installs_run_as_the_user_and_keep_their_session_choice() {
        let user = invocation(&record("release=0.0.1\nmode=user\nsession=yes\n"));
        assert_eq!(user.program, "/bin/bash");
        assert_eq!(strings(&user), ["-s", "--", "--user", "--yes", "--stable"]);
        assert!(user.cancelled.is_empty());
        let without = invocation(&record("release=0.0.1\nmode=user\nsession=no\n"));
        assert_eq!(
            strings(&without),
            ["-s", "--", "--user", "--yes", "--no-session", "--stable"]
        );
    }

    fn shell(cancelled: &'static [i32]) -> Invocation {
        Invocation {
            program: "/bin/sh".into(),
            args: ["-s".into(), "--".into(), "one".into(), "two".into()].into(),
            cancelled,
        }
    }

    #[tokio::test]
    async fn the_script_arrives_on_stdin_with_its_arguments() {
        let run = run(
            &shell(&[]),
            b"echo \"args: $*\"\necho oops >&2\nexit 0\n",
            Output::Captured,
        )
        .await
        .unwrap();
        assert_eq!(run.finish, Finish::Installed);
        assert!(run.tail.contains(&"args: one two".to_owned()));
        assert!(run.tail.contains(&"oops".to_owned()));
    }

    #[tokio::test]
    async fn failures_and_cancellations_are_distinguished() {
        let failed = run(&shell(&[126]), b"echo broke\nexit 3\n", Output::Captured)
            .await
            .unwrap();
        assert_eq!(failed.finish, Finish::Failed(Some(3)));
        assert_eq!(failed.tail, ["broke"]);
        for code in [126, 127] {
            let cancelled = run(
                &shell(PKEXEC_CANCELLED),
                format!("exit {code}\n").as_bytes(),
                Output::Captured,
            )
            .await
            .unwrap();
            assert_eq!(cancelled.finish, Finish::Cancelled);
        }
        // Without pkexec in the path, 126 is just the installer's own status.
        let own = run(&shell(&[]), b"exit 126\n", Output::Captured)
            .await
            .unwrap();
        assert_eq!(own.finish, Finish::Failed(Some(126)));
    }

    #[tokio::test]
    async fn output_is_bounded_to_the_last_lines() {
        let script =
            b"i=0\nwhile [ $i -lt 20000 ]; do echo \"line $i\"; i=$((i+1)); done\nexit 1\n";
        let run = run(&shell(&[]), script, Output::Captured).await.unwrap();
        assert_eq!(run.tail.len(), TAIL_LINES);
        assert_eq!(run.tail.last().unwrap(), "line 19999");
    }

    #[tokio::test]
    async fn a_missing_program_is_a_spawn_error() {
        let missing = Invocation {
            program: "/nonexistent/pkexec".into(),
            args: Vec::new(),
            cancelled: &[],
        };
        assert!(matches!(
            run(&missing, b"", Output::Captured).await,
            Err(UpdateError::Spawn { .. })
        ));
    }

    #[test]
    fn control_characters_never_reach_the_log_lines() {
        let lines = last_lines(b"ok\n\x1b[31mred\x1b[0m\n\n   \nlast");
        assert_eq!(lines, ["ok", "[31mred[0m", "last"]);
    }
}
