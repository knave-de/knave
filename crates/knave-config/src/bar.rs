//! Canonical configuration schema for the Knave status bar (`[shell.bar]`).
use crate::ConfigError;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use toml_edit::{Array, Item, Table, value};

pub const DEFAULT_BAR_HEIGHT: u16 = 36;
pub const MIN_BAR_HEIGHT: u16 = 24;
pub const MAX_BAR_HEIGHT: u16 = 64;
pub const MAX_BAR_MODULES: usize = 24;
pub const MAX_TRAY_VISIBLE: usize = 32;

/// Anchor edge for the status bar layer surface.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BarPosition {
    #[default]
    Top,
    Bottom,
}

impl BarPosition {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Bottom => "bottom",
        }
    }
}

/// Which outputs show a status bar layer surface.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BarOutputs {
    #[default]
    All,
    Primary,
}

impl BarOutputs {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Primary => "primary",
        }
    }
}

/// Configurable status bar module identifiers shared across `left`, `center`, and `right` groups.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BarModule {
    Launcher,
    Workspaces,
    WindowTitle,
    Clock,
    Tray,
    Notifications,
    System,
    Battery,
    Bluetooth,
    Microphone,
    Brightness,
    Power,
}

impl BarModule {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Launcher => "launcher",
            Self::Workspaces => "workspaces",
            Self::WindowTitle => "window_title",
            Self::Clock => "clock",
            Self::Tray => "tray",
            Self::Notifications => "notifications",
            Self::System => "system",
            Self::Battery => "battery",
            Self::Bluetooth => "bluetooth",
            Self::Microphone => "microphone",
            Self::Brightness => "brightness",
            Self::Power => "power",
        }
    }
}

/// Format policy for the `clock` bar module.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BarClockFormat {
    /// Day, month, date, and 24-hour time when space permits; compact HH:MM when narrow.
    #[default]
    Auto,
    #[serde(rename = "short_24")]
    Short24,
    #[serde(rename = "short_12")]
    Short12,
    #[serde(rename = "date_time_24")]
    DateTime24,
    #[serde(rename = "date_time_12")]
    DateTime12,
}

impl BarClockFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Short24 => "short_24",
            Self::Short12 => "short_12",
            Self::DateTime24 => "date_time_24",
            Self::DateTime12 => "date_time_12",
        }
    }
}

/// Filter policy for the `workspaces` bar module.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BarWorkspacesShow {
    #[default]
    All,
    Occupied,
    ActiveOnly,
}

impl BarWorkspacesShow {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Occupied => "occupied",
            Self::ActiveOnly => "active_only",
        }
    }
}

/// Indicators rendered inside the combined `system` Quick Settings island.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BarSystemItem {
    Network,
    Volume,
    Battery,
    Bluetooth,
    Microphone,
    Brightness,
}

