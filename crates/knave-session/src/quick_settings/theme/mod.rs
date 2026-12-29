//! Generate toolkit files from the same cascade used by native controls.
mod gtk;
mod qt;
use knave_config::{AppearanceConfig, ChromaPreference};
use knave_ui::toolkit::{Chroma, Contrast, Element, Scene, Theme, ThemePolicy, Widget, theme_file};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

type Palette = BTreeMap<String, String>;
type Error = Box<dyn std::error::Error + Send + Sync>;

fn scheme(a: &AppearanceConfig) -> Theme {
    if a.effective_theme().is_light() {
        Theme::Light
    } else {
        Theme::Dark
    }
}
pub(super) fn source(a: &AppearanceConfig) -> Result<PathBuf, Error> {
    Ok(theme_file::theme_css_path(
        theme_file::data_home()?,
        &a.theme_name,
        scheme(a),
    )?)
}

const PALETTE_KEYS: &[&str] = &[
    "accent",
    "primary",
    "secondary",
    "secondary-accent",
    "tertiary",
    "danger",
    "warning",
    "success",
    "canvas",
    "panel-surface",
    "surface-raised",
    "surface",
    "text",
    "text-secondary",
    "text-disabled",
    "border",
    "border-strong",
    "surface-hover",
    "surface-pressed",
    "surface-selected",
    "surface-menu",
    "surface-tooltip",
    "text-tooltip",
    "surface-sunken",
    "surface-input-hover",
    "surface-tint",
    "text-accent",
    "accent-hover",
    "accent-pressed",
    "on-accent",
    "control-muted",
    "nav-surface",
    "window-border-color",
    "edge-control",
    "edge-panel",
    "shell-panel-surface",
    "shell-card-surface",
    "shell-header-surface",
    "on-primary",
    "primary-surface",
    "primary-hover",
    "primary-pressed",
    "on-secondary",
    "secondary-surface",
    "secondary-hover",
    "secondary-pressed",
    "on-tertiary",
    "tertiary-surface",
    "tertiary-hover",
    "tertiary-pressed",
    "on-danger",
    "danger-surface",
    "danger-hover",
    "danger-pressed",
    "on-warning",
    "warning-surface",
    "warning-hover",
    "warning-pressed",
    "on-success",
    "success-surface",
    "success-hover",
    "success-pressed",
    "text-selected",
    "selection-background",
    "selection-foreground",
    "surface-disabled",
    "text-link",
    "text-link-visited",
    "focus-ring",
    "surface-alternate",
    "text-placeholder",
    "selection-inactive",
    "selection-inactive-text",
    "surface-view",
    "surface-card",
    "surface-headerbar",
    "surface-input",
    "text-input",
    "text-headerbar",
    "surface-popover",
    "text-menu",
    "border-disabled",
    "separator",
    "surface-dialog",
    "progress-fill",
    "progress-track",
    "scrollbar-thumb",
    "scrollbar-thumb-hover",
];

fn resolve(a: &AppearanceConfig, css: &str) -> Result<Palette, Error> {
    let policy = ThemePolicy::new(
        scheme(a),
        if a.high_contrast() {
            Contrast::High
        } else {
            Contrast::Standard
        },
        match a.chroma {
            ChromaPreference::Monochrome => Chroma::Monochrome,
            ChromaPreference::FullColor => Chroma::FullColor,
        },
    );
    let mut scene = Scene::new(Element::new(1, Widget::Panel))?;
    scene.set_theme_policy_stylesheets(policy, "", css)?;
    let mut p = Palette::new();
    for &key in PALETTE_KEYS {
        let color = scene
            .theme_color(&format!("--{key}"))
            .or_else(|| {
                let base = match key {
                    "text-selected" => "text",
                    "selection-background" => "accent",
                    "selection-foreground" => "on-accent",
                    "surface-disabled" => "surface-sunken",
                    "text-link" => "text-accent",
                    "text-link-visited" => "tertiary",
                    "focus-ring" => "accent",
                    "surface-alternate" => "surface",
                    "text-placeholder" => "text-secondary",
                    "selection-inactive" => "surface-selected",
                    "selection-inactive-text" => "text",
                    "surface-view" => "surface-raised",
                    "surface-card" => "surface-raised",
                    "surface-headerbar" => "surface-raised",
                    "surface-input" => "surface-sunken",
                    "text-input" => "text",
                    "text-headerbar" => "text",
                    "surface-popover" => "surface-menu",
                    "text-menu" => "text",
                    "border-disabled" => "border",
                    "separator" => "border",
                    "surface-dialog" => "surface-raised",
                    "progress-fill" => "accent",
                    "progress-track" => "surface",
                    "scrollbar-thumb" => "border-strong",
                    "scrollbar-thumb-hover" => "text-secondary",
                    _ => return None,
                };
                scene.theme_color(&format!("--{base}"))
            })
            .ok_or_else(|| format!("unresolved color --{key}"))?;
        p.insert(
            key.to_owned(),
            format!("#{:02x}{:02x}{:02x}", color.red, color.green, color.blue),
        );
    }
    Ok(p)
}

