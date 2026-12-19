//! Update checks and one-click updates for an installed Knave.
//!
//! The session owns the periodic check and the notification. The `knave
//! update` command shares the same check and installer code. Both act only
//! on an install record written by `install.sh`; a development build has
//! none and never checks.
//!
//! See `docs/architecture/updates.md` for the contract.
mod check;
mod cli;
mod fetch;
mod install;
mod record;
mod schedule;
mod service;
#[cfg(test)]
mod service_tests;
mod state;
mod version;

use std::path::PathBuf;

use thiserror::Error;

pub use cli::{check_report, update};
pub use service::{Control, UpdateService};

#[derive(Debug, Error)]
pub enum UpdateError {
    #[error(
        "this Knave was not installed by install.sh (no install record was found), so it cannot update itself"
    )]
    NoInstall,
    #[error("invalid install record {}: {reason}", path.display())]
    Record { path: PathBuf, reason: String },
    #[error("could not fetch release information: {0}")]
    Fetch(String),
    #[error("unexpected release information: {0}")]
    Parse(String),
    #[error("could not run {program}: {source}")]
    Spawn {
        program: String,
        source: std::io::Error,
    },
    #[error("update state: {0}")]
    State(String),
    #[error("another Knave update is already running")]
    Busy,
    #[error("the update was cancelled")]
    Cancelled,
    #[error("the installer failed ({})", match .0 { Some(code) => format!("exit status {code}"), None => "terminated by a signal".to_owned() })]
    InstallerFailed(Option<i32>),
}