impl BarSystemItem {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::Volume => "volume",
            Self::Battery => "battery",
            Self::Bluetooth => "bluetooth",
            Self::Microphone => "microphone",
            Self::Brightness => "brightness",
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct BarClockConfig {
    pub format: BarClockFormat,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct BarWorkspacesConfig {
    pub show: BarWorkspacesShow,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct BarTrayConfig {
    pub max_visible: usize,
}

impl Default for BarTrayConfig {
    fn default() -> Self {
        Self {
            max_visible: MAX_TRAY_VISIBLE,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct BarSystemConfig {
    pub items: Vec<BarSystemItem>,
}

impl Default for BarSystemConfig {
    fn default() -> Self {
        Self {
            items: vec![BarSystemItem::Network, BarSystemItem::Volume],
        }
    }
}

/// Typed `[shell.bar]` configuration consumed by Knave Shell and Overview.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct BarConfig {
    pub position: BarPosition,
    pub height: u16,
    pub outputs: BarOutputs,
    pub autohide: bool,
    pub left: Vec<BarModule>,
    pub center: Vec<BarModule>,
    pub right: Vec<BarModule>,
    pub clock: BarClockConfig,
    pub workspaces: BarWorkspacesConfig,
    pub tray: BarTrayConfig,
    pub system: BarSystemConfig,
}

impl Default for BarConfig {
    fn default() -> Self {
        Self {
            position: BarPosition::Top,
            height: DEFAULT_BAR_HEIGHT,
            outputs: BarOutputs::All,
            autohide: false,
            left: vec![
                BarModule::Launcher,
                BarModule::Workspaces,
                BarModule::WindowTitle,
            ],
            center: vec![BarModule::Clock],
            right: vec![BarModule::Tray, BarModule::Notifications, BarModule::System],
            clock: BarClockConfig::default(),
            workspaces: BarWorkspacesConfig::default(),
            tray: BarTrayConfig::default(),
            system: BarSystemConfig::default(),
        }
    }
}

impl BarConfig {
    pub(crate) fn validate(&self) -> Result<(), ConfigError> {
        if !(MIN_BAR_HEIGHT..=MAX_BAR_HEIGHT).contains(&self.height) {
            return Err(ConfigError::Invalid(format!(
                "shell.bar.height must be between {MIN_BAR_HEIGHT} and {MAX_BAR_HEIGHT}"
            )));
        }
        let module_count = self.left.len() + self.center.len() + self.right.len();
        if module_count > MAX_BAR_MODULES {
            return Err(ConfigError::Invalid(format!(
                "shell.bar must contain at most {MAX_BAR_MODULES} modules"
            )));
        }
        let mut seen_modules = HashSet::with_capacity(module_count);
        for module in self
            .left
            .iter()
            .chain(self.center.iter())
            .chain(self.right.iter())
        {
            if !seen_modules.insert(*module) {
                return Err(ConfigError::Invalid(format!(
                    "shell.bar contains duplicate module {:?}",
                    module.as_str()
                )));
            }
        }
        if self.tray.max_visible > MAX_TRAY_VISIBLE {
            return Err(ConfigError::Invalid(format!(
                "shell.bar.tray.max_visible must be at most {MAX_TRAY_VISIBLE}"
            )));
        }
        let mut seen_items = HashSet::with_capacity(self.system.items.len());
        for item in &self.system.items {
            if !seen_items.insert(*item) {
                return Err(ConfigError::Invalid(format!(
                    "shell.bar.system.items contains duplicate item {:?}",
                    item.as_str()
                )));
            }
        }
        Ok(())
    }
}

pub(crate) fn write(shell: &mut Item, config: &BarConfig) {
    let defaults = BarConfig::default();
    if config == &defaults && shell.get("bar").is_none() {
        return;
    }
    ensure_table(shell, "bar");
    let bar = &mut shell["bar"];
    bar["position"] = value(config.position.as_str());
    bar["height"] = value(i64::from(config.height));
    bar["outputs"] = value(config.outputs.as_str());
    bar["autohide"] = value(config.autohide);

    write_string_array(
        bar,
        "left",
        &config.left.iter().map(|m| m.as_str()).collect::<Vec<_>>(),
        &defaults.left.iter().map(|m| m.as_str()).collect::<Vec<_>>(),
    );
    write_string_array(
        bar,
        "center",
        &config.center.iter().map(|m| m.as_str()).collect::<Vec<_>>(),
        &defaults
            .center
            .iter()
            .map(|m| m.as_str())
            .collect::<Vec<_>>(),
    );
    write_string_array(
        bar,
        "right",
        &config.right.iter().map(|m| m.as_str()).collect::<Vec<_>>(),
        &defaults
            .right
            .iter()
            .map(|m| m.as_str())
            .collect::<Vec<_>>(),
    );

    if config.clock != defaults.clock || bar.get("clock").is_some() {
        ensure_table(bar, "clock");
        bar["clock"]["format"] = value(config.clock.format.as_str());
    }
    if config.workspaces != defaults.workspaces || bar.get("workspaces").is_some() {
        ensure_table(bar, "workspaces");
        bar["workspaces"]["show"] = value(config.workspaces.show.as_str());
    }
    if config.tray != defaults.tray || bar.get("tray").is_some() {
        ensure_table(bar, "tray");
        bar["tray"]["max_visible"] = value(config.tray.max_visible as i64);
    }
    if config.system != defaults.system || bar.get("system").is_some() {
        ensure_table(bar, "system");
        let system = &mut bar["system"];
        write_string_array(
            system,
            "items",
            &config
                .system
                .items
                .iter()
                .map(|i| i.as_str())
                .collect::<Vec<_>>(),
            &defaults
                .system
                .items
                .iter()
                .map(|i| i.as_str())
                .collect::<Vec<_>>(),
        );
    }
}

fn ensure_table(parent: &mut Item, key: &str) {
    if let Some(inline) = parent.get(key).and_then(Item::as_inline_table).cloned() {
        parent[key] = Item::Table(inline.into_table());
    }
    if !parent.get(key).is_some_and(Item::is_table) {
        parent[key] = Item::Table(Table::new());
    }
}

fn write_string_array(parent: &mut Item, key: &str, desired: &[&str], default_values: &[&str]) {
    let existing = parent.get(key).and_then(Item::as_array).map(|array| {
        array
            .iter()
            .filter_map(toml_edit::Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    });
    if existing.is_none() && desired == default_values {
        return;
    }
    if existing.as_deref().is_some_and(|current| {
        current
            .iter()
            .map(String::as_str)
            .eq(desired.iter().copied())
    }) {
        return;
    }
    let mut array = Array::new();
    for entry in desired {
        array.push(*entry);
    }
    parent[key] = Item::Value(array.into());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, ConfigDocument};

    #[test]
    fn default_config_keeps_bar_implicit_until_customized() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[shell]\nstart_bar = true\n").unwrap();
        let mut doc = ConfigDocument::load(&path).unwrap();
        assert_eq!(doc.config().shell.bar, BarConfig::default());

        let mut edited = doc.config().clone();
        edited.compositor.modkey = "Alt".into();
        doc.write(edited).unwrap();
        assert!(!doc.source().contains("[shell.bar"));
        assert!(doc.source().contains("start_bar = true"));
    }

    #[test]
    fn validation_rejects_out_of_range_and_duplicate_values() {
        let mut config = Config::default();
        config.shell.bar.validate().unwrap();

        for bad_height in [0, 23, 65, 200] {
            config.shell.bar.height = bad_height;
            assert!(config.validate().is_err(), "height={bad_height}");
        }
        config.shell.bar.height = DEFAULT_BAR_HEIGHT;

        // Duplicate within one group.
        config.shell.bar.left = vec![BarModule::Clock, BarModule::Clock];
        config.shell.bar.center = Vec::new();
        assert!(config.validate().is_err());

        // Duplicate across groups.
        config.shell.bar.left = vec![BarModule::Launcher, BarModule::Clock];
        config.shell.bar.right = vec![BarModule::Clock];
        assert!(config.validate().is_err());

        // Tray max_visible bound.
        config.shell.bar = BarConfig::default();
        config.shell.bar.tray.max_visible = MAX_TRAY_VISIBLE + 1;
        assert!(config.validate().is_err());

        // Duplicate system item.
        config.shell.bar = BarConfig::default();
        config.shell.bar.system.items = vec![BarSystemItem::Network, BarSystemItem::Network];
        assert!(config.validate().is_err());
    }

    #[test]
    fn round_trip_preserves_unknown_keys_and_array_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"[shell.bar]
future_bar = "keep" # note
left = [
  "launcher", # keep comment
  "window_title",
]
[shell.bar.clock]
future_clock = 7
format = "short_12"
[shell.bar.system]
future_system = true
items = ["network", "battery"]
"#,
        )
        .unwrap();

        let mut doc = ConfigDocument::load(&path).unwrap();
        let mut edited = doc.config().clone();
        edited.shell.bar.position = BarPosition::Bottom;
        edited.shell.bar.height = 44;
        edited.shell.bar.outputs = BarOutputs::Primary;
        edited.shell.bar.autohide = true;
        edited.shell.bar.center = vec![BarModule::Workspaces];
        edited.shell.bar.right = vec![
            BarModule::Clock,
            BarModule::Battery,
            BarModule::Power,
            BarModule::System,
        ];
        edited.shell.bar.workspaces.show = BarWorkspacesShow::Occupied;
        edited.shell.bar.tray.max_visible = 5;
        doc.write(edited.clone()).unwrap();

        let source = doc.source();
        assert!(source.contains("future_bar = \"keep\" # note"));
        assert!(source.contains("# keep comment"));
        assert!(source.contains("future_clock = 7"));
        assert!(source.contains("future_system = true"));

        let reloaded = ConfigDocument::load(&path).unwrap();
        assert_eq!(reloaded.config().shell.bar, edited.shell.bar);
    }
}
