//! Update-check preference. The release channel is not configurable here: it
//! comes from the install record written by the installer.
use serde::{Deserialize, Serialize};
use toml_edit::{DocumentMut, value};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct UpdatesConfig {
    /// Periodically look for a newer Knave release and notify once per version.
    pub check: bool,
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        Self { check: true }
    }
}

pub(super) fn apply(document: &mut DocumentMut, config: &UpdatesConfig) {
    super::set_table_value(document, "updates", "check", value(config.check));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, ConfigDocument};

    #[test]
    fn defaults_on_and_rejects_non_boolean_values() {
        assert!(Config::default().updates.check);
        let config: Config = toml::from_str("[updates]\ncheck = false\n").unwrap();
        assert!(!config.updates.check);
        assert!(toml::from_str::<Config>("[updates]\ncheck = \"no\"\n").is_err());
    }

    #[test]
    fn writes_preserve_unknown_source_data() {
        let mut document: DocumentMut = "[updates]\nfuture = 1 # keep\n".parse().unwrap();
        apply(&mut document, &UpdatesConfig { check: false });
        let text = document.to_string();
        assert!(text.contains("future = 1 # keep"));
        assert!(text.contains("check = false"));
    }

    #[test]
    fn settings_api_round_trips_the_preference() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        std::fs::write(&path, "[extra]\nkeep = true\n").unwrap();
        let mut document = ConfigDocument::load(&path).unwrap();
        let mut config = document.config().clone();
        config.updates.check = false;
        document.write(config).unwrap();
        let reloaded = ConfigDocument::load(&path).unwrap();
        assert!(!reloaded.config().updates.check);
        assert!(reloaded.source().contains("keep = true"));
    }
}
