//! Coordinate cooperating settings writers across atomic inode replacements.
use super::{Config, ConfigError};
use std::{
    fs::{self, File},
    path::Path,
    time::{Duration, Instant},
};

const LOCK_TIMEOUT: Duration = Duration::from_secs(2);
const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(5);

pub(super) fn lock(path: &Path) -> Result<File, ConfigError> {
    let fail = |source| ConfigError::Write {
        path: path.to_owned(),
        source,
    };
    let target = match fs::canonicalize(path) {
        Ok(target) => target,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::path::absolute(path).map_err(fail)?
        }
        Err(e) => return Err(fail(e)),
    };
    let parent = target
        .parent()
        .ok_or_else(|| ConfigError::Path("missing parent directory".into()))?;
    fs::create_dir_all(parent).map_err(fail)?;
    // The directory stays stable when a writer renames its temporary file.
    let dir = File::open(parent).map_err(fail)?;
    let deadline = Instant::now() + LOCK_TIMEOUT;
    loop {
        match dir.try_lock() {
            Ok(()) => return Ok(dir),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(LOCK_RETRY_INTERVAL)
            }
            Err(error) => return Err(fail(error.into())),
        }
    }
}

pub(super) fn merge(
    base: &Config,
    mut edit: Config,
    current: &Config,
) -> Result<Config, ConfigError> {
    macro_rules! section {
        ($key:ident) => {
            if edit.$key == base.$key {
                edit.$key = current.$key.clone();
            } else if current.$key != base.$key && edit.$key != current.$key {
                return Err(ConfigError::Invalid(format!(
                    "{} changed on disk. Reload before saving",
                    stringify!($key)
                )));
            }
        };
    }
    section!(quick_settings);
    section!(notifications);
    section!(updates);
    section!(lock);
    section!(portal);
    section!(appearance);
    section!(compositor);
    section!(session);
    section!(shell);
    Ok(edit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConfigDocument;
    #[test]
    fn simultaneous_sections_survive_rename() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "extra = 42\n").unwrap();
        let gate = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for first in [true, false] {
                let mut doc = ConfigDocument::load(&path).unwrap();
                let gate = &gate;
                scope.spawn(move || {
                    let mut c = doc.config().clone();
                    if first {
                        c.shell.start_bar = false;
                    } else {
                        c.compositor.modkey = "Alt".into();
                    }
                    gate.wait();
                    doc.write(c).unwrap();
                });
            }
        });
        let doc = ConfigDocument::load(&path).unwrap();
        assert!(!doc.config().shell.start_bar);
        assert_eq!(doc.config().compositor.modkey, "Alt");
        assert!(doc.source().contains("extra = 42"));
    }
    #[test]
    fn conflicting_edits_leave_both_documents_intact() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut doc = ConfigDocument::load(&path).unwrap();
        let mut edit = doc.config().clone();
        edit.compositor.modkey = "Alt".into();
        fs::write(&path, "[compositor]\nscale=2.0\n").unwrap();
        assert!(doc.write(edit).is_err());
        assert_eq!(doc.source(), "");
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            "[compositor]\nscale=2.0\n"
        );
    }
}
