//! Optional `[lock]` configuration overrides for `knave lock`.

use serde::{Deserialize, Serialize};
use toml_edit::DocumentMut;

use crate::ConfigError;

pub const DEFAULT_LOCK_BLUR_RADIUS: u32 = 12;
pub const MAX_LOCK_BLUR_RADIUS: u32 = 64;
pub const DEFAULT_LOCK_CLOCK_FORMAT: &str = "%H:%M";
pub const MAX_LOCK_CLOCK_FORMAT_BYTES: usize = 64;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LockConfig {
    #[serde(default)]
    pub layout: LockLayout,
    /// Optional absolute path to a PNG wallpaper override. When unset, inherits
    /// `[shell.wallpaper]`.
    #[serde(default)]
    pub wallpaper: Option<String>,
    /// Box blur radius applied to the lock screen wallpaper (0 disables blur).
    #[serde(default = "default_blur_radius")]
    pub blur_radius: u32,
    /// `strftime` format string for the lock screen clock.
    #[serde(default = "default_clock_format")]
    pub clock_format: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LockLayout {
    #[default]
    Centered,
    Split,
}

fn default_blur_radius() -> u32 {
    DEFAULT_LOCK_BLUR_RADIUS
}

fn default_clock_format() -> String {
    DEFAULT_LOCK_CLOCK_FORMAT.to_owned()
}

impl Default for LockConfig {
    fn default() -> Self {
        Self {
            layout: LockLayout::default(),
            wallpaper: None,
            blur_radius: default_blur_radius(),
            clock_format: default_clock_format(),
        }
    }
}

impl LockConfig {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if let Some(path) = &self.wallpaper
            && (path.is_empty()
                || path.len() > 4096
                || path.chars().any(char::is_control)
                || !std::path::Path::new(path).is_absolute())
        {
            return Err(ConfigError::Invalid(
                "lock.wallpaper must be an absolute path without control characters".into(),
            ));
        }
        if self.blur_radius > MAX_LOCK_BLUR_RADIUS {
            return Err(ConfigError::Invalid(format!(
                "lock.blur_radius must be 0–{MAX_LOCK_BLUR_RADIUS}"
            )));
        }
        if self.clock_format.is_empty()
            || self.clock_format.len() > MAX_LOCK_CLOCK_FORMAT_BYTES
            || self.clock_format.chars().any(char::is_control)
        {
            return Err(ConfigError::Invalid(format!(
                "lock.clock_format must be 1–{MAX_LOCK_CLOCK_FORMAT_BYTES} bytes without control characters"
            )));
        }
        Ok(())
    }
}

pub(super) fn apply(document: &mut DocumentMut, config: &LockConfig) {
    let source = toml::to_string(config)
        .expect("validated lock settings serialize")
        .parse::<DocumentMut>()
        .expect("lock settings TOML");
    super::merge_known_table(document.as_item_mut(), "lock", source.as_table());
    if config.wallpaper.is_none() {
        document["lock"]
            .as_table_like_mut()
            .expect("validated lock table")
            .remove("wallpaper");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        let config = LockConfig::default();
        assert_eq!(config.wallpaper, None);
        assert_eq!(config.blur_radius, DEFAULT_LOCK_BLUR_RADIUS);
        assert_eq!(config.clock_format, DEFAULT_LOCK_CLOCK_FORMAT);
        config.validate().unwrap();
    }

    #[test]
    fn writes_lock_overrides_and_preserves_them_during_other_edits() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        let mut stale = crate::ConfigDocument::load(&path).unwrap();
        let mut lock_writer = crate::ConfigDocument::load(&path).unwrap();
        let mut edit = lock_writer.config().clone();
        edit.lock.layout = LockLayout::Split;
        edit.lock.wallpaper = Some("/tmp/lock-wallpaper.png".into());
        lock_writer.write(edit.clone()).unwrap();

        let mut unrelated = stale.config().clone();
        unrelated.shell.start_bar = false;
        stale.write(unrelated).unwrap();
        let mut current = crate::ConfigDocument::load(&path).unwrap();
        assert_eq!(current.config().lock, edit.lock);
        assert!(!current.config().shell.start_bar);

        let mut edit = current.config().clone();
        edit.lock.wallpaper = None;
        current.write(edit).unwrap();
        assert_eq!(
            crate::ConfigDocument::load(path)
                .unwrap()
                .config()
                .lock
                .wallpaper,
            None
        );
    }

    #[test]
    fn rejects_invalid_values() {
        let mut config = LockConfig {
            wallpaper: Some("relative/bg.png".into()),
            ..Default::default()
        };
        assert!(config.validate().is_err());

        config = LockConfig {
            blur_radius: MAX_LOCK_BLUR_RADIUS + 1,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        config = LockConfig {
            clock_format: String::new(),
            ..Default::default()
        };
        assert!(config.validate().is_err());

        config = LockConfig {
            clock_format: "%H:%M\n".into(),
            ..Default::default()
        };
        assert!(config.validate().is_err());
    }
}
