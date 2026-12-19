//! Runtime state of the update feature: the last announced version and the
//! one-update-at-a-time lock. Neither belongs in `config.toml`.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
};

use super::UpdateError;
use super::version::valid_nightly;

const MAX_STATE_BYTES: u64 = 256;

#[derive(Clone, Debug)]
pub struct StateDir(PathBuf);

impl StateDir {
    pub fn from_environment() -> Result<Self, UpdateError> {
        std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join(".local/state"))
                    .filter(|path| path.is_absolute())
            })
            .map(|base| Self(base.join("knave")))
            .ok_or_else(|| UpdateError::State("neither XDG_STATE_HOME nor HOME is set".into()))
    }

    #[cfg(test)]
    pub fn at(path: PathBuf) -> Self {
        Self(path)
    }

    fn ensure(&self) -> io::Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.0)
    }

    fn announced_path(&self) -> PathBuf {
        self.0.join("updates")
    }

    /// The version last announced to this user, if any. An unreadable or
    /// invalid file counts as nothing announced.
    pub fn announced(&self) -> Option<String> {
        let mut text = String::new();
        File::open(self.announced_path())
            .ok()?
            .take(MAX_STATE_BYTES)
            .read_to_string(&mut text)
            .ok()?;
        let version = text.trim();
        valid_nightly(version).then(|| version.to_owned())
    }

    pub fn record_announced(&self, version: &str) -> Result<(), UpdateError> {
        let state = |error: io::Error| UpdateError::State(error.to_string());
        self.ensure().map_err(state)?;
        // Write beside the target and rename so a crash never leaves a torn file.
        let temporary = self.0.join(format!("updates.{}.tmp", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)
            .map_err(state)?;
        let result = file
            .write_all(format!("{version}\n").as_bytes())
            .and_then(|()| file.sync_all())
            .and_then(|()| fs::rename(&temporary, self.announced_path()));
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result.map_err(state)
    }

    /// Only one update runs at a time across the session and the CLI. The
    /// lock is an advisory `flock` that the kernel drops with the process.
    pub fn try_lock_update(&self) -> Result<UpdateLock, UpdateError> {
        let state = |error: io::Error| UpdateError::State(error.to_string());
        self.ensure().map_err(state)?;
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(self.0.join("updates.lock"))
            .map_err(state)?;
        match file.try_lock() {
            Ok(()) => Ok(UpdateLock(file)),
            Err(fs::TryLockError::WouldBlock) => Err(UpdateError::Busy),
            Err(fs::TryLockError::Error(error)) => Err(state(error)),
        }
    }
}

/// Held while an installer runs. Not inherited by children (`O_CLOEXEC`).
#[derive(Debug)]
pub struct UpdateLock(#[allow(dead_code)] File);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announced_version_round_trips_and_is_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let state = StateDir::at(directory.path().join("knave"));
        assert_eq!(state.announced(), None);
        state.record_announced("0.0.2").unwrap();
        assert_eq!(state.announced().as_deref(), Some("0.0.2"));
        state.record_announced("0.0.3-nightly.20261220.1").unwrap();
        assert_eq!(
            state.announced().as_deref(),
            Some("0.0.3-nightly.20261220.1")
        );
        let leftovers: Vec<_> = fs::read_dir(directory.path().join("knave"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, ["updates"]);
    }

    #[test]
    fn a_garbled_state_file_means_nothing_was_announced() {
        let directory = tempfile::tempdir().unwrap();
        let state = StateDir::at(directory.path().to_owned());
        fs::write(directory.path().join("updates"), "not a version\n\u{1}").unwrap();
        assert_eq!(state.announced(), None);
    }

    #[test]
    fn a_second_update_cannot_start_until_the_first_ends() {
        let directory = tempfile::tempdir().unwrap();
        let state = StateDir::at(directory.path().to_owned());
        let first = state.try_lock_update().unwrap();
        assert!(matches!(state.try_lock_update(), Err(UpdateError::Busy)));
        drop(first);
        assert!(state.try_lock_update().is_ok());
    }
}