// The last generated bytes distinguish a managed file from a local edit.
// A crash between renames leaves a conservative conflict on the next write.
fn replace(path: &Path, contents: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(contents)?;
    tmp.persist(path)?;
    Ok(())
}

fn publish(root: &Path, name: &str, contents: &str) -> io::Result<bool> {
    let path = root.join(name);
    let saved = root.join("knave/generated/originals").join(name);
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() || meta.len() > 1024 * 1024 => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                path.display().to_string(),
            ));
        }
        Ok(_) => {
            let current = fs::read(&path)?;
            if current == contents.as_bytes() {
                return Ok(false);
            }
            if fs::read(&saved).as_deref().ok() != Some(current.as_slice()) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("preserving locally edited {}", path.display()),
                ));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    replace(&path, contents.as_bytes())?;
    replace(&saved, contents.as_bytes())?;
    Ok(true)
}

fn write(root: &Path, p: &Palette) -> Result<(), Error> {
    let mut errors = Vec::new();
    for (name, contents) in [
        ("themes/Knave/gtk-3.0/gtk.css", gtk::render(p, 3)),
        ("themes/Knave/gtk-4.0/gtk.css", gtk::render(p, 4)),
        ("qt5ct/colors/Knave.conf", qt::render(p, 5)),
        ("qt6ct/colors/Knave.conf", qt::render(p, 6)),
        ("knave/generated/Knave.qss", qt::widgets(p)),
        ("color-schemes/Knave.colors", qt::kde(p)),
        ("knave/generated/qtquickcontrols2.conf", qt::quick(p)),
    ] {
        if let Err(e) = publish(root, name, &contents) {
            errors.push(format!("{name}: {e}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join(", ").into())
    }
}

#[derive(Default)]
pub(super) struct Exporter {
    previous: Option<(AppearanceConfig, String)>,
}
impl Exporter {
    pub(super) fn refresh(&mut self, a: &AppearanceConfig, path: &Path) -> Result<(), Error> {
        let css = theme_file::load_css(path)?.unwrap_or_default();
        if self
            .previous
            .as_ref()
            .is_some_and(|(old, source)| old == a && source == &css)
        {
            return Ok(());
        }
        let p = resolve(a, &css)?;
        write(&theme_file::data_home()?, &p)?;
        self.previous = Some((a.clone(), css));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserve_modified_output() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(publish(root, "example", "first").unwrap());
        assert!(publish(root, "example", "second").unwrap());
        fs::write(root.join("example"), "local").unwrap();
        assert_eq!(
            publish(root, "example", "third").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read_to_string(root.join("example")).unwrap(), "local");
    }
    #[test]
    fn user_file_does_not_block_unrelated_exports() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("themes/Knave/gtk-3.0/gtk.css");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "user theme").unwrap();
        let p = resolve(&AppearanceConfig::default(), "").unwrap();
        assert!(write(dir.path(), &p).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "user theme");
        assert!(dir.path().join("color-schemes/Knave.colors").is_file());
    }
    #[test]
    fn all_profiles_resolve() {
        use knave_config::{ContrastPreference, Theme as Mode};
        for theme in [Mode::Light, Mode::Dark] {
            for contrast in [ContrastPreference::High, ContrastPreference::Standard] {
                for chroma in [ChromaPreference::Monochrome, ChromaPreference::FullColor] {
                    let a = AppearanceConfig {
                        theme,
                        contrast,
                        chroma,
                        ..Default::default()
                    };
                    let p = resolve(&a, "").unwrap();
                    assert!(!qt::widgets(&p).contains('@'));
                    for major in [3, 4] {
                        let css = gtk::render(&p, major);
                        assert!(css.contains("border-bottom: 2px solid transparent;"));
                        assert!(css.contains("label {\n  color: inherit;"));
                        assert_eq!(css.contains("popover > contents"), major == 4);
                    }
                    assert_eq!(p["selection-background"], p["accent"]);
                    assert_eq!(p["selection-foreground"], p["on-accent"]);
                    write(tempfile::tempdir().unwrap().path(), &p).unwrap();
                }
            }
        }
    }
    #[test]
    fn export_custom_accent_and_avoid_rewrites() {
        let dir = tempfile::tempdir().unwrap();
        let p = resolve(
            &AppearanceConfig::default(),
            ":root { --primary: #124578; }",
        )
        .unwrap();
        assert_eq!(p["accent"], "#124578");
        write(dir.path(), &p).unwrap();
        let path = dir.path().join("themes/Knave/gtk-3.0/gtk.css");
        let css = fs::read_to_string(&path).unwrap();
        assert!(!publish(dir.path(), "themes/Knave/gtk-3.0/gtk.css", &css).unwrap());
    }
}
