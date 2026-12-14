//! XDG configuration precedence and user-only settings writes.
use super::{Config, ConfigDocument, ConfigError, DocumentMut, Item, Path, PathBuf, Table, fs};
use std::ffi::OsString;

pub(super) fn system_paths() -> Vec<PathBuf> {
    if std::env::var_os("KNAVE_CONFIG").is_some() {
        return Vec::new();
    }
    xdg_system_paths(std::env::var_os("XDG_CONFIG_DIRS"))
}

fn xdg_system_paths(dirs: Option<OsString>) -> Vec<PathBuf> {
    let dirs = dirs
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/etc/xdg".into());
    std::env::split_paths(&dirs)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("knave/config.toml"))
        .collect()
}

pub(super) fn read(path: &Path) -> Result<DocumentMut, ConfigError> {
    let source = match fs::read_to_string(path) {
        Ok(source) => source,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(DocumentMut::new()),
        Err(source) => {
            return Err(ConfigError::Read {
                path: path.into(),
                source,
            });
        }
    };
    source.parse().map_err(|source| ConfigError::Document {
        path: path.into(),
        source,
    })
}

fn overlay(base: &mut toml::Table, layer: toml::Table) {
    for (key, value) in layer {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(base)), toml::Value::Table(layer)) => overlay(base, layer),
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

fn values(path: &Path, document: &DocumentMut) -> Result<toml::Table, ConfigError> {
    toml::from_str(&document.to_string()).map_err(|source| ConfigError::Parse {
        path: path.into(),
        source,
    })
}

pub(super) fn effective(
    path: &Path,
    user: &DocumentMut,
    system: &[PathBuf],
) -> Result<(Config, Option<String>), ConfigError> {
    let mut merged = toml::Table::new();
    // XDG lists the highest-priority directory first.
    for path in system.iter().rev() {
        overlay(&mut merged, values(path, &read(path)?)?);
    }
    let source = if merged.is_empty() {
        None
    } else {
        overlay(&mut merged, values(path, user)?);
        Some(toml::to_string(&merged).expect("parsed TOML can be serialized"))
    };
    let config: Config =
        toml::from_str(source.as_deref().unwrap_or(&user.to_string())).map_err(|source| {
            ConfigError::Parse {
                path: path.into(),
                source,
            }
        })?;
    config.validate()?;
    Ok((config, source))
}

fn apply_delta(
    user: &mut dyn toml_edit::TableLike,
    before: &toml::Table,
    after: &toml::Table,
    serialized: &dyn toml_edit::TableLike,
) {
    for key in before.keys().filter(|key| !after.contains_key(*key)) {
        user.remove(key);
    }
    for (key, new) in after {
        let old = before.get(key);
        if old == Some(new) {
            continue;
        }
        let item = serialized.get(key).expect("serialized settings key");
        if let (Some(toml::Value::Table(old)), toml::Value::Table(new)) = (old, new) {
            if !user.get(key).is_some_and(Item::is_table_like) {
                user.insert(key, Item::Table(Table::new()));
            }
            apply_delta(
                user.get_mut(key).unwrap().as_table_like_mut().unwrap(),
                old,
                new,
                item.as_table_like().unwrap(),
            );
        } else {
            user.insert(key, item.clone());
        }
    }
}

pub(super) fn apply_user_changes(
    user: &mut DocumentMut,
    before: &Config,
    after: &Config,
) -> Result<(), ConfigError> {
    let serialize = |config: &Config| {
        toml_edit::ser::to_document(config)
            .map_err(|error| ConfigError::Invalid(format!("cannot serialize settings: {error}")))
    };
    let before = serialize(before)?;
    let after = serialize(after)?;
    apply_delta(
        user.as_table_mut(),
        &values(Path::new("<current settings>"), &before)?,
        &values(Path::new("<updated settings>"), &after)?,
        after.as_table(),
    );
    Ok(())
}

impl ConfigDocument {
    /// Reload a session's canonical path, or load an explicitly supplied file in isolation.
    pub fn load_session_path(path: impl Into<PathBuf>) -> Result<Self, ConfigError> {
        let path = path.into();
        if Self::default_path().is_ok_and(|default| default == path) {
            Self::load_layers(path, system_paths())
        } else {
            Self::load(path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_order_and_absolute_paths() {
        assert_eq!(
            xdg_system_paths(Some("/one:relative::/two".into())),
            [
                PathBuf::from("/one/knave/config.toml"),
                PathBuf::from("/two/knave/config.toml")
            ]
        );
        assert_eq!(
            xdg_system_paths(Some("".into())),
            [PathBuf::from("/etc/xdg/knave/config.toml")]
        );
    }

    #[test]
    fn layered_settings_write_preserves_inheritance_and_user_comments() {
        let directory = tempfile::tempdir().unwrap();
        let user = directory.path().join("user.toml");
        let first = directory.path().join("first.toml");
        let second = directory.path().join("second.toml");
        let system = vec![first.clone(), second.clone()];
        fs::write(
            &second,
            "[compositor.keyboard]\nlayout = 'de'\nrepeat_rate = 22\n",
        )
        .unwrap();
        fs::write(&first, "[compositor.keyboard]\nlayout = 'us'\n").unwrap();
        fs::write(
            &user,
            "# keep me\n[compositor.keyboard]\nrepeat_delay_ms = 400\n",
        )
        .unwrap();

        let mut document = ConfigDocument::load_layers(user.clone(), system.clone()).unwrap();
        let keyboard = &document.config().compositor.keyboard;
        assert_eq!(keyboard.layout, "us");
        assert_eq!(keyboard.repeat_rate, 22);
        assert_eq!(keyboard.repeat_delay_ms, 400);

        let mut config = document.config().clone();
        config.compositor.keyboard.repeat_delay_ms = 500;
        document.write(config).unwrap();
        let source = fs::read_to_string(&user).unwrap();
        assert!(source.contains("# keep me"));
        assert!(source.contains("repeat_delay_ms = 500"));
        assert!(!source.contains("repeat_rate"));
        assert!(!source.contains("layout"));
        assert_eq!(
            fs::read_to_string(&first).unwrap(),
            "[compositor.keyboard]\nlayout = 'us'\n"
        );
        fs::remove_file(first).unwrap();
        let reloaded = ConfigDocument::load_layers(user, system).unwrap();
        assert_eq!(reloaded.config().compositor.keyboard.layout, "de");
    }
}
