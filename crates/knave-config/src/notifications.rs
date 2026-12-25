//! Canonical notification preferences; history and DND runtime state live separately.
use crate::ConfigError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use toml_edit::{Array, DocumentMut, Item, Table, value};

/// Which active output(s) display passive notification banners.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BannerMonitor {
    /// Show banners only on the primary output.
    #[default]
    Primary,
    /// Show banners on the currently focused output, falling back to primary.
    Focused,
    /// Show banners on every active output.
    All,
    /// Show banners on outputs matching `banner_outputs` (case-insensitive `*`/`?` globs).
    Outputs,
}

impl BannerMonitor {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Focused => "focused",
            Self::All => "all",
            Self::Outputs => "outputs",
        }
    }
}

pub const MAX_BANNER_OUTPUT_RULES: usize = 32;
pub const MAX_BANNER_OUTPUTS_CAP: usize = 16;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct NotificationConfig {
    pub enabled: bool,
    pub history_limit: usize,
    pub history_days: u32,
    pub banner_timeout_ms: u32,
    pub max_banners: usize,
    pub critical_in_dnd: bool,
    pub banner_monitor: BannerMonitor,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub banner_outputs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_banner_outputs: Option<usize>,
    pub app: BTreeMap<String, AppPolicy>,
}
impl Default for NotificationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            history_limit: 200,
            history_days: 7,
            banner_timeout_ms: 6000,
            max_banners: 3,
            critical_in_dnd: false,
            banner_monitor: BannerMonitor::Primary,
            banner_outputs: Vec::new(),
            max_banner_outputs: None,
            app: BTreeMap::new(),
        }
    }
}
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct AppPolicy {
    pub enabled: bool,
    pub banners: bool,
}
impl Default for AppPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            banners: true,
        }
    }
}
impl NotificationConfig {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !(1..=500).contains(&self.history_limit)
            || !(1..=365).contains(&self.history_days)
            || !(1000..=60000).contains(&self.banner_timeout_ms)
            || !(1..=3).contains(&self.max_banners)
            || self.app.len() > 256
            || self
                .app
                .keys()
                .any(|k| k.is_empty() || k.len() > 256 || k.chars().any(char::is_control))
        {
            return Err(ConfigError::Invalid("notifications: history_limit 1..500, history_days 1..365, banner_timeout_ms 1000..60000, max_banners 1..3; at most 256 named app policies".into()));
        }
        if self.banner_outputs.len() > MAX_BANNER_OUTPUT_RULES
            || self.banner_outputs.iter().any(|name| {
                name.trim().is_empty() || name.len() > 128 || name.chars().any(char::is_control)
            })
        {
            return Err(ConfigError::Invalid(format!(
                "notifications.banner_outputs: at most {MAX_BANNER_OUTPUT_RULES} non-empty output names or glob patterns (max 128 bytes)"
            )));
        }
        if self.banner_monitor == BannerMonitor::Outputs && self.banner_outputs.is_empty() {
            return Err(ConfigError::Invalid(
                "notifications.banner_outputs must not be empty when banner_monitor = \"outputs\""
                    .into(),
            ));
        }
        if self
            .max_banner_outputs
            .is_some_and(|limit| !(1..=MAX_BANNER_OUTPUTS_CAP).contains(&limit))
        {
            return Err(ConfigError::Invalid(format!(
                "notifications.max_banner_outputs must be between 1 and {MAX_BANNER_OUTPUTS_CAP}"
            )));
        }
        Ok(())
    }

    /// Resolve which active outputs should show passive notification banners,
    /// in deterministic order and capped by `max_banner_outputs`.
    ///
    /// `outputs` is the ordered list of currently active output names (primary
    /// first). When `mirrored` is true, only the primary output is eligible.
    /// If `banner_monitor = "outputs"` matches no connected output, this falls
    /// back to the primary output so notifications are not silently lost.
    pub fn resolve_banner_outputs<'a>(
        &self,
        outputs: &[&'a str],
        focused: Option<&str>,
        mirrored: bool,
    ) -> Vec<&'a str> {
        let Some(&primary) = outputs.first() else {
            return Vec::new();
        };
        if mirrored {
            return vec![primary];
        }
        let mut selected: Vec<&'a str> = match self.banner_monitor {
            BannerMonitor::Primary => vec![primary],
            BannerMonitor::Focused => {
                let target = focused
                    .and_then(|name| {
                        outputs
                            .iter()
                            .copied()
                            .find(|candidate| candidate.eq_ignore_ascii_case(name))
                    })
                    .unwrap_or(primary);
                vec![target]
            }
            BannerMonitor::All => outputs.to_vec(),
            BannerMonitor::Outputs => {
                let mut matched = Vec::new();
                for pattern in &self.banner_outputs {
                    for &candidate in outputs {
                        if output_matches_glob(pattern, candidate) && !matched.contains(&candidate)
                        {
                            matched.push(candidate);
                        }
                    }
                }
                if matched.is_empty() {
                    vec![primary]
                } else {
                    matched
                }
            }
        };
        if let Some(limit) = self.max_banner_outputs {
            selected.truncate(limit.max(1));
        }
        selected
    }
}

