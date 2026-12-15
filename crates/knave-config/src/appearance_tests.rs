use super::*;
use crate::appearance::*;

#[test]
fn appearance_writes_preserve_nested_unknown_and_inline_tables() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs::write(
        &path,
        r##"[compositor.appearance]
custom = "keep"
focused = { opacity = 80, future = 42, blur = { enabled = true, radius = 6, custom = 9 } }
[compositor.appearance.gaps.outer]
top = 12
future_edge = 7
"##,
    )
    .unwrap();
    let mut document = ConfigDocument::load(&path).unwrap();
    let mut config = document.config().clone();
    config.compositor.appearance.gaps.outer.left = 20;
    config.compositor.appearance.focused.opacity = 75;
    document.write(config.clone()).unwrap();
    assert_eq!(ConfigDocument::load(&path).unwrap().config(), &config);
    let source: toml::Value = toml::from_str(&document.source()).unwrap();
    let appearance = &source["compositor"]["appearance"];
    assert_eq!(appearance["custom"].as_str(), Some("keep"));
    assert_eq!(appearance["focused"]["future"].as_integer(), Some(42));
    assert_eq!(
        appearance["focused"]["blur"]["custom"].as_integer(),
        Some(9)
    );
    assert_eq!(
        appearance["gaps"]["outer"]["future_edge"].as_integer(),
        Some(7)
    );
}

#[test]
fn theme_defaults_stay_implicit_after_unrelated_settings_write() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs::write(
        &path,
        "[appearance.theme]\ntheme = \"knave\"\nmode = \"dark\"\n",
    )
    .unwrap();
    let mut document = ConfigDocument::load(&path).unwrap();
    let mut config = document.config().clone();
    config.portal.reduced_motion = true;
    document.write(config).unwrap();
    let source: toml::Value = toml::from_str(&document.source()).unwrap();
    let focused = &source["compositor"]["appearance"]["focused"];
    assert!(focused.get("border_color").is_none());
    assert!(focused.get("shadows").is_none());
    let reloaded = ConfigDocument::load(&path).unwrap();
    assert!(reloaded.config().portal.reduced_motion);
    assert_eq!(reloaded.config().compositor.appearance.gaps.inner.top, 6);
    assert_eq!(reloaded.config().compositor.appearance.gaps.outer.top, 6);
}

#[test]
fn explicit_theme_appearance_tables_survive_settings_write() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs::write(
        &path,
        r##"[compositor.appearance.focused.border_color]
top = "#8090b0ff"
right = "#8090b0ff"
bottom = "#8090b0ff"
left = "#8090b0ff"

[compositor.appearance.focused.shadows.top]
enabled = true
color = "#12345678"
blur_radius = 9
spread = 1
offset_x = 2
offset_y = 3
"##,
    )
    .unwrap();
    let mut document = ConfigDocument::load(&path).unwrap();
    let mut config = document.config().clone();
    config.portal.reduced_motion = true;
    document.write(config).unwrap();
    let source: toml::Value = toml::from_str(&document.source()).unwrap();
    let appearance = &source["compositor"]["appearance"];
    assert_eq!(
        appearance["focused"]["border_color"]["top"].as_str(),
        Some("#8090b0ff")
    );
    assert_eq!(
        appearance["focused"]["shadows"]["top"]["enabled"].as_bool(),
        Some(true)
    );
    assert_eq!(
        appearance["focused"]["shadows"]["top"]["color"].as_str(),
        Some("#12345678")
    );
}

#[test]
fn appearance_overrides_can_be_reset_to_theme_defaults() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs::write(
        &path,
        r##"[compositor.appearance.focused.border_color]
top = "#ff0000ff"
right = "#ff0000ff"
bottom = "#ff0000ff"
left = "#ff0000ff"

[compositor.appearance.focused.shadows.top]
enabled = true
color = "#12345678"
blur_radius = 9
spread = 1
offset_x = 2
offset_y = 3
"##,
    )
    .unwrap();
    let mut document = ConfigDocument::load(&path).unwrap();
    let mut config = document.config().clone();
    config.compositor.appearance.focused.border_color = EdgeColors::default();
    config.compositor.appearance.focused.shadows = Shadows::default();

    document.write(config.clone()).unwrap();

    let reloaded = ConfigDocument::load(&path).unwrap();
    assert_eq!(
        reloaded.config().compositor.appearance.focused,
        config.compositor.appearance.focused
    );
    let source: toml::Value = toml::from_str(&document.source()).unwrap();
    let focused = &source["compositor"]["appearance"]["focused"];
    assert!(focused.get("border_color").is_some());
    assert!(focused.get("shadows").is_some());
}

#[test]
fn invalid_effects_reject_before_touching_source() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    let mut document = ConfigDocument::write_default_at(&path).unwrap();
    let source = fs::read_to_string(&path).unwrap();
    for change in [
        |a: &mut WindowAppearance| a.focused.opacity = 101,
        |a: &mut WindowAppearance| a.unfocused.blur.passes = 0,
        |a: &mut WindowAppearance| a.focused.blur.radius = 65,
        |a: &mut WindowAppearance| a.gaps.inner.top = 4097,
        |a: &mut WindowAppearance| a.border.width.left = 129,
        |a: &mut WindowAppearance| a.focused.border_color.top = "#gg0000".into(),
        |a: &mut WindowAppearance| a.unfocused.shadows.right.offset_x = 257,
    ] {
        let mut config = document.config().clone();
        change(&mut config.compositor.appearance);
        assert!(document.write(config).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
    }
    assert_eq!(rgba("#ff000080"), Some([1.0, 0.0, 0.0, 128.0 / 255.0]));
    assert!(rgba("#💥💥💥").is_none());
}

#[test]
fn shipped_appearance_examples_validate() {
    let config: Config = toml::from_str(include_str!("../../../config.example.toml")).unwrap();
    config.validate().unwrap();
    assert!(config.shell.start_overview_service);
    // The example demonstrates one override; the modifier-release Overview
    // toggle default stays active without a MOD entry.
    assert!(config.compositor.bind.iter().any(|binding| {
        binding.keys == "MOD+Q" && binding.dispatch == "exec" && binding.args == ["bemenu-run"]
    }));
    assert!(
        !config
            .compositor
            .bind
            .iter()
            .any(|binding| binding.keys == "MOD")
    );
    let reference = include_str!("../../../docs/architecture/window-appearance.md");
    let sample = reference
        .split("```toml\n")
        .nth(1)
        .unwrap()
        .split("```")
        .next()
        .unwrap();
    let config: Config = toml::from_str(sample).unwrap();
    config.validate().unwrap();
}

#[test]
fn appearance_helpers_report_effective_theme_and_contrast() {
    let mut appearance = AppearanceConfig::default();
    assert_eq!(appearance.theme, Theme::System);
    assert_eq!(appearance.effective_theme(), Theme::Dark);
    assert!(!appearance.high_contrast());
    appearance.theme = Theme::Light;
    appearance.contrast = ContrastPreference::High;
    assert_eq!(appearance.effective_theme(), Theme::Light);
    assert!(appearance.high_contrast());
    appearance.theme = Theme::Dark;
    assert_eq!(appearance.effective_theme(), Theme::Dark);
}

#[test]
fn default_config_write_omits_portal_theme_overrides() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    let document = ConfigDocument::write_default_at(&path).unwrap();
    let source: toml::Value = toml::from_str(&document.source()).unwrap();
    let portal = source["portal"].as_table().unwrap();
    let mut keys: Vec<_> = portal.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["enabled", "reduced_motion"]);
}
