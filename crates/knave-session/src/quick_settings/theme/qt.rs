use std::{collections::BTreeMap, fmt::Write};

/// Optional Qt Widgets geometry. A QPalette alone cannot style Fusion subcontrols.
pub(super) fn widgets(p: &BTreeMap<String, String>) -> String {
    let mut sheet = include_str!("widgets.qss").to_owned();
    for key in super::PALETTE_KEYS {
        sheet = sheet.replace(&format!("@{key};"), &format!("{};", p[*key]));
    }
    sheet
}

const WHITE: Rgb = Rgb(255, 255, 255);
const BLACK: Rgb = Rgb(0, 0, 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rgb(u8, u8, u8);

impl Rgb {
    fn parse(value: &str) -> Option<Self> {
        let hex = value.strip_prefix('#').unwrap_or(value);
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        Some(Self(r, g, b))
    }

    fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }

    fn argb(self) -> String {
        format!("#ff{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }

    fn csv(self) -> String {
        format!("{},{},{}", self.0, self.1, self.2)
    }

    fn blend(self, other: Self, amount: f32) -> Self {
        let t = amount.clamp(0.0, 1.0);
        let channel = |a: u8, b: u8| {
            let mixed = f32::from(a) * (1.0 - t) + f32::from(b) * t;
            mixed.round().clamp(0.0, 255.0) as u8
        };
        Self(
            channel(self.0, other.0),
            channel(self.1, other.1),
            channel(self.2, other.2),
        )
    }

    fn luminance(self) -> f32 {
        let linear = |c: u8| {
            let v = f32::from(c) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(self.0) + 0.7152 * linear(self.1) + 0.0722 * linear(self.2)
    }

    fn contrast(self, other: Self) -> f32 {
        let a = self.luminance();
        let b = other.luminance();
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
}

fn color(p: &BTreeMap<String, String>, key: &str) -> Rgb {
    p.get(key)
        .and_then(|value| Rgb::parse(value))
        .unwrap_or_else(|| panic!("missing or invalid opaque palette color '{key}'"))
}

struct Bevel {
    light: Rgb,
    midlight: Rgb,
    dark: Rgb,
    mid: Rgb,
    shadow: Rgb,
}

fn bevel(button: Rgb) -> Bevel {
    if button.luminance() < 0.5 {
        Bevel {
            light: button.blend(WHITE, 0.24),
            midlight: button.blend(WHITE, 0.12),
            mid: button.blend(BLACK, 0.20),
            dark: button.blend(BLACK, 0.36),
            shadow: button.blend(BLACK, 0.58),
        }
    } else {
        Bevel {
            light: button.blend(WHITE, 0.65),
            midlight: button.blend(WHITE, 0.32),
            mid: button.blend(BLACK, 0.14),
            dark: button.blend(BLACK, 0.30),
            shadow: button.blend(BLACK, 0.52),
        }
    }
}

fn join_argb(colors: &[Rgb]) -> String {
    let mut out = String::with_capacity(colors.len() * 11);
    for (idx, c) in colors.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        out.push_str(&c.argb());
    }
    out
}

/// Renders a qt5ct (`major < 6`, 21 roles ending at `PlaceholderText`) or
/// qt6ct (`major >= 6`, 22 roles adding `QPalette::Accent`) color scheme.
pub(super) fn render(p: &BTreeMap<String, String>, major: u8) -> String {
    let canvas = color(p, "canvas");
    let surface_raised = color(p, "surface-raised");
    let surface = color(p, "surface");
    let surface_alternate = color(p, "surface-alternate");
    let surface_disabled = color(p, "surface-disabled");
    let surface_tooltip = color(p, "surface-tooltip");
    let text = color(p, "text");
    let text_secondary = color(p, "text-secondary");
    let text_disabled = color(p, "text-disabled");
    let text_tooltip = color(p, "text-tooltip");
    let text_link = color(p, "text-link");
    let text_link_visited = color(p, "text-link-visited");
    let selection_bg = color(p, "selection-background");
    let selection_fg = color(p, "selection-foreground");
    let border_strong = color(p, "border-strong");
    let primary = color(p, "accent");

    let active_bevel = bevel(surface);
    let disabled_bevel = bevel(surface_disabled);
    let inactive_accent = primary.blend(surface, 0.35);

    // Order matches QPalette::ColorRole enum values 0..=21.
    let mut active = vec![
        text,    // 0: WindowText
        surface, // 1: Button
        active_bevel.light,
        active_bevel.midlight,
        active_bevel.dark,
        active_bevel.mid,
        text,           // 6: Text
        text,           // 7: BrightText
        text,           // 8: ButtonText
        surface_raised, // 9: Base
        canvas,         // 10: Window
        active_bevel.shadow,
        selection_bg,                 // 12: Highlight
        selection_fg,                 // 13: HighlightedText
        text_link,                    // 14: Link
        text_link_visited,            // 15: LinkVisited
        surface_alternate,            // 16: AlternateBase
        canvas,                       // 17: NoRole
        surface_tooltip,              // 18: ToolTipBase
        text_tooltip,                 // 19: ToolTipText
        color(p, "text-placeholder"), // 20: PlaceholderText
    ];
    let mut disabled = vec![
        text_disabled,    // 0: WindowText
        surface_disabled, // 1: Button
        disabled_bevel.light,
        disabled_bevel.midlight,
        disabled_bevel.dark,
        disabled_bevel.mid,
        text_disabled,    // 6: Text
        text_disabled,    // 7: BrightText
        text_disabled,    // 8: ButtonText
        surface_disabled, // 9: Base
        canvas,           // 10: Window
        disabled_bevel.shadow,
        surface_disabled, // 12: Highlight
        text_disabled,    // 13: HighlightedText
        text_disabled,    // 14: Link
        text_disabled,    // 15: LinkVisited
        surface_disabled, // 16: AlternateBase
        canvas,           // 17: NoRole
        surface_tooltip,  // 18: ToolTipBase
        text_disabled,    // 19: ToolTipText
        text_disabled,    // 20: PlaceholderText
    ];
    let mut inactive = vec![
        text_secondary, // 0: WindowText
        surface,        // 1: Button
        active_bevel.light,
        active_bevel.midlight,
        active_bevel.dark,
        active_bevel.mid,
        text_secondary, // 6: Text
        text,           // 7: BrightText
        text_secondary, // 8: ButtonText
        surface_raised, // 9: Base
        canvas,         // 10: Window
        active_bevel.shadow,
        color(p, "selection-inactive"),      // 12: Highlight
        color(p, "selection-inactive-text"), // 13: HighlightedText
        text_link,                           // 14: Link
        text_link_visited,                   // 15: LinkVisited
        surface_alternate,                   // 16: AlternateBase
        canvas,                              // 17: NoRole
        surface_tooltip,                     // 18: ToolTipBase
        text_tooltip,                        // 19: ToolTipText
        color(p, "text-placeholder"),        // 20: PlaceholderText
    ];

    if major >= 6 {
        active.push(primary); // 21: Accent
        disabled.push(border_strong); // 21: Accent
        inactive.push(inactive_accent); // 21: Accent
    }

    let mut out = String::new();
    writeln!(out, "[ColorScheme]").unwrap();
    writeln!(out, "active_colors={}", join_argb(&active)).unwrap();
    writeln!(out, "disabled_colors={}", join_argb(&disabled)).unwrap();
    writeln!(out, "inactive_colors={}", join_argb(&inactive)).unwrap();
    out
}

struct KdeColorSet {
    bg_alternate: Rgb,
    bg_normal: Rgb,
    deco_focus: Rgb,
    deco_hover: Rgb,
    fg_active: Rgb,
    fg_inactive: Rgb,
    fg_link: Rgb,
    fg_negative: Rgb,
    fg_neutral: Rgb,
    fg_normal: Rgb,
    fg_positive: Rgb,
    fg_visited: Rgb,
}

fn write_kde_set(out: &mut String, section: &str, set: KdeColorSet) {
    writeln!(out, "[{section}]").unwrap();
    writeln!(out, "BackgroundAlternate={}", set.bg_alternate.csv()).unwrap();
    writeln!(out, "BackgroundNormal={}", set.bg_normal.csv()).unwrap();
    writeln!(out, "DecorationFocus={}", set.deco_focus.csv()).unwrap();
    writeln!(out, "DecorationHover={}", set.deco_hover.csv()).unwrap();
    writeln!(out, "ForegroundActive={}", set.fg_active.csv()).unwrap();
    writeln!(out, "ForegroundInactive={}", set.fg_inactive.csv()).unwrap();
    writeln!(out, "ForegroundLink={}", set.fg_link.csv()).unwrap();
    writeln!(out, "ForegroundNegative={}", set.fg_negative.csv()).unwrap();
    writeln!(out, "ForegroundNeutral={}", set.fg_neutral.csv()).unwrap();
    writeln!(out, "ForegroundNormal={}", set.fg_normal.csv()).unwrap();
    writeln!(out, "ForegroundPositive={}", set.fg_positive.csv()).unwrap();
    writeln!(out, "ForegroundVisited={}", set.fg_visited.csv()).unwrap();
    writeln!(out).unwrap();
}

fn best_on(bg: Rgb, preferred: Rgb, fallback: Rgb) -> Rgb {
    if preferred.contrast(bg) >= 4.5 {
        preferred
    } else {
        fallback
    }
}

/// Renders a KDE `.colors` scheme covering KColorScheme and Kirigami color sets
/// (`Button`, `Complementary`, `Header`, `Header][Inactive`, `Selection`,
/// `Tooltip`, `View`, `Window`), color effects, and window-manager roles.
pub(super) fn kde(p: &BTreeMap<String, String>) -> String {
    let canvas = color(p, "canvas");
    let surface_raised = color(p, "surface-raised");
    let surface = color(p, "surface");
    let surface_hover = color(p, "surface-hover");
    let surface_sunken = color(p, "surface-sunken");
    let surface_alternate = color(p, "surface-alternate");
    let surface_disabled = color(p, "surface-disabled");
    let surface_selected = color(p, "surface-selected");
    let surface_tooltip = color(p, "surface-tooltip");
    let shell_header = color(p, "shell-header-surface");
    let shell_panel = color(p, "shell-panel-surface");
    let nav_surface = color(p, "nav-surface");
    let text = color(p, "text");
    let text_secondary = color(p, "text-secondary");
    let text_disabled = color(p, "text-disabled");
    let text_tooltip = color(p, "text-tooltip");
    let text_selected = color(p, "text-selected");
    let text_link = color(p, "text-link");
    let text_link_visited = color(p, "text-link-visited");
    let selection_bg = color(p, "selection-background");
    let selection_fg = color(p, "selection-foreground");
    let focus_ring = color(p, "focus-ring");
    let primary = color(p, "accent");
    let primary_hover = color(p, "primary-hover");
    let danger = color(p, "danger");
    let warning = color(p, "warning");
    let success = color(p, "success");
    let border = color(p, "border");
    let window_border = color(p, "window-border-color");

    let mut out = String::new();

    writeln!(out, "[ColorEffects:Disabled]").unwrap();
    writeln!(out, "ChangeSelectionColor=true").unwrap();
    writeln!(out, "Color={}", surface_disabled.csv()).unwrap();
    writeln!(out, "ColorAmount=0").unwrap();
    writeln!(out, "ColorEffect=0").unwrap();
    writeln!(out, "ContrastAmount=0.65").unwrap();
    writeln!(out, "ContrastEffect=1").unwrap();
    writeln!(out, "Enable=true").unwrap();
    writeln!(out, "IntensityAmount=0.1").unwrap();
    writeln!(out, "IntensityEffect=2").unwrap();
    writeln!(out).unwrap();

    // Matches Breeze: keep inactive text crisp while still allowing selection
    // tinting on unfocused windows.
    writeln!(out, "[ColorEffects:Inactive]").unwrap();
    writeln!(out, "ChangeSelectionColor=true").unwrap();
    writeln!(out, "Color={}", surface_selected.csv()).unwrap();
    writeln!(out, "ColorAmount=0.025").unwrap();
    writeln!(out, "ColorEffect=2").unwrap();
    writeln!(out, "ContrastAmount=0.1").unwrap();
    writeln!(out, "ContrastEffect=2").unwrap();
    writeln!(out, "Enable=false").unwrap();
    writeln!(out, "IntensityAmount=0").unwrap();
    writeln!(out, "IntensityEffect=0").unwrap();
    writeln!(out).unwrap();

    let shared =
        |bg_normal: Rgb, bg_alternate: Rgb, fg_normal: Rgb, fg_inactive: Rgb| KdeColorSet {
            bg_alternate,
            bg_normal,
            deco_focus: focus_ring,
            deco_hover: primary_hover,
            fg_active: primary,
            fg_inactive,
            fg_link: text_link,
            fg_negative: danger,
            fg_neutral: warning,
            fg_normal,
            fg_positive: success,
            fg_visited: text_link_visited,
        };

    write_kde_set(
        &mut out,
        "Colors:Button",
        shared(surface, surface_hover, text, text_secondary),
    );
    write_kde_set(
        &mut out,
        "Colors:Complementary",
        shared(shell_panel, surface_sunken, text, text_secondary),
    );
    write_kde_set(
        &mut out,
        "Colors:Header",
        shared(shell_header, nav_surface, text, text_secondary),
    );
    write_kde_set(
        &mut out,
        "Colors:Header][Inactive",
        shared(canvas, shell_header, text_secondary, text_disabled),
    );
    write_kde_set(
        &mut out,
        "Colors:Selection",
        KdeColorSet {
            bg_alternate: surface_selected,
            bg_normal: selection_bg,
            deco_focus: focus_ring,
            deco_hover: primary_hover,
            fg_active: best_on(selection_bg, primary, selection_fg),
            fg_inactive: best_on(selection_bg, text_selected, selection_fg),
            fg_link: best_on(selection_bg, text_link, selection_fg),
            fg_negative: best_on(selection_bg, danger, selection_fg),
            fg_neutral: best_on(selection_bg, warning, selection_fg),
            fg_normal: selection_fg,
            fg_positive: best_on(selection_bg, success, selection_fg),
            fg_visited: best_on(selection_bg, text_link_visited, selection_fg),
        },
    );
    write_kde_set(
        &mut out,
        "Colors:Tooltip",
        shared(
            surface_tooltip,
            surface_raised,
            text_tooltip,
            text_secondary,
        ),
    );
    write_kde_set(
        &mut out,
        "Colors:View",
        shared(surface_raised, surface_alternate, text, text_secondary),
    );
    write_kde_set(
        &mut out,
        "Colors:Window",
        shared(canvas, surface_raised, text, text_secondary),
    );

    writeln!(out, "[General]").unwrap();
    writeln!(out, "ColorScheme=Knave").unwrap();
    writeln!(out, "Name=Knave").unwrap();
    writeln!(out, "shadeSortColumn=true").unwrap();
    writeln!(out).unwrap();

    writeln!(out, "[KDE]").unwrap();
    writeln!(out, "contrast=4").unwrap();
    writeln!(out).unwrap();

    writeln!(out, "[WM]").unwrap();
    writeln!(out, "activeBackground={}", shell_header.csv()).unwrap();
    writeln!(out, "activeBlend={}", text.csv()).unwrap();
    writeln!(out, "activeForeground={}", text.csv()).unwrap();
    writeln!(out, "frame={}", window_border.csv()).unwrap();
    writeln!(out, "inactiveBackground={}", canvas.csv()).unwrap();
    writeln!(out, "inactiveBlend={}", text_secondary.csv()).unwrap();
    writeln!(out, "inactiveForeground={}", text_secondary.csv()).unwrap();
    writeln!(out, "inactiveFrame={}", border.csv()).unwrap();

    out
}

/// Renders a Qt Quick Controls `qtquickcontrols2.conf` configuration targeting
/// Fusion (with its full named palette) alongside Material and Universal theme
/// fallbacks.
pub(super) fn quick(p: &BTreeMap<String, String>) -> String {
    let canvas = color(p, "canvas");
    let surface_raised = color(p, "surface-raised");
    let surface = color(p, "surface");
    let surface_alternate = color(p, "surface-alternate");
    let surface_tooltip = color(p, "surface-tooltip");
    let text = color(p, "text");
    let placeholder = color(p, "text-placeholder");
    let text_tooltip = color(p, "text-tooltip");
    let text_link = color(p, "text-link");
    let text_link_visited = color(p, "text-link-visited");
    let selection_bg = color(p, "selection-background");
    let selection_fg = color(p, "selection-foreground");
    let primary = color(p, "accent");

    let bevel = bevel(surface);
    let theme = if canvas.luminance() < 0.5 {
        "Dark"
    } else {
        "Light"
    };

    let mut out = String::new();
    // Leave [Controls] Style unset so existing user/app toolkit choices stay intact.
    writeln!(out, "[Fusion\\Palette]").unwrap();
    writeln!(out, "Window={}", canvas.hex()).unwrap();
    writeln!(out, "WindowText={}", text.hex()).unwrap();
    writeln!(out, "Base={}", surface_raised.hex()).unwrap();
    writeln!(out, "AlternateBase={}", surface_alternate.hex()).unwrap();
    writeln!(out, "ToolTipBase={}", surface_tooltip.hex()).unwrap();
    writeln!(out, "ToolTipText={}", text_tooltip.hex()).unwrap();
    writeln!(out, "Text={}", text.hex()).unwrap();
    writeln!(out, "Button={}", surface.hex()).unwrap();
    writeln!(out, "ButtonText={}", text.hex()).unwrap();
    writeln!(out, "BrightText={}", text.hex()).unwrap();
    writeln!(out, "Light={}", bevel.light.hex()).unwrap();
    writeln!(out, "Midlight={}", bevel.midlight.hex()).unwrap();
    writeln!(out, "Dark={}", bevel.dark.hex()).unwrap();
    writeln!(out, "Mid={}", bevel.mid.hex()).unwrap();
    writeln!(out, "Shadow={}", bevel.shadow.hex()).unwrap();
    writeln!(out, "Highlight={}", selection_bg.hex()).unwrap();
    writeln!(out, "HighlightedText={}", selection_fg.hex()).unwrap();
    writeln!(out, "Link={}", text_link.hex()).unwrap();
    writeln!(out, "LinkVisited={}", text_link_visited.hex()).unwrap();
    writeln!(out, "PlaceholderText={}", placeholder.hex()).unwrap();
    writeln!(out, "Accent={}", primary.hex()).unwrap();
    writeln!(out).unwrap();

    writeln!(out, "[Material]").unwrap();
    writeln!(out, "Theme={theme}").unwrap();
    writeln!(out, "Primary={}", primary.hex()).unwrap();
    writeln!(out, "Accent={}", primary.hex()).unwrap();
    writeln!(out, "Foreground={}", text.hex()).unwrap();
    writeln!(out, "Background={}", canvas.hex()).unwrap();
    writeln!(out).unwrap();

    writeln!(out, "[Universal]").unwrap();
    writeln!(out, "Theme={theme}").unwrap();
    writeln!(out, "Accent={}", primary.hex()).unwrap();
    writeln!(out, "Foreground={}", text.hex()).unwrap();
    writeln!(out, "Background={}", canvas.hex()).unwrap();

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ini(text: &str) -> BTreeMap<String, BTreeMap<String, String>> {
        let mut sections: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        let mut current: Option<String> = None;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                continue;
            }
            if let Some(name) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                current = Some(name.to_owned());
                sections.entry(name.to_owned()).or_default();
                continue;
            }
            let (key, value) = trimmed
                .split_once('=')
                .unwrap_or_else(|| panic!("invalid INI line: {line}"));
            let section = current
                .as_ref()
                .unwrap_or_else(|| panic!("key outside section: {line}"));
            sections
                .get_mut(section)
                .unwrap()
                .insert(key.trim().to_owned(), value.trim().to_owned());
        }
        sections
    }

    fn base_dark() -> BTreeMap<String, String> {
        let entries = [
            ("primary", "#60CBED"),
            ("accent", "#60CBED"),
            ("secondary", "#79D8C2"),
            ("tertiary", "#ACB8F4"),
            ("danger", "#F27E84"),
            ("warning", "#EDBE6A"),
            ("success", "#83D6A5"),
            ("canvas", "#0F1D24"),
            ("panel-surface", "#0F1D24"),
            ("surface-raised", "#17252C"),
            ("surface", "#213038"),
            ("text", "#E3ECEF"),
            ("text-secondary", "#A5B8C1"),
            ("text-placeholder", "#A5B8C1"),
            ("text-disabled", "#84969f"),
            ("border", "#293c45"),
            ("border-strong", "#49616D"),
            ("surface-hover", "#334148"),
            ("surface-pressed", "#1d2a31"),
            ("surface-selected", "#1c3944"),
            ("selection-inactive", "#1c3944"),
            ("surface-menu", "#17252C"),
            ("surface-tooltip", "#17252C"),
            ("text-tooltip", "#E3ECEF"),
            ("surface-sunken", "#0c171d"),
            ("surface-input-hover", "#18272e"),
            ("surface-tint", "#172e38"),
            ("text-accent", "#60CBED"),
            ("accent-hover", "#73d1ef"),
            ("accent-pressed", "#54b3d1"),
            ("on-accent", "#111317"),
            ("control-muted", "#213038"),
            ("nav-surface", "#17252C"),
            ("window-border-color", "#007A9C"),
            ("edge-control", "#263841"),
            ("edge-panel", "#354953"),
            ("shell-panel-surface", "#0F1D24"),
            ("shell-card-surface", "#1c2a32"),
            ("shell-header-surface", "#17252C"),
            ("on-primary", "#111317"),
            ("primary-surface", "#203943"),
            ("primary-hover", "#73d1ef"),
            ("primary-pressed", "#4fa6c2"),
            ("on-secondary", "#111317"),
            ("secondary-surface", "#233a3e"),
            ("secondary-hover", "#89ddc9"),
            ("secondary-pressed", "#63b19f"),
            ("on-tertiary", "#111317"),
            ("tertiary-surface", "#293744"),
            ("tertiary-hover", "#b6c1f5"),
            ("tertiary-pressed", "#8d97c8"),
            ("on-danger", "#111317"),
            ("danger-surface", "#313037"),
            ("danger-hover", "#f48d93"),
            ("danger-pressed", "#c6676c"),
            ("on-warning", "#111317"),
            ("warning-surface", "#313733"),
            ("warning-hover", "#efc67c"),
            ("warning-pressed", "#c29c57"),
            ("on-success", "#111317"),
            ("success-surface", "#243a3b"),
            ("success-hover", "#92dbb0"),
            ("success-pressed", "#6baf87"),
            // Derived keys supplied by parent theme builder.
            ("text-link", "#60CBED"),
            ("text-link-visited", "#ACB8F4"),
            ("selection-background", "#60CBED"),
            ("selection-foreground", "#111317"),
            ("surface-disabled", "#1b282f"),
            ("text-selected", "#E3ECEF"),
            ("selection-inactive-text", "#E3ECEF"),
            ("focus-ring", "#60CBED"),
            ("surface-alternate", "#1b2a31"),
        ];
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    }

    fn base_light() -> BTreeMap<String, String> {
        let entries = [
            ("primary", "#007A9C"),
            ("accent", "#007A9C"),
            ("secondary", "#087865"),
            ("tertiary", "#515DA0"),
            ("danger", "#B3303B"),
            ("warning", "#8A5A00"),
            ("success", "#246A42"),
            ("canvas", "#F3F7F8"),
            ("panel-surface", "#F3F7F8"),
            ("surface-raised", "#FFFFFF"),
            ("surface", "#DFE9ED"),
            ("text", "#152B34"),
            ("text-secondary", "#435E69"),
            ("text-placeholder", "#435E69"),
            ("text-disabled", "#6a818a"),
            ("border", "#c9d4d9"),
            ("border-strong", "#95AAB4"),
            ("surface-hover", "#cdd6da"),
            ("surface-pressed", "#c2cbce"),
            ("surface-selected", "#bedce4"),
            ("selection-inactive", "#bedce4"),
            ("surface-menu", "#FFFFFF"),
            ("surface-tooltip", "#FFFFFF"),
            ("text-tooltip", "#152B34"),
            ("surface-sunken", "#f5f9f9"),
            ("surface-input-hover", "#e9f0f3"),
            ("surface-tint", "#e0edf1"),
            ("text-accent", "#007A9C"),
            ("accent-hover", "#006b89"),
            ("accent-pressed", "#006b89"),
            ("on-accent", "#FFFFFF"),
            ("control-muted", "#DFE9ED"),
            ("nav-surface", "#FFFFFF"),
            ("window-border-color", "#007A9C"),
            ("edge-control", "#cdd8dd"),
            ("edge-panel", "#b6c5cc"),
            ("shell-panel-surface", "#F3F7F8"),
            ("shell-card-surface", "#e5edf0"),
            ("shell-header-surface", "#FFFFFF"),
            ("on-primary", "#FFFFFF"),
            ("primary-surface", "#e0eff3"),
            ("primary-hover", "#006b89"),
            ("primary-pressed", "#006480"),
            ("on-secondary", "#FFFFFF"),
            ("secondary-surface", "#e1efed"),
            ("secondary-hover", "#076a59"),
            ("secondary-pressed", "#076253"),
            ("on-tertiary", "#FFFFFF"),
            ("tertiary-surface", "#eaecf4"),
            ("tertiary-hover", "#47528d"),
            ("tertiary-pressed", "#424c83"),
            ("on-danger", "#FFFFFF"),
            ("danger-surface", "#f6e6e7"),
            ("danger-hover", "#9e2a34"),
            ("danger-pressed", "#932730"),
            ("on-warning", "#FFFFFF"),
            ("warning-surface", "#f1ebe0"),
            ("warning-hover", "#794f00"),
            ("warning-pressed", "#714a00"),
            ("on-success", "#FFFFFF"),
            ("success-surface", "#e5ede8"),
            ("success-hover", "#205d3a"),
            ("success-pressed", "#1e5736"),
            // Derived keys supplied by parent theme builder.
            ("text-link", "#006784"),
            ("text-link-visited", "#515DA0"),
            ("selection-background", "#007A9C"),
            ("selection-foreground", "#FFFFFF"),
            ("surface-disabled", "#e8eff2"),
            ("text-selected", "#152B34"),
            ("selection-inactive-text", "#152B34"),
            ("focus-ring", "#007A9C"),
            ("surface-alternate", "#eef4f6"),
        ];
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    }

    fn is_argb(s: &str) -> bool {
        s.len() == 9 && s.starts_with("#ff") && s[3..].bytes().all(|b| b.is_ascii_hexdigit())
    }

    fn is_hex(s: &str) -> bool {
        s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
    }

    fn is_csv_rgb(s: &str) -> bool {
        let mut parts = s.split(',');
        let valid = (0..3).all(|_| parts.next().and_then(|v| v.parse::<u8>().ok()).is_some());
        valid && parts.next().is_none()
    }

    #[test]
    fn qt5ct_and_qt6ct_role_counts_and_groups() {
        let dark = base_dark();
        for (major, expected_len) in [(5, 21), (6, 22)] {
            let ini = parse_ini(&render(&dark, major));
            let scheme = ini.get("ColorScheme").expect("ColorScheme section");
            for key in ["active_colors", "disabled_colors", "inactive_colors"] {
                let list: Vec<&str> = scheme
                    .get(key)
                    .unwrap_or_else(|| panic!("missing {key}"))
                    .split(", ")
                    .collect();
                assert_eq!(list.len(), expected_len, "major {major} {key}");
                assert!(list.iter().all(|c| is_argb(c)), "non-ARGB in {key}");
            }

            let active: Vec<&str> = scheme["active_colors"].split(", ").collect();
            let disabled: Vec<&str> = scheme["disabled_colors"].split(", ").collect();
            let inactive: Vec<&str> = scheme["inactive_colors"].split(", ").collect();

            // Key QPalette::ColorRole indices.
            assert_eq!(active[0], "#ffe3ecef"); // WindowText
            assert_eq!(active[1], "#ff213038"); // Button
            assert_eq!(active[9], "#ff17252c"); // Base
            assert_eq!(active[10], "#ff0f1d24"); // Window
            assert_eq!(active[12], "#ff60cbed"); // Highlight
            assert_eq!(active[13], "#ff111317"); // HighlightedText
            assert_eq!(active[14], "#ff60cbed"); // Link
            assert_eq!(active[15], "#ffacb8f4"); // LinkVisited
            assert_eq!(active[16], "#ff1b2a31"); // AlternateBase
            assert_eq!(active[18], "#ff17252c"); // ToolTipBase
            assert_eq!(active[19], "#ffe3ecef"); // ToolTipText
            assert_eq!(active[20], "#ffa5b8c1"); // PlaceholderText

            assert_eq!(inactive[0], "#ffa5b8c1");
            assert_eq!(inactive[12], "#ff1c3944");
            assert_eq!(inactive[13], "#ffe3ecef");

            assert_eq!(disabled[0], "#ff84969f");
            assert_eq!(disabled[1], "#ff1b282f");
            assert_eq!(disabled[9], "#ff1b282f");
            assert_eq!(disabled[12], "#ff1b282f");
            assert_eq!(disabled[13], "#ff84969f");

            if major >= 6 {
                assert_eq!(active[21], "#ff60cbed"); // Accent
                assert_eq!(disabled[21], "#ff49616d");
                assert_ne!(inactive[21], active[21]);
            }
        }
    }

    #[test]
    fn bevel_luminance_is_monotonic_for_dark_and_light() {
        for palette in [base_dark(), base_light()] {
            let b = bevel(color(&palette, "surface"));
            let btn = color(&palette, "surface");
            assert!(b.light.luminance() > b.midlight.luminance());
            assert!(b.midlight.luminance() > btn.luminance());
            assert!(btn.luminance() > b.mid.luminance());
            assert!(b.mid.luminance() > b.dark.luminance());
            assert!(b.dark.luminance() > b.shadow.luminance());
        }
    }

    #[test]
    fn kde_colors_include_all_kirigami_sets_and_roles() {
        let dark = base_dark();
        let ini = parse_ini(&kde(&dark));

        for section in [
            "ColorEffects:Disabled",
            "ColorEffects:Inactive",
            "Colors:Button",
            "Colors:Complementary",
            "Colors:Header",
            "Colors:Header][Inactive",
            "Colors:Selection",
            "Colors:Tooltip",
            "Colors:View",
            "Colors:Window",
            "General",
            "KDE",
            "WM",
        ] {
            assert!(ini.contains_key(section), "missing [{section}]");
        }

        let roles = [
            "BackgroundAlternate",
            "BackgroundNormal",
            "DecorationFocus",
            "DecorationHover",
            "ForegroundActive",
            "ForegroundInactive",
            "ForegroundLink",
            "ForegroundNegative",
            "ForegroundNeutral",
            "ForegroundNormal",
            "ForegroundPositive",
            "ForegroundVisited",
        ];
        for section in [
            "Colors:Button",
            "Colors:Complementary",
            "Colors:Header",
            "Colors:Header][Inactive",
            "Colors:Selection",
            "Colors:Tooltip",
            "Colors:View",
            "Colors:Window",
        ] {
            let table = &ini[section];
            for role in roles {
                let value = table
                    .get(role)
                    .unwrap_or_else(|| panic!("missing {role} in [{section}]"));
                assert!(
                    is_csv_rgb(value),
                    "invalid RGB '{value}' in [{section}] {role}"
                );
            }
        }

        assert_eq!(ini["ColorEffects:Disabled"]["Enable"], "true");
        assert_eq!(ini["ColorEffects:Inactive"]["ChangeSelectionColor"], "true");
        assert_eq!(ini["Colors:Window"]["BackgroundNormal"], "15,29,36");
        assert_eq!(ini["Colors:View"]["BackgroundAlternate"], "27,42,49");
        assert_eq!(
            ini["Colors:Header][Inactive"]["ForegroundNormal"],
            "165,184,193"
        );
        assert_eq!(ini["Colors:Selection"]["BackgroundNormal"], "96,203,237");
        assert_eq!(ini["Colors:Selection"]["ForegroundNormal"], "17,19,23");
        // Low-contrast semantic colors on saturated selection fall back to selection-foreground.
        assert_eq!(ini["Colors:Selection"]["ForegroundLink"], "17,19,23");
        assert_eq!(ini["Colors:Selection"]["ForegroundNegative"], "17,19,23");
        assert_eq!(ini["General"]["ColorScheme"], "Knave");
        assert_eq!(ini["WM"]["frame"], "0,122,156");
    }

    #[test]
    fn quick_controls_conf_tracks_dark_and_light() {
        let dark = parse_ini(&quick(&base_dark()));
        assert!(!dark.contains_key("Controls"));
        assert_eq!(dark["Material"]["Theme"], "Dark");
        assert_eq!(dark["Universal"]["Theme"], "Dark");
        assert_eq!(dark["Fusion\\Palette"]["Window"], "#0f1d24");
        assert_eq!(dark["Fusion\\Palette"]["Accent"], "#60cbed");
        assert_eq!(dark["Fusion\\Palette"]["LinkVisited"], "#acb8f4");
        assert_eq!(dark["Fusion\\Palette"]["AlternateBase"], "#1b2a31");
        assert_eq!(dark["Fusion\\Palette"]["PlaceholderText"], "#a5b8c1");
        assert!(dark["Fusion\\Palette"].values().all(|v| is_hex(v)));

        let light = parse_ini(&quick(&base_light()));
        assert_eq!(light["Material"]["Theme"], "Light");
        assert_eq!(light["Universal"]["Theme"], "Light");
        assert_eq!(light["Fusion\\Palette"]["Window"], "#f3f7f8");
        assert_eq!(light["Fusion\\Palette"]["WindowText"], "#152b34");
        assert_eq!(light["Material"]["Primary"], "#007a9c");
        assert_eq!(light["Material"]["Accent"], "#007a9c");
        assert_eq!(light["Universal"]["Accent"], "#007a9c");
        assert!(light["Fusion\\Palette"].values().all(|v| is_hex(v)));
    }

    #[test]
    fn selection_foreground_keeps_high_contrast_semantic_colors() {
        let mut dark = base_dark();
        dark.insert("selection-background".to_owned(), "#1c3944".to_owned());
        dark.insert("selection-foreground".to_owned(), "#E3ECEF".to_owned());
        let ini = parse_ini(&kde(&dark));
        // Primary cyan stays readable on dark teal surface-selected.
        assert_eq!(ini["Colors:Selection"]["ForegroundLink"], "96,203,237");
        assert_eq!(ini["Colors:Selection"]["ForegroundNormal"], "227,236,239");
    }

    #[test]
    #[should_panic(expected = "missing or invalid opaque palette color")]
    fn missing_required_key_panics_with_key_name() {
        let mut dark = base_dark();
        dark.remove("canvas");
        let _ = render(&dark, 6);
    }

    #[test]
    fn light_theme_renders_valid_qt_and_kde() {
        let light = base_light();
        let qt6 = parse_ini(&render(&light, 6));
        let active: Vec<&str> = qt6["ColorScheme"]["active_colors"].split(", ").collect();
        assert_eq!(active.len(), 22);
        assert_eq!(active[10], "#fff3f7f8");
        assert_eq!(active[12], "#ff007a9c");
        assert_eq!(active[13], "#ffffffff");
        assert_eq!(active[21], "#ff007a9c");

        let kde_ini = parse_ini(&kde(&light));
        assert_eq!(kde_ini["Colors:Window"]["BackgroundNormal"], "243,247,248");
        assert_eq!(kde_ini["Colors:Window"]["ForegroundNormal"], "21,43,52");
        assert_eq!(kde_ini["Colors:Selection"]["BackgroundNormal"], "0,122,156");
        assert_eq!(
            kde_ini["Colors:Selection"]["ForegroundNormal"],
            "255,255,255"
        );
    }
}
