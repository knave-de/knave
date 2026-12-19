//! HTTPS downloads through `curl`, which the installer already requires.
//! Knave carries no TLS or HTTP stack for a request made a few times a day.
use std::{ffi::OsStr, process::Stdio, time::Duration};

use tokio::{io::AsyncReadExt, process::Command};

/// Release manifests are a few hundred bytes.
pub const MANIFEST_LIMIT: usize = 64 * 1024;
/// The installer is about 45 KiB today.
pub const INSTALLER_LIMIT: usize = 2 * 1024 * 1024;
const CURL_TIMEOUT_SECONDS: &str = "20";
/// A backstop above curl's own `--max-time`, in case curl itself hangs.
const BACKSTOP: Duration = Duration::from_secs(40);
const STDERR_LIMIT: u64 = 2048;
/// curl's exit status for an HTTP error response such as 404.
const CURL_HTTP_ERROR: i32 = 22;

#[derive(Debug, Eq, PartialEq)]
pub enum FetchError {
    /// The server answered with an error status. For a nightly that has not
    /// been published this is expected, so callers treat it quietly.
    Unavailable,
    Failed(String),
}

pub async fn fetch(url: &str, limit: usize) -> Result<Vec<u8>, FetchError> {
    fetch_with(OsStr::new("curl"), url, limit, BACKSTOP).await
}

pub(super) async fn fetch_with(
    program: &OsStr,
    url: &str,
    limit: usize,
    backstop: Duration,
) -> Result<Vec<u8>, FetchError> {
    let mut command = Command::new(program);
    command
        // https only, including redirects; `file` serves local test fixtures.
        .args(["-fsSL", "--max-time", CURL_TIMEOUT_SECONDS])
        .args(["--proto", "=https,file", "--proto-redir", "=https"])
        .args(["--tlsv1.2", "--", url])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Dropping the future (shutdown, reload) must not leave curl running.
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|error| {
        FetchError::Failed(if error.kind() == std::io::ErrorKind::NotFound {
            "curl is not installed".into()
        } else {
            format!("could not run curl: {error}")
        })
    })?;
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");

    let work = async {
        let mut body = Vec::new();
        // One byte past the limit proves the response is too large without
        // buffering the rest.
        (&mut stdout)
            .take(limit as u64 + 1)
            .read_to_end(&mut body)
            .await
            .map_err(|error| FetchError::Failed(error.to_string()))?;
        if body.len() > limit {
            return Err(FetchError::Failed(format!(
                "the response exceeds {limit} bytes"
            )));
        }
        let status = child
            .wait()
            .await
            .map_err(|error| FetchError::Failed(error.to_string()))?;
        let mut message = Vec::new();
        let _ = (&mut stderr)
            .take(STDERR_LIMIT)
            .read_to_end(&mut message)
            .await;
        match status.code() {
            Some(0) => Ok(body),
            Some(CURL_HTTP_ERROR) => Err(FetchError::Unavailable),
            code => {
                let message = String::from_utf8_lossy(&message);
                let message = message.lines().last().unwrap_or("").trim();
                Err(FetchError::Failed(match code {
                    Some(code) => format!("curl exited with status {code}: {message}"),
                    None => format!("curl was terminated: {message}"),
                }))
            }
        }
    };
    tokio::time::timeout(backstop, work)
        .await
        .unwrap_or_else(|_| Err(FetchError::Failed("the download timed out".into())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, path::Path};

    fn stub(directory: &Path, script: &str) -> std::path::PathBuf {
        let path = directory.join("curl");
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    async fn run(script: &str, limit: usize, backstop: Duration) -> Result<Vec<u8>, FetchError> {
        let directory = tempfile::tempdir().unwrap();
        let program = stub(directory.path(), script);
        fetch_with(
            program.as_os_str(),
            "https://example.invalid/x",
            limit,
            backstop,
        )
        .await
    }

    #[tokio::test]
    async fn returns_the_body_of_a_successful_download() {
        let body = run("printf 0.0.2", 64, BACKSTOP).await.unwrap();
        assert_eq!(body, b"0.0.2");
    }

    #[tokio::test]
    async fn an_http_error_status_is_unavailable_not_a_failure() {
        assert_eq!(
            run("exit 22", 64, BACKSTOP).await,
            Err(FetchError::Unavailable)
        );
    }

    #[tokio::test]
    async fn other_exits_report_curls_message() {
        let error = run(
            "echo 'curl: (6) Could not resolve host' >&2; exit 6",
            64,
            BACKSTOP,
        )
        .await
        .unwrap_err();
        let FetchError::Failed(message) = error else {
            panic!("expected a failure")
        };
        assert!(message.contains("status 6") && message.contains("resolve host"));
    }

    #[tokio::test]
    async fn oversized_responses_are_rejected_without_buffering_them() {
        let error = run("yes x", 1024, BACKSTOP).await.unwrap_err();
        assert!(matches!(error, FetchError::Failed(m) if m.contains("exceeds 1024")));
    }

    #[tokio::test]
    async fn a_hung_curl_times_out_and_is_killed() {
        let started = std::time::Instant::now();
        let error = run("sleep 30", 64, Duration::from_millis(200))
            .await
            .unwrap_err();
        assert!(matches!(error, FetchError::Failed(m) if m.contains("timed out")));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn real_curl_reads_local_files_and_refuses_plain_http() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("stable");
        fs::write(&file, "0.0.9\n").unwrap();
        let url = format!("file://{}", file.display());
        assert_eq!(fetch(&url, 64).await.unwrap(), b"0.0.9\n");
        assert!(matches!(
            fetch("http://127.0.0.1:9/stable", 64).await,
            Err(FetchError::Failed(_))
        ));
        let missing = format!("file://{}/absent", directory.path().display());
        assert!(matches!(
            fetch(&missing, 64).await,
            Err(FetchError::Failed(_))
        ));
    }
}
