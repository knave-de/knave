use std::{collections::BTreeMap, fmt::Write};

use super::PALETTE_KEYS;

fn color<'a>(p: &'a BTreeMap<String, String>, key: &str) -> &'a str {
    let value = p
        .get(key)
        .unwrap_or_else(|| panic!("missing opaque palette color '{key}'"));
    let hex = value.strip_prefix('#').unwrap_or(value);
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        panic!("palette color '{key}' is not opaque #rrggbb: '{value}'");
    }
    value
}

fn rule(out: &mut String, selectors: &str, declarations: &[&str]) {
    out.push_str(selectors);
    out.push_str(" {\n");
    for declaration in declarations {
        out.push_str("  ");
        out.push_str(declaration);
        out.push('\n');
    }
    out.push_str("}\n\n");
}

fn sidebar_rows(gtk4: bool) -> String {
    if gtk4 {
        [
            ".sidebar row",
            "list.sidebar row",
            "list.navigation-sidebar row",
            ".navigation-sidebar row",
            "placessidebar row",
            "stacksidebar row",
            "sidebar row",
        ]
        .join(",\n")
    } else {
        [
            ".sidebar row",
            "list.sidebar row",
            "placessidebar row",
            "stacksidebar row",
            "sidebar row",
        ]
        .join(",\n")
    }
}

fn sidebar_row_states(rows: &str, suffix: &str) -> String {
    rows.lines()
        .filter(|line| !line.is_empty())
        .map(|line| format!("{}{suffix}", line.trim_end_matches(',')))
        .collect::<Vec<_>>()
        .join(",\n")
}