fn output_matches_glob(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let name: Vec<char> = name.to_lowercase().chars().collect();
    glob_chars(&pattern, &name)
}

fn glob_chars(pattern: &[char], name: &[char]) -> bool {
    match pattern.split_first() {
        None => name.is_empty(),
        Some(('*', rest)) => (0..=name.len()).any(|skip| glob_chars(rest, &name[skip..])),
        Some(('?', rest)) => {
            matches!(name.split_first(), Some((_, tail)) if glob_chars(rest, tail))
        }
        Some((head, rest)) => {
            matches!(name.split_first(), Some((ch, tail)) if ch == head && glob_chars(rest, tail))
        }
    }
}
pub(super) fn apply(document: &mut DocumentMut, config: &NotificationConfig) {
    // Merge through the existing table so unknown keys and comments survive settings writes.
    if let Some(t) = document
        .get("notifications")
        .and_then(Item::as_inline_table)
        .cloned()
    {
        document["notifications"] = Item::Table(t.into_table());
    }
    if document.get("notifications").is_none() {
        document["notifications"] = Item::Table(Table::new());
    }
    let n = &mut document["notifications"];
    n["enabled"] = value(config.enabled);
    n["history_limit"] = value(config.history_limit as i64);
    n["history_days"] = value(i64::from(config.history_days));
    n["banner_timeout_ms"] = value(i64::from(config.banner_timeout_ms));
    n["max_banners"] = value(config.max_banners as i64);
    n["critical_in_dnd"] = value(config.critical_in_dnd);
    n["banner_monitor"] = value(config.banner_monitor.as_str());
    let existing_outputs = n.get("banner_outputs").and_then(Item::as_array).map(|arr| {
        arr.iter()
            .filter_map(toml_edit::Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    });
    if config.banner_outputs.is_empty() {
        if existing_outputs.is_some() {
            let _ = n.as_table_like_mut().map(|t| t.remove("banner_outputs"));
        }
    } else if existing_outputs.as_deref() != Some(config.banner_outputs.as_slice()) {
        let mut array = Array::new();
        for name in &config.banner_outputs {
            array.push(name.as_str());
        }
        n["banner_outputs"] = Item::Value(array.into());
    }
    match config.max_banner_outputs {
        Some(limit) => n["max_banner_outputs"] = value(limit as i64),
        None => {
            if let Some(table) = n.as_table_like_mut() {
                table.remove("max_banner_outputs");
            }
        }
    }
    for (id, policy) in &config.app {
        if n.get("app").is_none() {
            n["app"] = Item::Table(Table::new());
        }
        if n["app"].get(id).is_none() {
            n["app"][id] = Item::Table(Table::new());
        }
        n["app"][id]["enabled"] = value(policy.enabled);
        n["app"][id]["banners"] = value(policy.banners);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_bounds_and_preserves_unknown_settings() {
        let mut c = NotificationConfig::default();
        assert!(c.validate().is_ok());
        c.max_banners = 4;
        assert!(c.validate().is_err());
        c.max_banners = 3;
        c.banner_monitor = BannerMonitor::Outputs;
        c.banner_outputs = vec!["DP-1".into(), "HDMI-A-*".into()];
        c.max_banner_outputs = Some(1);
        assert!(c.validate().is_ok());
        c.app.insert(
            "org.test.App".into(),
            AppPolicy {
                enabled: true,
                banners: false,
            },
        );
        let mut d="[notifications]\nfuture = 42 # keep\n[notifications.app.\"org.test.App\"]\nfuture = true\n".parse().unwrap();
        apply(&mut d, &c);
        let s = d.to_string();
        assert!(s.contains("42 # keep"));
        assert!(s.contains("future = true"));
        let parsed: crate::Config = toml::from_str(&s).unwrap();
        assert_eq!(parsed.notifications, c);

        // Clearing optional targeting fields removes them while keeping unknown keys.
        c.banner_monitor = BannerMonitor::Focused;
        c.banner_outputs.clear();
        c.max_banner_outputs = None;
        apply(&mut d, &c);
        let s = d.to_string();
        assert!(s.contains("42 # keep"));
        assert!(!s.contains("banner_outputs"));
        assert!(!s.contains("max_banner_outputs"));
        let parsed: crate::Config = toml::from_str(&s).unwrap();
        assert_eq!(parsed.notifications, c);
    }

    #[test]
    fn resolves_banner_outputs_across_modes_caps_and_mirroring() {
        let outputs = ["eDP-1", "DP-1", "HDMI-A-1"];
        let mut c = NotificationConfig::default();
        assert_eq!(
            c.resolve_banner_outputs(&[], Some("DP-1"), false),
            Vec::<&str>::new()
        );
        assert_eq!(
            c.resolve_banner_outputs(&outputs, Some("DP-1"), false),
            vec!["eDP-1"]
        );

        c.banner_monitor = BannerMonitor::Focused;
        assert_eq!(
            c.resolve_banner_outputs(&outputs, Some("DP-1"), false),
            vec!["DP-1"]
        );
        assert_eq!(
            c.resolve_banner_outputs(&outputs, Some("dp-1"), false),
            vec!["DP-1"]
        );
        assert_eq!(
            c.resolve_banner_outputs(&outputs, Some("missing"), false),
            vec!["eDP-1"]
        );
        assert_eq!(
            c.resolve_banner_outputs(&outputs, Some("DP-1"), true),
            vec!["eDP-1"]
        );

        c.banner_monitor = BannerMonitor::All;
        assert_eq!(
            c.resolve_banner_outputs(&outputs, Some("DP-1"), false),
            vec!["eDP-1", "DP-1", "HDMI-A-1"]
        );
        c.max_banner_outputs = Some(2);
        assert_eq!(
            c.resolve_banner_outputs(&outputs, Some("DP-1"), false),
            vec!["eDP-1", "DP-1"]
        );
        assert_eq!(
            c.resolve_banner_outputs(&outputs, Some("DP-1"), true),
            vec!["eDP-1"]
        );

        c.banner_monitor = BannerMonitor::Outputs;
        c.banner_outputs = vec!["hdmi-*".into(), "DP-1".into(), "dp-1".into()];
        c.max_banner_outputs = None;
        assert_eq!(
            c.resolve_banner_outputs(&outputs, Some("eDP-1"), false),
            vec!["HDMI-A-1", "DP-1"]
        );
        c.max_banner_outputs = Some(1);
        assert_eq!(
            c.resolve_banner_outputs(&outputs, Some("eDP-1"), false),
            vec!["HDMI-A-1"]
        );
        c.banner_outputs = vec!["DP-9".into()];
        assert_eq!(
            c.resolve_banner_outputs(&outputs, Some("DP-1"), false),
            vec!["eDP-1"]
        );
        assert_eq!(
            c.resolve_banner_outputs(&outputs, Some("DP-1"), true),
            vec!["eDP-1"]
        );
    }
}

#[cfg(test)]
mod bounds {
    #[test]
    fn every_notification_setting_rejects_invalid_bounds() {
        for field in [
            "history_limit",
            "history_days",
            "banner_timeout_ms",
            "max_banners",
        ] {
            for invalid in [0, 1000000] {
                let source = format!("[notifications]\n{field} = {invalid}\n");
                let config: crate::Config = toml::from_str(&source).unwrap();
                assert!(config.validate().is_err(), "{field}={invalid}");
            }
        }
        for invalid in [0, 17] {
            let source = format!("[notifications]\nmax_banner_outputs = {invalid}\n");
            let config: crate::Config = toml::from_str(&source).unwrap();
            assert!(config.validate().is_err(), "max_banner_outputs={invalid}");
        }
        for source in [
            "banner_monitor = \"outputs\"",
            "banner_monitor = \"outputs\"\nbanner_outputs = []",
            "banner_outputs = [\"\"]",
            "banner_outputs = [\"   \"]",
            "banner_outputs = [\"bad\\nname\"]",
        ] {
            let config: crate::Config =
                toml::from_str(&format!("[notifications]\n{source}\n")).unwrap();
            assert!(config.validate().is_err(), "{source}");
        }
        for source in [
            "history_limit = 1\nhistory_days = 1\nbanner_timeout_ms = 1000\nmax_banners = 1",
            "history_limit = 500\nhistory_days = 365\nbanner_timeout_ms = 60000\nmax_banners = 3",
            "banner_monitor = \"focused\"\nmax_banner_outputs = 1",
            "banner_monitor = \"all\"\nmax_banner_outputs = 16",
            "banner_monitor = \"outputs\"\nbanner_outputs = [\"DP-1\", \"HDMI-*\"]",
        ] {
            let config: crate::Config =
                toml::from_str(&format!("[notifications]\n{source}\n")).unwrap();
            assert!(config.validate().is_ok(), "{source}");
        }
    }
}
