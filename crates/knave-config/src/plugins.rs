//! User registrations and grant decisions stored in plugins.toml.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::ConfigError;

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct PluginsConfig {
    pub developer_mode: bool,
    pub plugins: BTreeMap<String, PluginRegistration>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PluginRegistration {
    pub source: PluginSource,
    #[serde(default)]
    pub autostart: bool,
    #[serde(default)]
    pub grants: BTreeSet<PluginGrant>,
    #[serde(default)]
    pub denied_grants: BTreeSet<PluginGrant>,
    pub bar_group: Option<PluginBarGroup>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PluginSource {
    Registry,
    Local { command: Vec<String> },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum PluginGrant {
    #[serde(rename = "notifications.read_titles")]
    NotificationTitles,
    #[serde(rename = "workspaces.read")]
    Workspaces,
    #[serde(rename = "status_bar.add_item")]
    StatusBarItem,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginBarGroup {
    Left,
    Center,
    Right,
}

impl PluginsConfig {
    pub fn default_path() -> Result<PathBuf, ConfigError> {
        Ok(crate::user_config_path()?.with_file_name("plugins.toml"))
    }

    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let source = match fs::read_to_string(path) {
            Ok(source) => source,
            Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => {
                return Err(ConfigError::Read {
                    path: path.into(),
                    source,
                });
            }
        };
        let config: Self = toml::from_str(&source).map_err(|source| ConfigError::Parse {
            path: path.into(),
            source,
        })?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        for (id, registration) in &self.plugins {
            if id.is_empty()
                || id.len() > 128
                || !id.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || byte == b'-'
                        || byte == b'_'
                })
            {
                return Err(ConfigError::Invalid(format!("invalid plugin ID {id:?}")));
            }
            if let PluginSource::Local { command } = &registration.source
                && (command
                    .first()
                    .is_none_or(|executable| executable.trim().is_empty())
                    || command.iter().any(|argument| argument.contains('\0')))
            {
                return Err(ConfigError::Invalid(format!(
                    "invalid launch command for plugin {id}"
                )));
            }
        }
        Ok(())
    }
}

impl PluginGrant {
    pub fn parse(name: &str) -> Result<Self, ConfigError> {
        match name {
            "notifications.read_titles" => Ok(Self::NotificationTitles),
            "workspaces.read" => Ok(Self::Workspaces),
            "status_bar.add_item" => Ok(Self::StatusBarItem),
            _ => Err(ConfigError::Invalid(format!(
                "unknown plugin grant {name:?}"
            ))),
        }
    }
}

pub fn edit_registration(
    path: &Path,
    id: &str,
    edit: impl FnOnce(&mut PluginRegistration) -> Result<(), ConfigError>,
) -> Result<(), ConfigError> {
    let _lock = crate::writers::lock(path)?;
    let source = match fs::read_to_string(path) {
        Ok(source) => source,
        Err(source) if source.kind() == io::ErrorKind::NotFound => String::new(),
        Err(source) => {
            return Err(ConfigError::Read {
                path: path.into(),
                source,
            });
        }
    };
    let mut config: PluginsConfig =
        toml::from_str(&source).map_err(|source| ConfigError::Parse {
            path: path.into(),
            source,
        })?;
    let before = config.plugins.get(id).cloned();
    let registration = config
        .plugins
        .entry(id.to_owned())
        .or_insert(PluginRegistration {
            source: PluginSource::Registry,
            autostart: false,
            grants: BTreeSet::new(),
            denied_grants: BTreeSet::new(),
            bar_group: None,
        });
    edit(registration)?;
    config.validate()?;
    if before.as_ref() == Some(&config.plugins[id]) {
        return Ok(());
    }
    let mut document: toml_edit::DocumentMut =
        source.parse().map_err(|source| ConfigError::Document {
            path: path.into(),
            source,
        })?;
    let registration = toml_edit::ser::to_document(&config.plugins[id])
        .map_err(|error| ConfigError::Invalid(error.to_string()))?;
    let entries = document
        .entry("plugins")
        .or_insert(toml_edit::Item::Table(toml_edit::Table::new()));
    let entries = entries
        .as_table_like_mut()
        .ok_or_else(|| ConfigError::Invalid("plugins must be a table".into()))?;
    let target = entries
        .entry(id)
        .or_insert(toml_edit::Item::Table(toml_edit::Table::new()));
    let target = target
        .as_table_like_mut()
        .ok_or_else(|| ConfigError::Invalid("plugin registration must be a table".into()))?;
    let edited = &config.plugins[id];
    for (key, value) in registration.iter() {
        let changed = before.as_ref().is_none_or(|prior| match key {
            "source" => prior.source != edited.source,
            "autostart" => prior.autostart != edited.autostart,
            "grants" => prior.grants != edited.grants,
            "denied_grants" => prior.denied_grants != edited.denied_grants,
            "bar_group" => prior.bar_group != edited.bar_group,
            _ => true,
        });
        if changed {
            target.insert(key, value.clone());
        }
    }
    if config.plugins[id].bar_group.is_none() {
        target.remove("bar_group");
    }
    crate::atomic_write(path, document.to_string().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grant_write_preserves_unrecognized_fields_and_other_registrations() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("plugins.toml");
        fs::write(
            &path,
            r#"
developer_mode = true
[plugins.watcher]
source = { kind = "local", command = ["watch"], unknown_source_key = true }
extension_setting = "preserved"
[plugins.other]
source = { kind = "registry" }
"#,
        )
        .unwrap();
        edit_registration(&path, "watcher", |reg| {
            reg.grants.insert(PluginGrant::NotificationTitles);
            Ok(())
        })
        .unwrap();
        let config = PluginsConfig::load(&path).unwrap();
        assert!(
            config.plugins["watcher"]
                .grants
                .contains(&PluginGrant::NotificationTitles)
        );
        assert!(config.plugins.contains_key("other"));
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("unknown_source_key = true")
        );
        assert!(
            fs::read_to_string(path)
                .unwrap()
                .contains("extension_setting = \"preserved\"")
        );
    }
}
