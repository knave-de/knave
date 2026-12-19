//! The `knave update` command: the same check and installer as the session,
//! run in the caller's terminal.
use super::{
    UpdateError,
    check::{self, Endpoints, Latest},
    fetch::{self, INSTALLER_LIMIT},
    install::{self, Finish, Output, Run},
    record::{InstallRecord, Search},
    state::StateDir,
};

fn runtime() -> Result<tokio::runtime::Runtime, UpdateError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| UpdateError::State(format!("could not start a runtime: {error}")))
}

fn installed() -> Result<InstallRecord, UpdateError> {
    Search::from_environment()
        .locate()?
        .map(|(_, record)| record)
        .ok_or(UpdateError::NoInstall)
}

/// What `knave update --check` prints. Exits successfully whether or not an
/// update exists; only a failure to find out is an error.
pub fn check_report() -> Result<String, UpdateError> {
    let record = installed()?;
    let latest = runtime()?.block_on(check::latest(&record, &Endpoints::from_environment()))?;
    Ok(report(&record, latest.as_ref()))
}

fn report(record: &InstallRecord, latest: Option<&Latest>) -> String {
    let mut text = format!("installed: {}\n", record.describe());
    match latest {
        None => text.push_str("available: none published yet\nup to date"),
        Some(latest) => {
            text.push_str(&format!("available: {}\n", latest.version));
            text.push_str(if latest.is_newer_than(record) {
                "update available; run `knave update` to install it"
            } else {
                "up to date"
            });
        }
    }
    text
}

/// Checks, then installs a newer release while showing the installer's
/// output. Returns a one-line summary.
pub fn update() -> Result<String, UpdateError> {
    let record = installed()?;
    let endpoints = Endpoints::from_environment();
    let runtime = runtime()?;
    let latest = runtime.block_on(check::latest(&record, &endpoints))?;
    let Some(latest) = latest.filter(|latest| latest.is_newer_than(&record)) else {
        return Ok(format!(
            "Knave {} is up to date ({} channel).",
            record.release,
            record.channel.as_str()
        ));
    };
    println!(
        "Updating Knave {} to {} ({} channel)",
        record.release,
        latest.version,
        record.channel.as_str()
    );
    let state = StateDir::from_environment()?;
    let run = runtime.block_on(run_installer(&record, &endpoints, &state, Output::Terminal))?;
    match run.finish {
        Finish::Installed => Ok(format!(
            "Knave {} installed. Log out and back in to finish.",
            latest.version
        )),
        Finish::Cancelled => Err(UpdateError::Cancelled),
        Finish::Failed(code) => Err(UpdateError::InstallerFailed(code)),
    }
}

/// Downloads the installer and runs it, holding the one-update lock.
pub(super) async fn run_installer(
    record: &InstallRecord,
    endpoints: &Endpoints,
    state: &StateDir,
    output: Output,
) -> Result<Run, UpdateError> {
    let _lock = state.try_lock_update()?;
    let script = fetch::fetch(&endpoints.installer, INSTALLER_LIMIT)
        .await
        .map_err(|error| match error {
            fetch::FetchError::Unavailable => {
                UpdateError::Fetch("the installer is not available".into())
            }
            fetch::FetchError::Failed(reason) => UpdateError::Fetch(reason),
        })?;
    install::run(&install::invocation(record), &script, output).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_says_whether_an_update_exists() {
        let record = InstallRecord::parse("release=0.0.1\nmode=system\n").unwrap();
        let newer = Latest {
            version: "0.0.2".into(),
            date: None,
        };
        let text = report(&record, Some(&newer));
        assert!(text.starts_with("installed: 0.0.1 (stable, system install)\navailable: 0.0.2\n"));
        assert!(text.ends_with("run `knave update` to install it"));
        let same = Latest {
            version: "0.0.1".into(),
            date: None,
        };
        assert!(report(&record, Some(&same)).ends_with("up to date"));
        assert!(report(&record, None).contains("none published yet"));
    }
}
