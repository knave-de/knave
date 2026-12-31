//! Edits that bring configuration files from an earlier release up to date.
//!
//! The loader accepts only the current format, so these run on the files
//! themselves: at login, and through `knave config migrate`.
use super::{ConfigDocument, ConfigError, DocumentMut, Item, Path, PathBuf};
use super::{atomic_write, layers, writers};

/// Applies one edit if the document needs it and describes what changed.
/// Steps must leave a current document alone, because every login runs them.
type Step = fn(&mut DocumentMut) -> Option<&'static str>;

const STEPS: &[Step] = &[theme_mode_system];

/// v0.0.2 wrote `mode = "system"` by default. It always meant dark.
fn theme_mode_system(document: &mut DocumentMut) -> Option<&'static str> {
    let mode = ["appearance", "theme", "mode"]
        .into_iter()
        .try_fold(document.as_item_mut(), |item, key| {
            item.as_table_like_mut()?.get_mut(key)
        })
        .and_then(Item::as_value_mut)
        .filter(|mode| mode.as_str() == Some("system"))?;
    let decor = mode.decor().clone();
    *mode = "dark".into();
    *mode.decor_mut() = decor;
    Some("theme mode \"system\" is now \"dark\"")
}

/// A file that was rewritten, with a description of each edit.
#[derive(Debug)]
pub struct Migrated {
    pub path: PathBuf,
    pub changes: Vec<&'static str>,
}

fn apply(document: &mut DocumentMut) -> Vec<&'static str> {
    STEPS.iter().filter_map(|step| step(document)).collect()
}

fn migrate_file(path: &Path) -> Result<Option<Migrated>, ConfigError> {
    // Most logins change nothing, so look before taking the writers' lock.
    if apply(&mut layers::read(path)?).is_empty() {
        return Ok(None);
    }
    let _lock = writers::lock(path)?;
    let mut document = layers::read(path)?;
    let changes = apply(&mut document);
    if changes.is_empty() {
        return Ok(None);
    }
    atomic_write(path, document.to_string().as_bytes())?;
    Ok(Some(Migrated {
        path: path.into(),
        changes,
    }))
}

impl ConfigDocument {
    /// Migrate the user file and any system files. Each file stands alone: a
    /// system file the user cannot write does not hold back their own.
    pub fn migrate() -> Result<Vec<Result<Migrated, ConfigError>>, ConfigError> {
        let user = Self::default_path()?;
        Ok(std::iter::once(user)
            .chain(layers::system_paths())
            .filter_map(|path| migrate_file(&path).transpose())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Theme;
    use std::fs;

    #[test]
    fn system_theme_mode_becomes_dark_and_nothing_else_changes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        for (before, after) in [
            (
                "# mine\n[appearance.theme]\ntheme = 'custom'\nmode = \"system\" # note\nextra = 42\n\n[compositor]\nmodkey = 'Alt'\n",
                "# mine\n[appearance.theme]\ntheme = 'custom'\nmode = \"dark\" # note\nextra = 42\n\n[compositor]\nmodkey = 'Alt'\n",
            ),
            (
                "appearance = { theme = { mode = 'system', contrast = 'high' } }\n",
                "appearance = { theme = { mode = \"dark\", contrast = 'high' } }\n",
            ),
        ] {
            fs::write(&path, before).unwrap();
            assert!(ConfigDocument::load(&path).is_err());
            assert_eq!(migrate_file(&path).unwrap().unwrap().changes.len(), 1);
            assert_eq!(fs::read_to_string(&path).unwrap(), after);
            assert_eq!(
                ConfigDocument::load(&path)
                    .unwrap()
                    .config()
                    .appearance
                    .theme,
                Theme::Dark
            );
            assert!(migrate_file(&path).unwrap().is_none());
        }
    }

    #[test]
    fn current_missing_and_broken_files_are_not_written() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested/config.toml");
        assert!(migrate_file(&path).unwrap().is_none());
        assert!(!path.parent().unwrap().exists());

        fs::create_dir(path.parent().unwrap()).unwrap();
        for source in [
            "",
            "[appearance.theme]\nmode = 'light'\n",
            "[appearance]\ntheme = 'system'\n",
            "mode = 'system'\n",
        ] {
            fs::write(&path, source).unwrap();
            assert!(migrate_file(&path).unwrap().is_none(), "{source}");
            assert_eq!(fs::read_to_string(&path).unwrap(), source);
        }
        fs::write(&path, "mode = [").unwrap();
        assert!(migrate_file(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "mode = [");
    }

    #[test]
    fn a_symlinked_file_stays_a_symlink() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("dotfiles.toml");
        let path = directory.path().join("config.toml");
        fs::write(&target, "[appearance.theme]\nmode = 'system'\n").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(migrate_file(&path).unwrap().is_some());
        assert!(path.is_symlink());
        assert!(fs::read_to_string(&target).unwrap().contains("\"dark\""));
    }
}