/// Render a standalone named GTK 3 or GTK 4 theme stylesheet from a resolved
/// opaque Knave palette. `major` 3 selects GTK 3-specific outline support;
/// later majors use the GTK 4 widget model.
pub(super) fn render(p: &BTreeMap<String, String>, major: u8) -> String {
    let gtk4 = major >= 4;
    let rows = sidebar_rows(gtk4);
    let rows_hover = sidebar_row_states(&rows, ":hover");
    let rows_active = sidebar_row_states(&rows, ":active");
    let rows_selected = sidebar_row_states(&rows, ":selected");
    let rows_selected_hover = sidebar_row_states(&rows, ":selected:hover");
    let rows_disabled = sidebar_row_states(&rows, ":disabled");
    let rows_focus = sidebar_row_states(&rows, ":focus");
    let rows_focus_visible = sidebar_row_states(&rows, ":focus-visible");
    let rows_selected_focus = sidebar_row_states(&rows, ":selected:focus");
    let rows_selected_focus_visible = sidebar_row_states(&rows, ":selected:focus-visible");

    let mut out = String::with_capacity(16 * 1024);
    writeln!(
        out,
        "/* Knave GTK {} theme — generated from the active Knave palette. */",
        if gtk4 { 4 } else { 3 }
    )
    .unwrap();

    for key in PALETTE_KEYS {
        writeln!(
            out,
            "@define-color knave_{} {};",
            key.replace('-', "_"),
            color(p, key)
        )
        .unwrap();
    }
    out.push('\n');

    let standard_colors = [
        ("accent_color", "knave_accent"),
        ("accent_bg_color", "knave_accent"),
        ("accent_fg_color", "knave_on_accent"),
        ("destructive_color", "knave_danger"),
        ("destructive_bg_color", "knave_danger"),
        ("destructive_fg_color", "knave_on_danger"),
        ("error_color", "knave_danger"),
        ("error_bg_color", "knave_danger"),
        ("error_fg_color", "knave_on_danger"),
        ("warning_color", "knave_warning"),
        ("warning_bg_color", "knave_warning"),
        ("warning_fg_color", "knave_on_warning"),
        ("success_color", "knave_success"),
        ("success_bg_color", "knave_success"),
        ("success_fg_color", "knave_on_success"),
        ("info_color", "knave_primary"),
        ("info_bg_color", "knave_primary_surface"),
        ("info_fg_color", "knave_text"),
        ("link_color", "knave_text_link"),
        ("link_visited_color", "knave_text_link_visited"),
        ("theme_fg_color", "knave_text"),
        ("theme_text_color", "knave_text"),
        ("theme_bg_color", "knave_canvas"),
        ("theme_base_color", "knave_surface_raised"),
        ("theme_selected_bg_color", "knave_selection_background"),
        ("theme_selected_fg_color", "knave_selection_foreground"),
        ("theme_unfocused_fg_color", "knave_text_secondary"),
        ("theme_unfocused_text_color", "knave_text_secondary"),
        ("theme_unfocused_bg_color", "knave_canvas"),
        ("theme_unfocused_base_color", "knave_surface"),
        (
            "theme_unfocused_selected_bg_color",
            "knave_surface_selected",
        ),
        ("theme_unfocused_selected_fg_color", "knave_text_selected"),
        ("insensitive_fg_color", "knave_text_disabled"),
        ("insensitive_bg_color", "knave_surface_disabled"),
        ("insensitive_base_color", "knave_surface_disabled"),
        ("borders", "knave_border"),
        ("unfocused_borders", "knave_border"),
        ("window_bg_color", "knave_canvas"),
        ("window_fg_color", "knave_text"),
        ("view_bg_color", "knave_surface_view"),
        ("view_fg_color", "knave_text"),
        ("headerbar_bg_color", "knave_surface_headerbar"),
        ("headerbar_fg_color", "knave_text_headerbar"),
        ("headerbar_border_color", "knave_border"),
        ("headerbar_backdrop_color", "knave_canvas"),
        ("headerbar_shade_color", "knave_border"),
        ("card_bg_color", "knave_surface_card"),
        ("card_fg_color", "knave_text"),
        ("dialog_bg_color", "knave_surface_dialog"),
        ("dialog_fg_color", "knave_text"),
        ("popover_bg_color", "knave_surface_popover"),
        ("popover_fg_color", "knave_text"),
        ("sidebar_bg_color", "knave_nav_surface"),
        ("sidebar_fg_color", "knave_text"),
        ("sidebar_backdrop_color", "knave_canvas"),
        ("sidebar_shade_color", "knave_border"),
        ("tooltip_bg_color", "knave_surface_tooltip"),
        ("tooltip_fg_color", "knave_text_tooltip"),
        ("scrollbar_outline_color", "knave_border"),
        ("shade_color", "knave_border"),
    ];
    for (name, alias) in standard_colors {
        writeln!(out, "@define-color {name} @{alias};").unwrap();
    }
    out.push('\n');

    if gtk4 {
        rule(&mut out, "*", &["outline-offset: -2px;"]);
    } else {
        rule(
            &mut out,
            "*",
            &["-gtk-outline-radius: 3px;", "-gtk-icon-shadow: none;"],
        );
    }

    rule(
        &mut out,
        "window,\n.background",
        &["background-color: @knave_canvas;", "color: @knave_text;"],
    );
    rule(
        &mut out,
        "window:backdrop,\n.background:backdrop",
        &[
            "background-color: @knave_canvas;",
            "color: @knave_text_secondary;",
        ],
    );

    rule(
        &mut out,
        "label",
        &["color: inherit;", "caret-color: @knave_accent;"],
    );
    rule(
        &mut out,
        "label:disabled,\nlabel:disabled *",
        &["color: @knave_text_disabled;"],
    );
    rule(
        &mut out,
        "label.dim-label,\n.dim-label,\n.subtitle,\n.caption",
        &["color: @knave_text_secondary;"],
    );
    rule(
        &mut out,
        "label.warning,\n.warning",
        &["color: @knave_warning;"],
    );
    rule(
        &mut out,
        "label.error,\n.error,\n.danger",
        &["color: @knave_danger;"],
    );
    rule(
        &mut out,
        "label.success,\n.success",
        &["color: @knave_success;"],
    );
    rule(&mut out, "label.info,\n.info", &["color: @knave_primary;"]);

    rule(
        &mut out,
        "*:link,\nlink,\nlabel link,\nbutton.link",
        &["color: @knave_text_link;", "background-image: none;"],
    );
    rule(
        &mut out,
        "*:visited,\nlink:visited,\nlabel link:visited,\nbutton.link:visited",
        &["color: @knave_text_link_visited;"],
    );
    rule(
        &mut out,
        "*:link:hover,\nlink:hover,\nlabel link:hover,\nbutton.link:hover",
        &["color: @knave_accent_hover;"],
    );
    rule(
        &mut out,
        "*:link:active,\nlink:active,\nlabel link:active,\nbutton.link:active",
        &["color: @knave_accent_pressed;"],
    );

    rule(
        &mut out,
        "selection,\ntext selection",
        &[
            "background-color: @knave_selection_background;",
            "color: @knave_selection_foreground;",
        ],
    );
    rule(
        &mut out,
        "selection:backdrop,\ntext selection:backdrop",
        &[
            "background-color: @knave_surface_selected;",
            "color: @knave_text_selected;",
        ],
    );

    rule(
        &mut out,
        "button",
        &[
            "color: @knave_text;",
            "background-color: @knave_surface;",
            "background-image: none;",
            "border: 1px solid @knave_edge_control;",
            "border-radius: 3px;",
            "padding: 4px 12px;",
            "min-height: 24px;",
            "min-width: 16px;",
            "box-shadow: none;",
            "text-shadow: none;",
            "outline-color: transparent;",
            "outline-style: solid;",
            "outline-width: 0;",
        ],
    );
    rule(
        &mut out,
        "button:hover",
        &[
            "color: @knave_text;",
            "background-color: @knave_surface_hover;",
        ],
    );
    rule(
        &mut out,
        "button:active",
        &["background-color: @knave_surface_pressed;"],
    );
    rule(
        &mut out,
        "button:checked",
        &[
            "color: @knave_text_selected;",
            "background-color: @knave_surface_selected;",
        ],
    );
    rule(
        &mut out,
        "button:checked:hover",
        &[
            "color: @knave_text_selected;",
            "background-color: @knave_surface_selected;",
        ],
    );
    rule(
        &mut out,
        "button:focus,\nbutton:focus-visible",
        &[
            "outline-color: @knave_focus_ring;",
            "outline-style: solid;",
            "outline-width: 2px;",
            "outline-offset: -2px;",
        ],
    );
    rule(
        &mut out,
        "button.flat,\nbutton.ghost",
        &[
            "color: @knave_text_secondary;",
            "background-color: transparent;",
            "border-color: transparent;",
            "box-shadow: none;",
        ],
    );
    rule(
        &mut out,
        "headerbar button, headerbar button.flat, toolbar button, toolbar button.flat, actionbar button, searchbar button",
        &[
            "background-color: @knave_surface;",
            "border: 1px solid @knave_border_strong;",
            "box-shadow: 0 1px 2px alpha(black, 0.15);",
            "padding: 3px 8px;",
            "margin: 4px 2px;",
            "color: @knave_text;",
        ],
    );
    rule(
        &mut out,
        "headerbar button:checked, toolbar button:checked",
        &[
            "background-color: @knave_surface_selected;",
            "border-color: @knave_accent;",
        ],
    );
    rule(
        &mut out,
        "button.flat:hover,\nbutton.ghost:hover,\ntoolbar button:hover,\nheaderbar button:hover,\nactionbar button:hover,\nsearchbar button:hover",
        &[
            "color: @knave_text;",
            "background-color: @knave_surface_hover;",
        ],
    );
    rule(
        &mut out,
        "button.flat:active,\nbutton.ghost:active,\ntoolbar button:active,\nheaderbar button:active,\nactionbar button:active,\nsearchbar button:active",
        &["background-color: @knave_surface_pressed;"],
    );
    rule(
        &mut out,
        "button.secondary",
        &[
            "color: @knave_text;",
            "background-color: @knave_surface;",
            "border-color: @knave_edge_control;",
        ],
    );
    rule(
        &mut out,
        "button.secondary:hover",
        &["background-color: @knave_surface_hover;"],
    );
    rule(
        &mut out,
        "button.secondary:active",
        &["background-color: @knave_surface_pressed;"],
    );
    rule(
        &mut out,
        "button.primary,\nbutton.suggested-action",
        &[
            "color: @knave_on_accent;",
            "background-color: @knave_accent;",
            "border-color: transparent;",
        ],
    );
    rule(
        &mut out,
        "button.primary:hover,\nbutton.suggested-action:hover",
        &[
            "color: @knave_on_accent;",
            "background-color: @knave_accent_hover;",
        ],
    );
    rule(
        &mut out,
        "button.primary:active,\nbutton.suggested-action:active",
        &[
            "color: @knave_on_accent;",
            "background-color: @knave_accent_pressed;",
        ],
    );
    rule(
        &mut out,
        "button.destructive,\nbutton.destructive-action",
        &[
            "color: @knave_on_danger;",
            "background-color: @knave_danger;",
            "border-color: transparent;",
        ],
    );
    rule(
        &mut out,
        "button.destructive:hover,\nbutton.destructive-action:hover",
        &[
            "color: @knave_on_danger;",
            "background-color: @knave_danger_hover;",
        ],
    );
    rule(
        &mut out,
        "button.destructive:active,\nbutton.destructive-action:active",
        &[
            "color: @knave_on_danger;",
            "background-color: @knave_danger_pressed;",
        ],
    );
    rule(
        &mut out,
        "button:disabled,\nbutton.flat:disabled,\nbutton.ghost:disabled,\nbutton.secondary:disabled,\nbutton.primary:disabled,\nbutton.suggested-action:disabled,\nbutton.destructive:disabled,\nbutton.destructive-action:disabled",
        &[
            "color: @knave_text_disabled;",
            "background-color: @knave_surface_disabled;",
            "border-color: @knave_border;",
            "box-shadow: none;",
        ],
    );

    rule(
        &mut out,
        "entry,\nspinbutton,\ntextview,\ntextview.view,\ntextview text",
        &[
            "color: @knave_text;",
            "background-color: @knave_surface_sunken;",
            "background-image: none;",
            "border: 1px solid @knave_edge_control;",
            "border-radius: 3px;",
            "box-shadow: none;",
            "outline-color: transparent;",
            "outline-style: solid;",
            "outline-width: 0;",
            "caret-color: @knave_accent;",
        ],
    );
    rule(
        &mut out,
        "entry:hover,\nspinbutton:hover",
        &["background-color: @knave_surface_input_hover;"],
    );
    rule(
        &mut out,
        "entry:focus,\nentry:focus-visible,\nspinbutton:focus,\nspinbutton:focus-visible,\ntextview text:focus",
        &[
            "border-color: @knave_focus_ring;",
            "outline-color: @knave_focus_ring;",
            "outline-style: solid;",
            "outline-width: 2px;",
            "outline-offset: -2px;",
        ],
    );
    rule(
        &mut out,
        "entry:disabled,\nspinbutton:disabled,\ntextview:disabled,\ntextview text:disabled",
        &[
            "color: @knave_text_disabled;",
            "background-color: @knave_control_muted;",
            "border-color: @knave_border;",
        ],
    );
    rule(
        &mut out,
        "button:disabled, button:disabled label, entry:disabled, entry:disabled text, entry:disabled placeholder",
        &["opacity: 1;"],
    );
    rule(
        &mut out,
        "placeholder,\nentry placeholder,\nentry > text > placeholder",
        &["color: @knave_text_placeholder;"],
    );
    rule(
        &mut out,
        "entry:disabled placeholder, entry:disabled > text > placeholder",
        &["color: @knave_text_disabled;"],
    );
    rule(
        &mut out,
        "entry.error",
        &[
            "color: @knave_text;",
            "background-color: @knave_danger_surface;",
            "border-color: @knave_danger;",
        ],
    );
    rule(
        &mut out,
        "entry.warning",
        &[
            "color: @knave_text;",
            "background-color: @knave_warning_surface;",
            "border-color: @knave_warning;",
        ],
    );
    rule(
        &mut out,
        "entry.success",
        &[
            "color: @knave_text;",
            "background-color: @knave_success_surface;",
            "border-color: @knave_success;",
        ],
    );

    rule(
        &mut out,
        "checkbutton,\nradiobutton",
        &["color: @knave_text;", "background-color: transparent;"],
    );
    rule(
        &mut out,
        "checkbutton check,\ncheckbutton radio,\ncheck,\nradio",
        &[
            "color: @knave_on_accent;",
            "background-color: @knave_surface_sunken;",
            "background-image: none;",
            "border: 1px solid @knave_border_strong;",
            "border-radius: 4px;",
            "min-width: 14px;",
            "min-height: 14px;",
            "box-shadow: none;",
        ],
    );
    rule(
        &mut out,
        "checkbutton radio,\nradio",
        &["border-radius: 100%;"],
    );
    rule(
        &mut out,
        "checkbutton check:hover,\ncheckbutton radio:hover,\ncheck:hover,\nradio:hover",
        &["border-color: @knave_accent;"],
    );
    rule(
        &mut out,
        "checkbutton check:checked,\ncheckbutton radio:checked,\ncheck:checked,\nradio:checked",
        &[
            "color: @knave_on_accent;",
            "background-color: @knave_accent;",
            "border-color: @knave_accent;",
        ],
    );
    // Named themes replace the toolkit defaults, including indicator artwork.
    rule(
        &mut out,
        "check:checked",
        &[r#"-gtk-icon-source: -gtk-icontheme("object-select-symbolic");"#],
    );
    rule(
        &mut out,
        "radio:checked",
        &[
            "-gtk-icon-source: none;",
            "box-shadow: inset 0 0 0 4px @knave_accent;",
            "background-color: @knave_on_accent;",
        ],
    );
    rule(
        &mut out,
        "check:indeterminate, radio:indeterminate",
        &[
            r#"-gtk-icon-source: -gtk-icontheme("list-remove-symbolic");"#,
            "color: @knave_text;",
        ],
    );
    rule(&mut out, "check, radio", &["margin: 0 5px;"]);
    rule(
        &mut out,
        "modelbutton accelerator, menuitem accelerator",
        &["margin: 0 8px;", "color: @knave_text_secondary;"],
    );
    rule(
        &mut out,
        "combobox arrow, dropdown arrow, menubutton arrow.down",
        &[
            r#"-gtk-icon-source: -gtk-icontheme("pan-down-symbolic");"#,
            "min-width: 16px;",
            "min-height: 16px;",
            "margin: 0 4px;",
        ],
    );
    rule(&mut out, "entry", &["padding: 0 8px;", "min-height: 30px;"]);
    rule(
        &mut out,
        "checkbutton check:disabled,\ncheckbutton radio:disabled,\ncheck:disabled,\nradio:disabled",
        &[
            "color: @knave_text_disabled;",
            "background-color: @knave_surface_disabled;",
            "border-color: @knave_border;",
        ],
    );

    rule(
        &mut out,
        "switch",
        &[
            "background-color: @knave_control_muted;",
            "background-image: none;",
            "border: 1px solid @knave_border_strong;",
            "border-radius: 12px;",
            "color: @knave_text;",
            "box-shadow: none;",
        ],
    );
    rule(&mut out, "switch:hover", &["border-color: @knave_accent;"]);
    rule(
        &mut out,
        "switch:checked",
        &[
            "background-color: @knave_accent;",
            "border-color: @knave_accent;",
            "color: @knave_on_accent;",
        ],
    );
    rule(
        &mut out,
        "switch slider",
        &[
            "background-color: @knave_text_secondary;",
            "background-image: none;",
            "border: 1px solid @knave_border;",
            "border-radius: 100%;",
            "min-width: 20px;",
            "min-height: 20px;",
            "box-shadow: none;",
        ],
    );
    rule(
        &mut out,
        "switch:checked slider",
        &["background-color: @knave_on_accent;"],
    );
    rule(
        &mut out,
        "switch:disabled",
        &[
            "background-color: @knave_surface_disabled;",
            "border-color: @knave_border;",
            "color: @knave_text_disabled;",
        ],
    );
    rule(
        &mut out,
        "switch:disabled slider",
        &[
            "background-color: @knave_surface;",
            "border-color: @knave_border;",
        ],
    );

    rule(
        &mut out,
        "scale",
        &[
            "padding: 10px;",
            "color: @knave_accent;",
            "background-color: transparent;",
        ],
    );
    rule(
        &mut out,
        "scale.horizontal marks indicator",
        &[
            "min-height: 10px;",
            "min-width: 1px;",
            "background-color: @knave_border_strong;",
        ],
    );
    rule(
        &mut out,
        "scale.vertical marks indicator",
        &[
            "min-width: 10px;",
            "min-height: 1px;",
            "background-color: @knave_border_strong;",
        ],
    );
    rule(
        &mut out,
        "expander > title > arrow, expander > title > expander",
        &[
            r#"-gtk-icon-source: -gtk-icontheme("pan-end-symbolic");"#,
            "min-height: 16px;",
            "min-width: 16px;",
        ],
    );
    rule(
        &mut out,
        "expander > title > arrow:checked, expander > title > expander:checked",
        &[r#"-gtk-icon-source: -gtk-icontheme("pan-down-symbolic");"#],
    );
    rule(
        &mut out,
        "scale trough",
        &[
            "background-color: @knave_control_muted;",
            "border: none;",
            "border-radius: 3px;",
            "min-height: 4px;",
            "min-width: 4px;",
            "box-shadow: none;",
        ],
    );
    rule(
        &mut out,
        "scale highlight",
        &["background-color: @knave_accent;", "border-radius: 3px;"],
    );
    rule(
        &mut out,
        "scale slider",
        &[
            // Center the 20px thumb over the 4px track in either orientation.
            "margin: -8px;",
            "background-color: @knave_surface_raised;",
            "background-image: none;",
            "border: 2px solid @knave_accent;",
            "border-radius: 100%;",
            "min-width: 16px;",
            "min-height: 16px;",
            "box-shadow: none;",
        ],
    );
    rule(
        &mut out,
        "scale slider:hover",
        &["border-color: @knave_accent_hover;"],
    );
    rule(
        &mut out,
        "scale:disabled trough",
        &["background-color: @knave_surface_disabled;"],
    );
    rule(
        &mut out,
        "scale:disabled highlight",
        &["background-color: @knave_text_disabled;"],
    );
    rule(
        &mut out,
        "scale:disabled slider",
        &[
            "background-color: @knave_surface_disabled;",
            "border-color: @knave_border_strong;",
        ],
    );

    rule(
        &mut out,
        "progressbar",
        &["color: @knave_accent;", "background-color: transparent;"],
    );
    rule(
        &mut out,
        "progressbar trough",
        &[
            "background-color: @knave_surface;",
            "border: none;",
            "border-radius: 3px;",
            "min-height: 6px;",
            "box-shadow: none;",
        ],
    );
    rule(
        &mut out,
        "progressbar progress",
        &[
            "background: @knave_accent;",
            "border: none;",
            "box-shadow: none;",
            "border-radius: 3px;",
            "min-height: 6px;",
        ],
    );
    rule(
        &mut out,
        "progressbar:disabled trough",
        &["background-color: @knave_surface_disabled;"],
    );
    rule(
        &mut out,
        "progressbar:disabled progress",
        &["background-color: @knave_text_disabled;"],
    );
    rule(
        &mut out,
        "spinner",
        &["color: @knave_accent;", "background-color: transparent;"],
    );
    rule(
        &mut out,
        "spinner:disabled",
        &["color: @knave_text_disabled;"],
    );

    rule(
        &mut out,
        "scrollbar,\nscrollbar trough",
        &["background-color: @knave_canvas;", "border: none;"],
    );
    rule(
        &mut out,
        "scrollbar slider",
        &[
            "background-color: @knave_border_strong;",
            "border: 2px solid @knave_canvas;",
            "border-radius: 4px;",
            "min-width: 6px;",
            "min-height: 6px;",
        ],
    );
    rule(
        &mut out,
        "scrollbar slider:hover",
        &["background-color: @knave_text_secondary;"],
    );
    rule(
        &mut out,
        "scrollbar slider:active",
        &["background-color: @knave_text;"],
    );
    rule(
        &mut out,
        "scrollbar.overlay-indicator slider",
        &["border-color: transparent;"],
    );

    rule(
        &mut out,
        "list,\nlistview,\ngridview,\niconview,\ntreeview,\ntreeview.view,\ncolumnview",
        &[
            "background-color: @knave_surface_raised;",
            "color: @knave_text;",
        ],
    );
    rule(
        &mut out,
        "treeview.view:nth-child(even),\nlist row:nth-child(even),\ncolumnview row:nth-child(even),\ngridview child:nth-child(even)",
        &["background-color: @knave_surface_alternate;"],
    );
    rule(
        &mut out,
        "list row,\ntreeview.view,\ncolumnview row,\ngridview child",
        &[
            "color: @knave_text;",
            "background-color: @knave_surface_raised;",
            "padding: 4px 6px;",
        ],
    );
    rule(
        &mut out,
        "list row:hover,\ntreeview.view:hover,\ncolumnview row:hover,\ngridview child:hover",
        &[
            "color: @knave_text;",
            "background-color: @knave_surface_hover;",
        ],
    );
    rule(
        &mut out,
        "list row:selected,\ntreeview.view:selected,\ncolumnview row:selected,\ngridview child:selected,\ntreeview:selected,\niconview:selected",
        &[
            "color: @knave_text_selected;",
            "background-color: @knave_surface_selected;",
        ],
    );
    rule(
        &mut out,
        "treeview.view header button,\ntreeview header button,\ncolumnview header button",
        &[
            "color: @knave_text_secondary;",
            "background-color: @knave_surface;",
            "border-color: @knave_border;",
            "border-radius: 0;",
            "box-shadow: none;",
        ],
    );
    rule(
        &mut out,
        "treeview.view header button:hover,\ntreeview header button:hover,\ncolumnview header button:hover",
        &["background-color: @knave_surface_hover;"],
    );

    rule(
        &mut out,
        ".sidebar,\nsidebar,\nplacessidebar,\nstacksidebar,\nlist.sidebar,\nlist.navigation-sidebar,\n.navigation-sidebar",
        &[
            "background-color: @knave_nav_surface;",
            "color: @knave_text;",
            "border-color: @knave_border;",
        ],
    );
    rule(
        &mut out,
        ".sidebar,\nsidebar,\nplacessidebar,\nstacksidebar",
        &["border-right: 2px solid @knave_border;"],
    );
    rule(
        &mut out,
        ".sidebar-heading",
        &[
            "color: @knave_text_secondary;",
            "background-color: transparent;",
            "font-size: 12px;",
            "font-weight: 700;",
            "min-height: 24px;",
            "padding: 8px 10px 2px 10px;",
        ],
    );
    rule(
        &mut out,
        &rows,
        &[
            "min-height: 36px;",
            "padding: 0 10px;",
            "margin: 2px 4px;",
            "color: @knave_text;",
            "background-color: @knave_surface;",
            "border: 1px solid transparent;",
            "border-left: 3px solid transparent;",
            "border-radius: 2px;",
            "box-shadow: none;",
            "text-shadow: none;",
            "outline-color: transparent;",
            "outline-style: solid;",
            "outline-width: 0;",
        ],
    );
    rule(
        &mut out,
        &rows_hover,
        &[
            "color: @knave_text;",
            "background-color: @knave_surface_hover;",
        ],
    );
    rule(
        &mut out,
        &rows_active,
        &[
            "color: @knave_text;",
            "background-color: @knave_surface_pressed;",
        ],
    );
    rule(
        &mut out,
        &rows_selected,
        &[
            "color: @knave_text_selected;",
            "background-color: @knave_surface_selected;",
            "border-color: transparent;",
            "border-left: 3px solid @knave_primary;",
            "border-left-color: @knave_primary;",
            "border-radius: 7px;",
        ],
    );
    rule(
        &mut out,
        &rows_selected_hover,
        &[
            "color: @knave_text_selected;",
            "background-color: @knave_surface_selected;",
            "border-left-color: @knave_primary;",
        ],
    );
    rule(
        &mut out,
        &rows_disabled,
        &[
            "color: @knave_text_disabled;",
            "background-color: @knave_surface_disabled;",
            "border-color: @knave_border;",
            "border-left-color: transparent;",
        ],
    );
    rule(
        &mut out,
        &format!("{rows_focus},\n{rows_focus_visible}"),
        &[
            "border-color: @knave_text_secondary;",
            "border-left-color: transparent;",
            "outline-color: transparent;",
            "outline-style: solid;",
            "outline-width: 0;",
            "box-shadow: none;",
        ],
    );
    rule(
        &mut out,
        &format!("{rows_selected_focus},\n{rows_selected_focus_visible}"),
        &[
            "color: @knave_text_selected;",
            "background-color: @knave_surface_selected;",
            "border-color: @knave_text_secondary;",
            "border-left-color: @knave_primary;",
            "outline-color: transparent;",
            "outline-style: solid;",
            "outline-width: 0;",
            "box-shadow: none;",
        ],
    );

    rule(
        &mut out,
        "notebook",
        &[
            "background-color: @knave_canvas;",
            "color: @knave_text;",
            "border: 1px solid @knave_border_strong;",
        ],
    );
    rule(
        &mut out,
        "notebook > header",
        &[
            "background: @knave_surface_raised;",
            "border: none;",
            "box-shadow: none;",
        ],
    );
    rule(
        &mut out,
        "notebook > stack",
        &["background-color: @knave_canvas;"],
    );
    rule(
        &mut out,
        "notebook tab",
        &[
            "color: @knave_text_secondary;",
            "background-color: @knave_nav_surface;",
            "border: 1px solid @knave_edge_control;",
            "border-bottom: 2px solid transparent;",
            "border-radius: 3px 3px 0 0;",
            "padding: 6px 12px;",
            "box-shadow: none;",
        ],
    );
    rule(
        &mut out,
        "notebook tab:hover",
        &[
            "color: @knave_text;",
            "background-color: @knave_surface_hover;",
        ],
    );
    rule(
        &mut out,
        "notebook tab:checked",
        &[
            "color: @knave_accent;",
            "background-color: @knave_canvas;",
            "border-bottom-color: @knave_accent;",
            "box-shadow: inset 0 -1px @knave_accent;",
        ],
    );

    rule(
        &mut out,
        if gtk4 {
            "popover > contents"
        } else {
            "menu, menu.background, popover, popover.background, .context-menu"
        },
        &[
            "background-color: @knave_surface_menu;",
            "color: @knave_text;",
            "border: 1px solid @knave_border_strong;",
            "border-radius: 6px;",
            "padding: 4px;",
            "box-shadow: none;",
        ],
    );
    rule(
        &mut out,
        "menuitem,\nmodelbutton",
        &[
            "color: @knave_text;",
            "background-color: transparent;",
            "border: none;",
            "border-radius: 3px;",
            "padding: 2px 8px;",
            "min-height: 24px;",
            "box-shadow: none;",
            "outline-width: 0;",
        ],
    );
    rule(
        &mut out,
        "menuitem:hover,\nmenuitem:selected,\nmodelbutton:hover,\nmodelbutton:selected",
        &[
            "color: @knave_text_selected;",
            "background-color: @knave_surface_selected;",
        ],
    );
    rule(
        &mut out,
        "menuitem:disabled,\nmodelbutton:disabled",
        &[
            "color: @knave_text_disabled;",
            "background-color: transparent;",
        ],
    );
    rule(
        &mut out,
        "menu separator,\npopover separator,\nseparator",
        &[
            "background-color: @knave_border;",
            "color: @knave_border;",
            "min-height: 1px;",
            "min-width: 1px;",
        ],
    );
    rule(
        &mut out,
        "tooltip,\ntooltip.background",
        &[
            "background-color: @knave_surface_tooltip;",
            "color: @knave_text_tooltip;",
            "border: 1px solid @knave_border_strong;",
            "border-radius: 6px;",
            "padding: 8px;",
            "box-shadow: none;",
        ],
    );
    rule(&mut out, "tooltip label", &["color: @knave_text_tooltip;"]);

    rule(
        &mut out,
        "headerbar, .titlebar, toolbar, actionbar, searchbar, searchbar > revealer > box, searchbar > box",
        &[
            "background: @knave_surface_raised;",
            "color: @knave_text;",
            "border-color: @knave_border;",
            "box-shadow: none;",
        ],
    );
    rule(
        &mut out,
        "headerbar,\n.titlebar",
        &["border-bottom: 1px solid @knave_border;"],
    );
    rule(
        &mut out,
        "headerbar:backdrop,\n.titlebar:backdrop,\ntoolbar:backdrop,\nactionbar:backdrop,\nsearchbar:backdrop",
        &[
            "background-color: @knave_canvas;",
            "color: @knave_text_secondary;",
        ],
    );
    rule(
        &mut out,
        "headerbar .title,\nheaderbar .subtitle",
        &["color: @knave_text;"],
    );
    rule(
        &mut out,
        "headerbar .subtitle",
        &["color: @knave_text_secondary;"],
    );
    rule(
        &mut out,
        "headerbar button.titlebutton, headerbar windowcontrols button",
        &[
            "min-width: 24px;",
            "min-height: 28px;",
            "padding: 0;",
            "margin: 7px -2px;",
            "background: transparent;",
            "border-color: transparent;",
            "box-shadow: none;",
            "border-radius: 5px;",
        ],
    );

    rule(
        &mut out,
        "headerbar button.titlebutton:hover, headerbar windowcontrols button:hover",
        &["background-color: @knave_surface_hover;"],
    );
    rule(
        &mut out,
        "headerbar button.titlebutton:active, headerbar windowcontrols button:active",
        &["background-color: @knave_surface_pressed;"],
    );
    rule(
        &mut out,
        "windowcontrols button image, headerbar button.titlebutton image",
        &["background: none;", "box-shadow: none;", "padding: 0;"],
    );
    rule(
        &mut out,
        "dialog,\nmessagedialog,\nwindow.dialog,\nwindow.messagedialog",
        &[
            "background-color: @knave_surface_menu;",
            "color: @knave_text;",
            "border: 1px solid @knave_border_strong;",
            "border-radius: 8px;",
            "box-shadow: none;",
        ],
    );
    rule(
        &mut out,
        "card,\n.card",
        &[
            "background-color: @knave_surface_raised;",
            "color: @knave_text;",
            "border: 1px solid @knave_border;",
            "border-radius: 8px;",
            "padding: 12px;",
            "box-shadow: none;",
        ],
    );

    rule(
        &mut out,
        "infobar",
        &[
            "background-color: @knave_surface_raised;",
            "color: @knave_text;",
            "border: 1px solid @knave_border;",
            "border-radius: 3px;",
        ],
    );
    rule(
        &mut out,
        "infobar.info",
        &[
            "background-color: @knave_primary_surface;",
            "color: @knave_text;",
            "border-color: @knave_primary;",
        ],
    );
    rule(
        &mut out,
        "infobar.warning",
        &[
            "background-color: @knave_warning_surface;",
            "color: @knave_warning;",
            "border-color: @knave_warning;",
        ],
    );
    rule(
        &mut out,
        "infobar.error",
        &[
            "background-color: @knave_danger_surface;",
            "color: @knave_danger;",
            "border-color: @knave_danger;",
        ],
    );
    rule(
        &mut out,
        "infobar.success",
        &[
            "background-color: @knave_success_surface;",
            "color: @knave_success;",
            "border-color: @knave_success;",
        ],
    );

    rule(
        &mut out,
        "frame > border",
        &["border: 1px solid @knave_border;", "border-radius: 3px;"],
    );

    if gtk4 {
        rule(
            &mut out,
            "popover, popover.background",
            &[
                "background: transparent;",
                "border: none;",
                "box-shadow: none;",
                "padding: 0;",
            ],
        );
        rule(
            &mut out,
            "popover arrow",
            &[
                "background: @knave_surface_menu;",
                "border-color: @knave_border_strong;",
            ],
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn palette() -> BTreeMap<String, String> {
        let mut p = BTreeMap::new();
        for (index, key) in PALETTE_KEYS.iter().enumerate() {
            let value = 0x101010 + index * 0x010101;
            p.insert((*key).to_owned(), format!("#{value:06x}"));
        }
        p
    }

    #[test]
    fn renders_gtk3_and_gtk4_named_themes_with_every_palette_color() {
        let p = palette();
        for major in [3, 4] {
            let css = render(&p, major);
            assert!(css.starts_with(&format!("/* Knave GTK {major} theme")));
            assert!(!css.contains("@import"));
            assert!(!css.contains("var(--"));
            for (key, value) in &p {
                assert!(
                    css.contains(&format!(
                        "@define-color knave_{} {value};",
                        key.replace('-', "_")
                    )),
                    "missing {key} in GTK {major} CSS"
                );
            }
            for name in [
                "theme_bg_color",
                "theme_fg_color",
                "theme_base_color",
                "theme_selected_bg_color",
                "theme_selected_fg_color",
                "insensitive_fg_color",
                "borders",
                "link_color",
                "link_visited_color",
                "error_color",
                "warning_color",
                "success_color",
                "window_bg_color",
                "sidebar_bg_color",
                "tooltip_bg_color",
            ] {
                assert!(
                    css.contains(&format!("@define-color {name} @knave_")),
                    "missing standard GTK color {name}"
                );
            }
            assert_eq!(
                css.matches('{').count(),
                css.matches('}').count(),
                "unbalanced braces in GTK {major} CSS"
            );
        }
    }

    #[test]
    fn keeps_muted_controls_sidebar_rows_focus_and_semantic_states() {
        let p = palette();
        for major in [3, 4] {
            let css = render(&p, major);
            for expected in [
                "color: @knave_text;",
                "background-color: @knave_surface;",
                "border: 1px solid @knave_edge_control;",
                "background-color: @knave_surface_hover;",
                "background-color: @knave_surface_pressed;",
                "color: @knave_text_disabled;",
                "background-color: @knave_surface_disabled;",
                "outline-color: @knave_focus_ring;",
                "outline-width: 2px;",
                "background-color: @knave_selection_background;",
                "color: @knave_selection_foreground;",
                "color: @knave_text_link;",
                "color: @knave_text_link_visited;",
                "background-color: @knave_surface_alternate;",
                "min-height: 36px;",
                "border-left: 3px solid transparent;",
                "border-left: 3px solid @knave_primary;",
                "background-color: @knave_surface_selected;",
                "color: @knave_text_selected;",
                "border-color: @knave_text_secondary;",
                "outline-color: transparent;",
                "outline-width: 0;",
                "button.primary,\nbutton.suggested-action",
                "color: @knave_on_accent;",
                "background-color: @knave_accent;",
                "button.destructive,\nbutton.destructive-action",
                "color: @knave_on_danger;",
                "background-color: @knave_danger;",
                "background-color: @knave_danger_surface;",
                "background-color: @knave_warning_surface;",
                "background-color: @knave_success_surface;",
            ] {
                assert!(
                    css.contains(expected),
                    "missing `{expected}` in GTK {major} CSS"
                );
            }
            let sidebar_rule = css
                .split("\n\n")
                .find(|rule| {
                    rule.contains(".sidebar row,")
                        && rule.contains("min-height: 36px;")
                        && rule.contains("background-color: @knave_surface;")
                })
                .expect("sidebar row rule");
            assert!(sidebar_rule.contains("border-left: 3px solid transparent;"));
            let selected_rule = css
                .split("\n\n")
                .find(|rule| {
                    rule.contains(":selected {")
                        && rule.contains("border-left: 3px solid @knave_primary;")
                        && rule.contains("background-color: @knave_surface_selected;")
                })
                .expect("sidebar selected rule");
            assert!(selected_rule.contains("color: @knave_text_selected;"));
            let focus_rule = css
                .split("\n\n")
                .find(|rule| {
                    rule.contains(":focus-visible {")
                        && rule.contains("border-left-color: transparent;")
                        && rule.contains("outline-width: 0;")
                })
                .expect("sidebar focus rule");
            assert!(focus_rule.contains("border-color: @knave_text_secondary;"));
        }
    }

    #[test]
    fn standalone_themes_supply_indicator_icons_and_geometry() {
        for major in [3, 4] {
            let css = render(&palette(), major);
            for expected in [
                "object-select-symbolic",
                "pan-down-symbolic",
                "radio:checked {\n  -gtk-icon-source: none;",
                "scale slider {\n  margin: -8px;",
                "modelbutton accelerator",
            ] {
                assert!(css.contains(expected), "GTK {major}: missing {expected}");
            }
        }
    }

    #[test]
    fn emits_version_specific_gtk_support() {
        let p = palette();
        let gtk3 = render(&p, 3);
        let gtk4 = render(&p, 4);
        assert!(gtk3.contains("-gtk-outline-radius: 3px;"));
        assert!(gtk3.contains("-gtk-icon-shadow: none;"));
        assert!(gtk4.contains("outline-offset: -2px;"));
        assert!(!gtk4.contains("-gtk-outline-radius"));
        assert!(gtk3.contains("placessidebar row"));
        assert!(!gtk3.contains("list.navigation-sidebar row"));
        assert!(gtk4.contains("list.navigation-sidebar row"));
        assert_ne!(gtk3, gtk4);
    }

    #[test]
    #[should_panic(expected = "missing opaque palette color 'accent'")]
    fn rejects_incomplete_palette() {
        let mut p = palette();
        p.remove("accent");
        let _ = render(&p, 4);
    }
}
