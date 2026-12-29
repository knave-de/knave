use super::*;
use crate::dropdown_icons::{Icon, icon_image};
use knave_ui::toolkit::{ButtonVariant, ComponentKind};
use knave_ui::{ShapePaint, TextWrap};

fn fallback_icon() -> Option<knave_ui::UiImage> {
    knave_shell_ui::status_icons::bell()
}

pub(super) const GROUP_ID_BASE: u64 = 1 << 40;

pub(super) fn card_id(id: u64) -> u64 {
    1000 + id * 64
}
pub(super) fn reply_row_id(id: u64) -> u64 {
    card_id(id) + 32
}
pub(super) fn reply_input_id(id: u64) -> u64 {
    card_id(id) + 33
}
pub(super) fn reply_send_id(id: u64) -> u64 {
    // Keep `+6` for the button image clear of `link_id` slots (`+36..+44`).
    card_id(id) + 50
}
pub(super) fn reply_send_icon_id(id: u64) -> u64 {
    reply_send_id(id) + 6
}
pub(super) fn link_row_id(id: u64) -> u64 {
    card_id(id) + 35
}
pub(super) fn link_id(id: u64, index: usize) -> u64 {
    card_id(id) + 36 + index as u64
}
pub(super) fn group_header_id(index: usize) -> u64 {
    GROUP_ID_BASE + index as u64 * 32
}
pub(super) fn group_toggle_id(index: usize) -> u64 {
    group_header_id(index) + 4
}
pub(super) fn group_clear_id(index: usize) -> u64 {
    group_header_id(index) + 8
}
struct Palette;
impl Palette {
    fn new() -> Self {
        Self
    }
    fn style(&self, e: &mut Element) {
        e.style.text.wrap = TextWrap::WordOrGlyph;
    }
    fn panel(&self, id: u64) -> Element {
        let mut e = Element::new(id, Widget::Panel)
            .without_surface()
            .class("shell-structure")
            .class("notifications-structure");
        self.style(&mut e);
        e.style.background = Some(ShapePaint::fill(Color::rgba(0, 0, 0, 0)));
        e
    }
    fn surface_panel(&self, id: u64) -> Element {
        let mut e = Element::new(id, Widget::Panel);
        self.style(&mut e);
        e
    }
    fn text(&self, id: u64, value: String, muted: bool) -> Element {
        let mut e = if muted {
            Element::subtitle(id, value)
        } else {
            Element::new(id, Widget::Text(value))
        };
        e = e.class("shell-text").class("notifications-text");
        if muted {
            e = e.class("shell-muted").class("notifications-muted");
        }
        self.style(&mut e);
        e
    }
    fn close_button(&self, id: u64, keyboard_focus: bool) -> Element {
        let mut e = Element::new(id, Widget::Button("×".into())).layout(Layout {
            width: Length::Px(32.0),
            height: Length::Px(32.0),
            ..Default::default()
        });
        e = e
            .class("shell-control")
            .class("notifications-button")
            .class("notifications-close");
        self.style(&mut e);
        e.button_variant = Some(ButtonVariant::Ghost);
        if keyboard_focus {
            e.classes.push("keyboard-focus-visible".into());
            e.classes.push("notifications-keyboard-focus".into());
        }
        e
    }
    fn page_button(&self, id: u64, value: &str) -> Element {
        let mut e = self.button(id, value);
        e.layout.width = Length::Px(36.0);
        e.layout.height = Length::Px(36.0);
        e.layout.padding = 0.0;
        e = e.class("notifications-page-button");
        e
    }
    fn button(&self, id: u64, value: &str) -> Element {
        let mut e = Element::new(id, Widget::Button(value.into())).layout(Layout {
            padding: 8.0,
            ..Default::default()
        });
        e = e.class("shell-control").class("notifications-button");
        self.style(&mut e);
        e
    }
    fn icon_button(&self, id: u64, icon: Icon, name: &str, color: Color) -> Element {
        let mut e = self.button(id, "");
        e.layout = Layout {
            flow: Flow::Overlay,
            width: Length::Px(30.),
            height: Length::Px(30.),
            padding: 6.,
            ..Default::default()
        };
        e.button_variant = Some(ButtonVariant::Ghost);
        e.semantics.name = Some(name.into());
        e.tooltip = Some(name.into());
        e.children.push(
            Element::new(
                // The card reserves offset 27 for the per-app button image.
                if id < 1000 { id + 40 } else { id + 6 },
                Widget::Image(icon_image(icon, color), Default::default()),
            )
            .layout(Layout {
                width: Length::Px(18.),
                height: Length::Px(18.),
                ..Default::default()
            }),
        );
        e
    }
}
fn short(s: &str, max: usize) -> String {
    let mut result: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        result.push('…');
    }
    result
}
fn panel_geometry(width: f32) -> (f32, f32) {
    let gap = if width < 360.0 { 6.0 } else { 12.0 };
    (gap, (width - gap * 2.0).clamp(1.0, 372.0))
}
impl Notifications {
    pub(super) fn compose(&mut self) -> Element {
        let p = Palette::new();
        self.targets.clear();
        let width = self.size[0].max(1.0);
        let height = self.size[1].max(1.0);
        let (gap, panel_width) = panel_geometry(width);
        let top = if height > 160.0 { 44.0 } else { 0.0 };
        let content_inset = if height < 480.0 { 0.0 } else { 12.0 };
        let mut root = p.panel(0);
        root.layout.flow = Flow::Overlay;
        root.layout.height = Length::Fill;
        root = root.class("notifications-root");
        root.style.background = Some(ShapePaint::fill(Color::rgba(0, 0, 0, 0)));
        if self.state.high_contrast {
            root.classes.push("high-contrast".into());
        }
        let mut panel = p.surface_panel(PANEL.0).layout(Layout {
            width: Length::Px(panel_width),
            height: if self.show_center() {
                Length::Px((height - top - gap).clamp(1., 550.))
            } else {
                Length::Auto
            },
            offset: [(width - panel_width - gap).max(0.0), top],
            padding: 0.0,
            gap: 0.0,
            ..Default::default()
        });
        if self.show_center() {
            panel = panel.class("notifications-panel");
            panel.layout.clip = ClipMode::Bounds;
            panel.component = Some(ComponentKind::Card);
            panel.style.background = None;
            let mut heading = p.surface_panel(10).layout(Layout {
                flow: Flow::Row,
                align: Align::Center,
                height: Length::Auto,
                gap: 2.0,
                padding_edges: Some(Insets::symmetric(5., 9.)),
                ..Default::default()
            });
            heading = heading.class("notifications-heading");
            let mut title = p.text(11, "Notifications".into(), false);
            title.layout.height = Length::Auto;
            title = title.class("notifications-title");
            heading.children.push(title);
            let color = self
                .scene
                .theme_color("--text-secondary")
                .unwrap_or(Color::TEXT);
            let mut count = p.text(24, self.state.history().count().to_string(), true);
            count.layout.width = Length::Px(32.);
            heading.children.push(count);
            let mut dnd = p.icon_button(
                DND,
                Icon::Quiet,
                "Do not disturb",
                if self.state.dnd {
                    self.scene.theme_color("--primary").unwrap_or(color)
                } else {
                    color
                },
            );
            dnd.enabled = self.state.owned;
            if self.state.dnd {
                dnd = dnd.class("notifications-silenced");
                dnd.tooltip = Some("Resume notification banners".into());
                dnd.semantics.name = dnd.tooltip.clone();
            }
            heading.children.push(dnd);
            for (id, icon, label) in [
                (READ, Icon::Read, "Mark all read"),
                (CLEAR, Icon::Clear, "Clear all notifications"),
            ] {
                let mut button = p.icon_button(id, icon, label, color);
                button.enabled = self.state.history().next().is_some();
                heading.children.push(button);
            }
            let mut close = p.close_button(CLOSE, self.keyboard_focus_visible);
            close.tooltip = Some("Close notification center".into());
            close.semantics.name = close.tooltip.clone();
            heading.children.push(close);
            panel.children.push(heading);
            if !self.state.owned {
                let mut external = p.text(
                    13,
                    "An external service delivers new notifications; saved Knave history is below."
                        .into(),
                    true,
                );
                external.layout.margin = Insets::symmetric(4.0, content_inset);
                panel.children.push(external);
            }
            if let Some(error) = &self.error {
                let mut message = p.text(14, short(error, 180), true);
                message.layout.margin = Insets::symmetric(2.0, content_inset);
                panel.children.push(message);
            }
            if let Some(error) = &self.state.error {
                let mut message = p.text(15, short(error, 180), true);
                message.layout.margin = Insets::symmetric(2.0, content_inset);
                panel.children.push(message);
            }
            let mut scroll = Element::new(SCROLL, Widget::Scroll).layout(Layout {
                height: Length::Fill,
                padding: 0.0,
                ..Default::default()
            });
            let compact_controls = if height < 480.0 {
                panel.children.split_off(1)
            } else {
                Vec::new()
            };
            let mut entries = p
                .panel(16)
                .layout(Layout {
                    gap: 0.0,
                    ..Default::default()
                })
                .class("notifications-list");
            entries.children.extend(compact_controls);
            let notifications: Vec<_> = self
                .state
                .history()
                .skip(self.page * PAGE)
                .take(PAGE)
                .cloned()
                .collect();
            if notifications.is_empty() {
                let mut empty = p.text(17, "You're all caught up".into(), true);
                empty.layout.margin = Insets::symmetric(18., 12.);
                entries.children.push(empty.class("notifications-empty"));
            }
            let mut app_totals: HashMap<String, usize> = HashMap::new();
            for n in self.state.history() {
                *app_totals.entry(n.app_id.clone()).or_insert(0) += 1;
            }
            let mut groups: Vec<(String, Vec<Notification>)> = Vec::new();
            for n in notifications {
                if let Some((_, entries)) = groups.iter_mut().find(|(app, _)| *app == n.app_id) {
                    entries.push(n)
                } else {
                    groups.push((n.app_id.clone(), vec![n]))
                }
            }
            for (group_index, (app_id, group)) in groups.into_iter().enumerate() {
                let total = app_totals.get(&app_id).copied().unwrap_or(group.len());
                let collapsed = self.collapsed_groups.contains(&app_id);
                if total >= 2 || collapsed {
                    let header = self.group_header(&group[0], total, collapsed, group_index, &p);
                    entries.children.push(header);
                }
                if !collapsed {
                    for n in group {
                        entries.children.push(self.card(&n, &p, false));
                    }
                }
            }
            scroll.children.push(entries);
            panel.children.push(scroll);
            let mut footer = p
                .surface_panel(18)
                .layout(Layout {
                    flow: Flow::Row,
                    align: Align::Center,
                    gap: 6.0,
                    padding_edges: Some(Insets::symmetric(4.0, 12.0)),
                    ..Default::default()
                })
                .class("notifications-footer");
            let mut previous = p.page_button(PREVIOUS, "‹");
            previous.enabled = self.page > 0;
            previous.tooltip = Some("Previous notifications".into());
            footer.children.push(previous);
            let pages = self.state.history().count().div_ceil(PAGE).max(1);
            let mut page_label = p.text(
                19,
                format!(
                    "{} / {} · {} days",
                    self.page + 1,
                    pages,
                    self.state.history_days
                ),
                true,
            );
            page_label.layout.height = Length::Auto;
            page_label = page_label.class("notifications-page-label");
            footer.children.push(page_label);
            let mut next = p.page_button(NEXT, "›");
            next.enabled = self.page + 1 < pages;
            next.tooltip = Some("Older notifications".into());
            footer.children.push(next);
            panel.children.push(footer);
        } else {
            panel = panel.without_surface().class("notifications-structure");
            panel.style.background = Some(ShapePaint::fill(Color::rgba(0, 0, 0, 0)));
            panel.layout.padding = 0.0;
            panel.layout.height = Length::Px((height - top - gap).max(0.0));
            let notifications: Vec<_> = self
                .state
                .notifications
                .iter()
                .filter(|n| n.banner)
                .take(3)
                .cloned()
                .collect();
            let mut scroll = Element::new(SCROLL, Widget::Scroll).layout(Layout {
                height: Length::Fill,
                ..Default::default()
            });
            let mut stack = p.panel(16);
            stack.layout.gap = 8.;
            for n in notifications {
                stack.children.push(self.card(&n, &p, true));
            }
            scroll.children.push(stack);
            panel.children.push(scroll);
        }
        root.children.push(panel);
        knave_shell_ui::styles::root(root, self.theme)
    }
    fn resolve_app_image(&mut self, n: &Notification) -> Option<knave_ui::UiImage> {
        let icon = if !n.icon.is_empty() {
            n.icon.as_str()
        } else if !n.app_id.is_empty() {
            n.app_id.strip_suffix(".desktop").unwrap_or(&n.app_id)
        } else if !n.app.is_empty() {
            n.app.as_str()
        } else {
            crate::overview::icons::FALLBACK
        };
        let image = if matches!(
            n.app_id.as_str(),
            "knave" | "org.knave.Screenshot" | "Knave Controls"
        ) || icon == "knave"
        {
            knave_shell_ui::brand_image(self.scene.theme_policy())
        } else {
            self.icon_image(icon)
        };
        image.or_else(fallback_icon)
    }
    fn group_header(
        &mut self,
        sample: &Notification,
        total: usize,
        collapsed: bool,
        index: usize,
        p: &Palette,
    ) -> Element {
        let base = group_header_id(index);
        let color = self
            .scene
            .theme_color("--text-secondary")
            .unwrap_or(Color::TEXT);
        let app_label = if sample.app.trim().is_empty() {
            "Notifications"
        } else {
            sample.app.trim()
        };
        let mut header = p.surface_panel(base).layout(Layout {
            flow: Flow::Row,
            align: Align::Center,
            gap: 6.0,
            padding_edges: Some(Insets::symmetric(4.0, 12.0)),
            ..Default::default()
        });
        header = header.class("notifications-group-header");
        if let Some(image) = self.resolve_app_image(sample) {
            header.children.push(
                Element::new(base + 1, Widget::Image(image, Default::default())).layout(Layout {
                    width: Length::Px(16.0),
                    height: Length::Px(16.0),
                    ..Default::default()
                }),
            );
        }
        let mut title = p
            .text(base + 2, short(app_label, 48), true)
            .ellipsize(true)
            .class("notifications-group-title");
        title.style.text.wrap = TextWrap::None;
        header.children.push(title);
        let mut count = p
            .text(base + 3, total.to_string(), true)
            .class("notifications-group-count");
        count.layout.width = Length::Px(28.0);
        header.children.push(count);
        let toggle_label = if collapsed {
            format!("Expand {app_label}")
        } else {
            format!("Collapse {app_label}")
        };
        let toggle = p.icon_button(
            group_toggle_id(index),
            if collapsed {
                Icon::ChevronRight
            } else {
                Icon::ChevronDown
            },
            &toggle_label,
            color,
        );
        self.targets
            .insert(toggle.id, Target::ToggleGroup(sample.app_id.clone()));
        header.children.push(toggle);
        let clear_label = format!("Clear all {total} from {app_label}");
        let clear = p.icon_button(group_clear_id(index), Icon::Clear, &clear_label, color);
        self.targets
            .insert(clear.id, Target::ClearApp(sample.app_id.clone()));
        header.children.push(clear);
        header
    }
    fn card(&mut self, n: &Notification, p: &Palette, banner: bool) -> Element {
        let id = card_id(n.id);
        let mut card = p
            .surface_panel(id)
            .component(ComponentKind::Card)
            .layout(Layout {
                padding_edges: Some(Insets::symmetric(9., 12.)),
                gap: 4.0,
                ..Default::default()
            });
        card.style.background = None;
        card = card.class("notifications-card").class(if banner {
            "notifications-banner"
        } else {
            "notifications-entry"
        });
        let level = banner && n.transient && n.app_id == "Knave Controls" && n.progress.is_some();
        if level {
            card = card.class("notifications-level");
        }
        if n.unread {
            card = card.class("notifications-unread");
        }
        if n.urgency == 2 {
            card = card.class("notifications-critical");
        }
        let mut head = p.panel(id + 1).layout(Layout {
            flow: Flow::Row,
            align: Align::Center,
            gap: 8.0,
            ..Default::default()
        });
        if let Some(image) = self.resolve_app_image(n) {
            head.children.push(
                Element::new(id + 2, Widget::Image(image, Default::default())).layout(Layout {
                    width: Length::Px(20.0),
                    height: Length::Px(20.0),
                    ..Default::default()
                }),
            );
        }
        let age = crate::notifications::age(n.created_ms);
        let app = if level {
            "Knave"
        } else if n.app.trim().is_empty() {
            "Notifications"
        } else {
            &n.app
        };
        let mut metadata = p
            .text(id + 3, short(app, 64), true)
            .ellipsize(true)
            .class("notifications-metadata");
        metadata.style.text.wrap = TextWrap::None;
        metadata.semantics.name = Some(if n.unread {
            format!("{app}, unread")
        } else {
            app.to_owned()
        });
        head.children.push(metadata);
        if n.unread && !banner {
            head.children
                .push(p.surface_panel(id + 22).class("unread-dot").layout(Layout {
                    width: Length::Px(6.),
                    height: Length::Px(6.),
                    ..Default::default()
                }));
        }
        if !level {
            let mut time = p.text(id + 23, age, true);
            time.layout.width = Length::Px(60.);
            head.children.push(time.class("notification-age"));
            if !banner && !n.app_id.is_empty() && self.state.owned {
                let enabled = *self.state.app_banners.get(&n.app_id).unwrap_or(&true);
                let button = p.icon_button(
                    id + 21,
                    if enabled { Icon::Quiet } else { Icon::Bell },
                    if enabled {
                        "Silence this app"
                    } else {
                        "Resume this app’s banners"
                    },
                    self.scene
                        .theme_color("--text-secondary")
                        .unwrap_or(Color::TEXT),
                );
                self.targets
                    .insert(button.id, Target::AppBanners(n.app_id.clone(), !enabled));
                head.children.push(button);
            }
            let mut dismiss = p.close_button(id + 4, self.keyboard_focus_visible);
            dismiss.tooltip = Some("Dismiss notification".into());
            dismiss.semantics.name = dismiss.tooltip.clone();
            self.targets.insert(dismiss.id, Target::Dismiss(n.id));
            head.children.push(dismiss);
        }
        if banner {
            if level {
                card.layout.padding_edges = Some(Insets::symmetric(12., 16.));
            } else {
                head.paint_surface = true;
                head.style.background = None;
                head.layout.padding_edges = Some(Insets::symmetric(3., 12.));
                card.layout.padding_edges = Some(Insets::symmetric(0., 0.));
            }
            card.layout.gap = 0.;
        }
        if !level {
            card.children.push(head.class("notification-source"));
        }
        let mut copy = p.panel(id + 24);
        copy.layout.gap = 3.;
        let summary = short(n.summary.trim(), if banner { 150 } else { 512 });
        if !summary.is_empty() {
            copy.children.push(
                p.text(id + 5, summary, false)
                    .class("notifications-summary"),
            );
        } else if n.body.trim().is_empty() && n.image.is_none() && n.progress.is_none() {
            copy.children
                .push(p.text(id + 5, "New notification".into(), false));
        }
        let expanded = self.expanded.contains(&n.id);
        // The sender puts the absolute path before the dimensions. Keep the
        // full location in history without exposing the home path in a popup.
        let message = if banner && n.app_id == "org.knave.Screenshot" && !expanded {
            n.body
                .trim()
                .rsplit_once('\n')
                .map_or(n.body.trim(), |(_, dimensions)| dimensions)
        } else {
            n.body.trim()
        };
        let link_color = self.scene.theme_color("--primary").unwrap_or(Color::ACCENT);
        let parsed = markup::parse(message, link_color);
        let body_limit = if expanded {
            4096
        } else if banner {
            180
        } else {
            360
        };
        let (display_body, body_truncated) = markup::truncate(&parsed, body_limit);
        if !display_body.plain.is_empty() {
            let widget = if display_body.has_markup {
                Widget::Paragraph(display_body.spans)
            } else {
                Widget::Text(display_body.plain.clone())
            };
            let mut body = Element::new(id + 6, widget)
                .class("shell-text")
                .class("notifications-text")
                .class("notifications-body");
            p.style(&mut body);
            copy.children.push(body);
        }
        let thumbnail = n.image.is_some() && !copy.children.is_empty() && self.size[0] >= 320.;
        let mut row = p.panel(id + 25);
        row.layout.flow = if thumbnail { Flow::Row } else { Flow::Column };
        row.layout.gap = 8.;
        if !copy.children.is_empty() {
            row.children.push(copy);
        }
        if let Some(source) = &n.image {
            if !self.previews.contains_key(&n.id)
                && let Some(image) = knave_ui::UiImage::from_rgba(
                    source.width(),
                    source.height(),
                    source.pixels().to_vec(),
                )
            {
                self.previews.insert(n.id, (source.clone(), image));
            }
            if let Some((_, image)) = self.previews.get(&n.id) {
                let (_, panel_width) = panel_geometry(self.size[0]);
                let available = if thumbnail {
                    96.
                } else {
                    (panel_width - 32.).max(1.)
                };
                let height = (available * source.height() as f32 / source.width() as f32).clamp(
                    1.,
                    if thumbnail {
                        90.
                    } else if banner {
                        180.0
                    } else {
                        220.0
                    },
                );
                row.children.push(
                    Element::new(
                        id + 11,
                        Widget::Image(
                            image.clone(),
                            knave_ui::ImageStyle {
                                fit: knave_ui::ImageFit::Contain,
                                ..Default::default()
                            },
                        ),
                    )
                    .layout(Layout {
                        width: if thumbnail {
                            Length::Px(96.)
                        } else {
                            Length::Fill
                        },
                        height: Length::Px(height),
                        ..Default::default()
                    }),
                );
            }
        }
        if banner {
            row.layout.padding_edges = Some(if level {
                Insets::symmetric(0., 0.)
            } else {
                Insets::symmetric(10., 12.)
            });
        }
        if !row.children.is_empty() {
            card.children.push(row);
        }
        if body_truncated
            || (expanded && parsed.plain.chars().count() > if banner { 180 } else { 360 })
        {
            let mut more = p
                .button(id + 7, if expanded { "Show less" } else { "Show more" })
                .class("notification-action");
            more.button_variant = Some(ButtonVariant::Ghost);
            more.layout.padding = 4.;
            self.targets.insert(more.id, Target::Expand(n.id));
            card.children.push(more);
        }
        if !parsed.links.is_empty() {
            let mut links_row = p.panel(link_row_id(n.id)).layout(Layout {
                flow: Flow::Column,
                width: Length::Fill,
                gap: 2.,
                ..Default::default()
            });
            links_row = links_row.class("notifications-links");
            for (index, link) in parsed.links.iter().take(markup::MAX_LINKS).enumerate() {
                let mut el = Element::new(
                    link_id(n.id, index),
                    Widget::Link {
                        label: short(&link.label, 64),
                        target: link.url.clone(),
                    },
                )
                .ellipsize(true)
                .class("notification-link");
                el.tooltip = Some(link.url.clone());
                el.semantics.name = Some(format!("{}: {}", link.label, link.url));
                el.style.text.wrap = TextWrap::None;
                el.layout.width = Length::Fill;
                el.layout.height = Length::Auto;
                links_row.children.push(el);
            }
            card.children.push(links_row);
        }
        if let Some(value) = n.progress {
            let mut progress = p.panel(id + 10).layout(Layout {
                flow: Flow::Row,
                align: Align::Center,
                gap: 8.,
                ..Default::default()
            });
            let mut bar = Element::new(
                id + 9,
                Widget::Progress {
                    value: Some(f64::from(value) / 100.),
                },
            )
            .layout(Layout {
                height: Length::Px(16.),
                padding_edges: Some(Insets::all(0.)),
                ..Default::default()
            })
            .class("notifications-progress");
            bar.semantics.name = Some(n.summary.clone());
            progress.children.push(bar);
            let mut percent = p.text(id + 8, format!("{value}%"), true);
            percent.layout.width = Length::Px(44.);
            progress.children.push(percent.class("notification-age"));
            card.children.push(progress);
        }
        if n.live {
            let mut actions = p.panel(id + 26);
            actions.layout.flow = Flow::Row;
            actions.layout.gap = 4.;
            for (index, action) in n
                .actions
                .iter()
                .filter(|a| a.key != INLINE_REPLY_KEY)
                .take(MAX_ACTIONS)
                .enumerate()
            {
                let label = if action.label.trim().is_empty() {
                    "Open"
                } else {
                    action.label.trim()
                };
                let mut button = p
                    .button(id + 12 + index as u64, &short(label, 100))
                    .ellipsize(true);
                button.semantics.name = Some(label.into());
                button.tooltip = Some(label.into());
                button.button_variant = Some(ButtonVariant::Ghost);
                button.layout.padding = 4.;
                button.layout.height = Length::Px(32.);
                button.style.text.wrap = TextWrap::None;
                self.targets
                    .insert(button.id, Target::Invoke(n.id, action.key.clone()));
                actions.children.push(button.class("notification-action"));
            }
            if !actions.children.is_empty() {
                if actions.children.len() > 2 {
                    actions.layout.flow = Flow::Column;
                }
                card.children.push(actions);
            }
            if let Some(reply_action) = n.actions.iter().find(|a| a.key == INLINE_REPLY_KEY) {
                let placeholder = if reply_action.label.trim().is_empty() {
                    "Reply…"
                } else {
                    reply_action.label.trim()
                };
                let placeholder = short(placeholder, 80);
                let edit = self
                    .reply_drafts
                    .entry(n.id)
                    .or_insert_with(|| {
                        TextEdit::new("")
                            .and_then(|e| e.with_placeholder(placeholder.clone()))
                            .unwrap_or_else(|_| TextEdit::new("").expect("empty reply input"))
                    })
                    .clone();
                let has_text = !edit.text().trim().is_empty();
                let mut row = p
                    .panel(reply_row_id(n.id))
                    .layout(Layout {
                        flow: Flow::Row,
                        align: Align::Center,
                        gap: 6.0,
                        ..Default::default()
                    })
                    .class("notification-reply-row");
                let mut input =
                    Element::new(reply_input_id(n.id), Widget::TextInput(edit)).layout(Layout {
                        width: Length::Fill,
                        height: Length::Px(32.0),
                        ..Default::default()
                    });
                input = input.class("notification-reply-input");
                input.semantics.name = Some(placeholder);
                row.children.push(input);
                let icon_color = if has_text {
                    self.scene.theme_color("--primary").unwrap_or(Color::ACCENT)
                } else {
                    self.scene
                        .theme_color("--text-secondary")
                        .unwrap_or(Color::TEXT)
                };
                let mut send =
                    p.icon_button(reply_send_id(n.id), Icon::Send, "Send reply", icon_color);
                send.enabled = has_text;
                self.targets.insert(send.id, Target::ReplySend(n.id));
                row.children.push(send);
                card.children.push(row);
            }
        }
        if banner {
            for child in card.children.iter_mut().skip(1) {
                if child.id != ElementId(id + 25) {
                    child.layout.margin = Insets::symmetric(3., 12.);
                }
            }
        }
        card
    }
}
