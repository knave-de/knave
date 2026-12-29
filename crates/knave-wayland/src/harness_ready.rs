//! Optional, one-shot readiness acknowledgement for an isolated desktop harness.

use std::{
    fs::OpenOptions,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(crate) struct ReadySignal(Option<PathBuf>);

impl ReadySignal {
    pub(crate) fn overview_frame(namespace: &str) -> Self {
        Self(
            (namespace == "knave-shell-overview")
                .then(|| std::env::var_os("KNAVE_HARNESS_FRAME_DIR"))
                .flatten()
                .map(|directory| PathBuf::from(directory).join("overview-frame.ready")),
        )
    }

    pub(crate) fn from_env(namespace: &str, output: super::OutputTarget) -> Self {
        Self::new(
            std::env::var_os("KNAVE_HARNESS_READY_DIR").map(PathBuf::from),
            namespace,
            output,
        )
    }

    fn new(directory: Option<PathBuf>, namespace: &str, output: super::OutputTarget) -> Self {
        if let super::OutputTarget::Index(index @ 2..) = output
            && matches!(namespace, "knave-shell-bar" | "knave-shell-wallpaper")
        {
            return Self(directory.map(|path| {
                let role = namespace.trim_start_matches("knave-shell-");
                path.join(format!("{role}@{index}.ready"))
            }));
        }
        let role = match (namespace, output) {
            ("knave-shell-bar", super::OutputTarget::Index(1)) => "bar-secondary",
            ("knave-shell-wallpaper", super::OutputTarget::Index(1)) => "wallpaper-secondary",
            ("knave-shell-bar", super::OutputTarget::Index(0)) => "bar",
            ("knave-shell-wallpaper", super::OutputTarget::Index(0)) => "wallpaper",
            ("knave-shell-overview", super::OutputTarget::Compositor) => "overview",
            ("knave-shell-notifications", super::OutputTarget::Compositor) => "notifications",
            _ => return Self::default(),
        };
        Self(directory.map(|path| path.join(format!("{role}.ready"))))
    }

    pub(crate) fn notify(&mut self) -> io::Result<()> {
        if let Some(path) = &self.0 {
            match write_marker(path) {
                Ok(()) => {}
                // A shell respawned later in the same session sees the first
                // signal's marker; the harness startup wait only needs the
                // role signalled once, so treat the duplicate as success.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            self.0 = None;
        }
        Ok(())
    }
}

fn write_marker(path: &Path) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(b"ready\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OutputTarget::{Compositor, Index};

    #[test]
    fn disabled_and_unrelated_surfaces_do_not_signal() {
        let mut disabled = ReadySignal::new(None, "knave-shell-bar", Index(0));
        disabled.notify().unwrap();
        let unrelated = ReadySignal::new(
            Some(PathBuf::from("/unused")),
            "knave-shell-portal",
            Compositor,
        );
        assert!(unrelated.0.is_none());
    }

    #[test]
    fn roles_use_distinct_marker_paths() {
        let directory = Some(PathBuf::from("/private-run"));
        let bar = ReadySignal::new(directory.clone(), "knave-shell-bar", Index(0));
        let overview = ReadySignal::new(directory, "knave-shell-overview", Compositor);
        assert_eq!(bar.0, Some(PathBuf::from("/private-run/bar.ready")));
        assert_eq!(
            overview.0,
            Some(PathBuf::from("/private-run/overview.ready"))
        );
    }

    #[test]
    fn marker_is_one_shot_and_notification_is_idempotent() {
        let directory =
            std::env::temp_dir().join(format!("knave-ready-test-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let mut signal = ReadySignal::new(Some(directory.clone()), "knave-shell-bar", Index(0));
        signal.notify().unwrap();
        let path = directory.join("bar.ready");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "ready\n");
        // A re-spawned shell must not fail on the existing marker.
        signal.notify().unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }
}
