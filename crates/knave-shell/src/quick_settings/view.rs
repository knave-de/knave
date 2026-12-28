use super::*;
#[cfg(test)]
use crate::dropdown_icons::battery_fill_width;
use crate::dropdown_icons::{Icon, battery_image, icon_image};
use knave_ui::toolkit::{ButtonVariant, ComponentKind};
use knave_ui::{ShapePaint, TextWrap, UiImage};

struct Palette;
impl Palette {
    fn new() -> Self {
        Self
    }
    fn element(&self, id: u64, w: Widget) -> Element {
        let class = match &w {
            Widget::Panel => Some(("shell-structure", "quick-settings-structure")),
            Widget::Button(_) | Widget::Menu { .. } => {
                Some(("shell-control", "quick-settings-button"))
            }
            Widget::Slider(_) => Some(("shell-control", "quick-settings-slider")),
            Widget::Text(_) => Some(("shell-text", "quick-settings-text")),
            _ => None,
        };
        let mut e = Element::new(id, w);
        if let Some((shared, local)) = class {
            e = e.class(shared).class(local);
        }
        e.style.text.wrap = TextWrap::WordOrGlyph;
        e
    }
    fn text(&self, id: u64, s: impl Into<String>, muted: bool) -> Element {
        let mut e = if muted {
            Element::subtitle(id, s)
                .class("shell-muted")
                .class("quick-settings-muted")
        } else {
            self.element(id, Widget::Text(s.into()))
        };
        e.style.text.wrap = TextWrap::WordOrGlyph;
        e
    }
    fn panel(&self, id: u64) -> Element {
        let mut e = self.element(id, Widget::Panel).without_surface();
        e.style.background = Some(ShapePaint::fill(Color::rgba(0, 0, 0, 0)));
        e
    }
    fn surface_panel(&self, id: u64) -> Element {
        let mut e = Element::new(id, Widget::Panel);
        e.style.text.wrap = TextWrap::WordOrGlyph;
        e
    }
    fn button(&self, id: u64, label: impl Into<String>, enabled: bool) -> Element {
        let mut e = self.element(id, Widget::Button(label.into()));
        e.layout.padding = 8.0;
        e.layout.height = Length::Px(44.0);
        e.enabled = enabled;
        e
    }
    fn header_button(&self, id: u64, label: &str, width: f32) -> Element {
        let mut e = self.button(id, label, true);
        e.layout.width = Length::Px(width);
        e.layout.height = Length::Px(30.0);
        e.layout.padding = 0.0;
        e.layout.padding_edges = Some(Insets::all(0.0));
        e.layout.align = Align::Center;
        e.class("quick-settings-header-button")
    }
    fn slider(&self, id: u64, min: f64, max: f64, value: f64, step: f64, enabled: bool) -> Element {
        let mut e = self.element(
            id,
            Widget::Slider(Slider::new(min, max, value, Some(step)).unwrap()),
        );
        e.enabled = enabled;
        e.layout.height = Length::Px(24.0);
        e
    }
}
fn clock(minute: u16) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

fn profile_name(profile: &str) -> &str {
    match profile {
        "power-saver" => "Power saver",
        "balanced" => "Balanced",
        "performance" => "Performance",
        other => other,
    }
}

pub(super) fn text_color(
    policy: ThemePolicy,
    user_theme_css: &str,
) -> Result<Color, StylesheetError> {
    let mut scene = Scene::new(knave_shell_ui::styles::root(
        Element::new(
            1,
            Widget::Icon(knave_ui::toolkit::Icon {
                image: UiImage::from_rgba(1, 1, vec![0; 4]).expect("transparent sample icon"),
                name: "quick settings".into(),
            }),
        )
        .class("quick-settings-icon"),
        policy.scheme,
    ))
    .expect("icon text style scene is valid");
    scene.set_theme_policy_stylesheets(
        policy,
        knave_shell_ui::styles::DROPDOWNS,
        user_theme_css,
    )?;
    Ok(scene
        .computed_style(ElementId(1))
        .map(|style| style.style.text.color)
        .unwrap_or(Color::TEXT))
}

impl QuickSettings {
    fn id(&mut self) -> u64 {
        let id = self.next;
        self.next += 1;
        id
    }
    fn label(&mut self, p: &Palette, s: impl Into<String>, muted: bool) -> Element {
        let id = self.id();
        p.text(id, s, muted)
    }
    fn button(
        &mut self,
        p: &Palette,
        s: impl Into<String>,
        target: Target,
        enabled: bool,
    ) -> Element {
        let id = self.id();
        let label = s.into();
        self.targets.insert(ElementId(id), target);
        let mut e = p.button(id, label.clone(), enabled);
        if label.contains('\n') {
            e.layout.height = Length::Px(56.0);
        }
        e
    }
    fn group(&mut self, p: &Palette) -> Element {
        let id = self.id();
        let mut group = p
            .surface_panel(id)
            .component(ComponentKind::Card)
            .layout(Layout {
                padding: 12.0,
                gap: 8.0,
                ..Default::default()
            });
        group = group.class("quick-settings-card");
        group.style.background = None;
        group
    }
    fn stack(&mut self, p: &Palette) -> Element {
        let id = self.id();
        p.panel(id).layout(Layout {
            gap: 8.0,
            ..Default::default()
        })
    }
    fn row(&mut self, p: &Palette) -> Element {
        let mut e = self.stack(p);
        e.layout.flow = Flow::Row;
        e.layout.align = Align::Center;
        e
    }
    fn icon(&mut self, icon: Icon) -> Element {
        let color = self.icon_color;
        self.icon_with_color(icon, color)
    }
    fn icon_with_color(&mut self, icon: Icon, color: Color) -> Element {
        Element::new(
            self.id(),
            Widget::Image(icon_image(icon, color), Default::default()),
        )
        .layout(Layout {
            width: Length::Px(18.0),
            height: Length::Px(18.0),
            ..Default::default()
        })
    }
    fn battery_icon(&mut self, percent: u8, status: &str) -> Element {
        Element::new(
            self.id(),
            Widget::Image(
                battery_image(percent, status, self.icon_color),
                Default::default(),
            ),
        )
        .layout(Layout {
            width: Length::Px(18.0),
            height: Length::Px(18.0),
            ..Default::default()
        })
    }
    fn icon_control(&mut self, mut control: Element, icon: Icon, label: &str) -> Element {
        control.layout.flow = Flow::Overlay;
        control.layout.align = Align::Center;
        control.layout.padding = 5.0;
        control.layout.padding_edges = None;
        control.button_variant = Some(ButtonVariant::Ghost);
        control = control.class("quick-settings-icon-control");
        control.semantics.name = Some(label.into());
        control.tooltip = Some(label.into());
        control.children.push(self.icon(icon));
        control
    }
    fn action_icon(
        &mut self,
        p: &Palette,
        icon: Icon,
        label: &str,
        target: Target,
        enabled: bool,
    ) -> Element {
        let mut control = self.button(p, "", target, enabled);
        control.layout.width = Length::Px(30.);
        control.layout.height = Length::Px(30.);
        self.icon_control(control, icon, label)
    }
    fn separator(&mut self) -> Element {
        Element::new(self.id(), Widget::Separator)
            .class("quick-settings-separator")
            .layout(Layout {
                height: Length::Px(1.0),
                ..Default::default()
            })
    }
    fn tile(
        &mut self,
        p: &Palette,
        icon: Icon,
        title: &str,
        subtitle: String,
        target: Target,
        state: (bool, bool),
    ) -> Element {
        let (enabled, active) = state;
        let mut b = self.button(p, "", target, enabled);
        b.tooltip = Some(format!("{title}: {subtitle}"));
        b.layout.flow = Flow::Row;
        b.layout.align = Align::Center;
        b.layout.gap = 8.0;
        b.layout.height = Length::Px(38.);
        b.layout.padding = 5.;
        b.button_variant = Some(ButtonVariant::Ghost);
        b.semantics.name = b.tooltip.clone();
        b = b.class("quick-settings-tile");
        let radio = match icon {
            Icon::Network => Some((
                "Wi-Fi",
                self.state.network.as_ref().map(|n| n.wifi),
                QuickSettingsCommand::SetWifi { enabled: !active },
            )),
            Icon::Bluetooth => Some((
                "Bluetooth",
                self.state.bluetooth,
                QuickSettingsCommand::SetBluetooth { enabled: !active },
            )),
            _ => None,
        };
        if radio.is_none() {
            b.children.push(self.icon(icon));
        }
        let mut name = self.label(p, title, false);
        name.layout.width = Length::Px(98.);
        b.children.push(name);
        let mut sub = self.label(p, subtitle, true).ellipsize(true);
        sub.style.text.wrap = TextWrap::None;
        sub.layout.clip = ClipMode::Bounds;
        b.children.push(sub.class("quick-settings-value"));
        let mut arrow = self.label(p, "›", true);
        arrow.layout.width = Length::Px(12.);
        b.children.push(arrow);
        let Some((name, available, cmd)) = radio else {
            return b;
        };
        let mut row = self.row(p);
        row.layout.gap = 0.;
        let mut toggle = self.button(
            p,
            "",
            Target::Command(cmd),
            available.is_some() && !self.state.airplane_mode,
        );
        toggle.layout.width = Length::Px(30.);
        toggle.layout.height = Length::Px(30.);
        let label = format!("Turn {name} {}", if active { "off" } else { "on" });
        let mut toggle = self.icon_control(toggle, icon, &label);
        if active {
            toggle = toggle.class("radio-enabled");
            let color = self
                .scene
                .theme_color("--primary")
                .unwrap_or(self.icon_color);
            toggle.children[0].widget = Widget::Image(icon_image(icon, color), Default::default());
        }
        row.children.extend([toggle, b]);
        row
    }
    fn volume(&mut self, p: &Palette, input: bool) -> Element {
        let state = if input {
            self.state.input
        } else {
            self.state.output
        };

        let title = if input { "Microphone" } else { "Output volume" };
        let mute_label = if state.is_some_and(|s| s.muted) {
            format!("Unmute {title}")
        } else {
            format!("Mute {title}")
        };
        let mut heading = self.row(p);
        let mut mute = self.button(
            p,
            "",
            Target::Command(QuickSettingsCommand::SetMute {
                input,
                muted: !state.is_some_and(|v| v.muted),
            }),
            state.is_some(),
        );
        mute.layout.width = Length::Px(30.0);
        mute.layout.height = Length::Px(30.0);
        let mute = self.icon_control(
            mute,
            if input {
                Icon::Microphone
            } else {
                Icon::Speaker
            },
            &mute_label,
        );
        heading.children.push(mute);
        let mut slider = p.slider(
            if input { INPUT } else { OUTPUT },
            0.,
            100.,
            state.map_or(0., |v| f64::from(v.percent)),
            1.,
            state.is_some(),
        );
        slider.semantics.name = Some(title.into());
        heading.children.push(slider);
        let mut value = self.label(
            p,
            state.map_or("Unavailable".into(), |v| {
                format!("{}%{}", v.percent, if v.muted { " · Muted" } else { "" })
            }),
            true,
        );
        value.layout.width = Length::Px(if state.is_some_and(|v| !v.muted) {
            48.
        } else {
            98.
        });
        value.layout.height = Length::Auto;
        value.layout.padding_edges = Some(Insets::all(0.0));
        value = value.class("quick-settings-value");
        heading.children.push(value);
        heading
    }
    pub(super) fn compose(&mut self) -> Element {
        let p = Palette::new();
        self.targets.clear();
        self.next = 100;
        let gap = if self.size[0] < 360.0 { 8.0 } else { 12.0 };
        let width = (self.size[0] - 2.0 * gap).clamp(1.0, 372.0);
        let top = if self.size[1] > 160.0 { 44.0 } else { 0.0 };
        let mut root = p.panel(0).layout(Layout {
            flow: Flow::Overlay,
            height: Length::Fill,
            ..Default::default()
        });
        root = root.class("quick-settings-root");
        root.style.background = Some(ShapePaint::fill(Color::rgba(0, 0, 0, 0)));
        if self.state.high_contrast {
            root.classes.push("high-contrast".into());
        }
        let mut panel = p.surface_panel(PANEL.0).layout(Layout {
            width: Length::Px(width),
            height: Length::Px((self.size[1] - top - gap).clamp(1.0, 560.0)),
            offset: [(self.size[0] - width - gap).max(0.0), top],
            padding: 0.0,
            gap: 0.0,
            ..Default::default()
        });
        panel = panel.class("quick-settings-panel");
        panel.layout.clip = ClipMode::Bounds;
        panel.component = Some(ComponentKind::Card);
        panel.style.background = None;
        let mut header = self.row(&p);
        header = header.class("quick-settings-header");
        header.paint_surface = true;
        header.style.background = None;
        header.layout.padding_edges = Some(Insets::symmetric(6., 12.));
        if self.page != Page::Main {
            let mut back = p.header_button(BACK, "‹", 30.);
            back.semantics.name = Some("Back to Quick settings".into());
            header.children.push(back);
        }
        let title = match self.page {
            Page::Main => "Quick settings",
            Page::Network => "Network",
            Page::Bluetooth => "Bluetooth",

            Page::Night => "Night Light",
            Page::Battery => "Battery charging",
        };
        let mut title = self.label(&p, title, false);
        title.layout.height = Length::Auto;
        title.layout.padding_edges = Some(Insets::all(0.0));
        title = title.class("quick-settings-title");
        header.children.push(title);
        if self.page == Page::Main {
            let mut power = p.header_button(POWER, "", 30.0);
            power.widget = Widget::Menu {
                label: String::new(),
                items: vec![
                    MenuItem::option(4, "Lock"),
                    MenuItem::option(1, "Suspend"),
                    MenuItem::option(5, "Log out…"),
                    MenuItem::option(2, "Restart…"),
                    MenuItem::option(3, "Shut down…"),
                ],
            };
            let power = self.icon_control(power, Icon::Power, "Power menu");
            header.children.push(power);
        }
        let close = p.header_button(CLOSE, "", 30.0);
        header
            .children
            .push(self.icon_control(close, Icon::Close, "Close Quick Settings"));
        panel.children.push(header);
        let mut scroll = p.element(20, Widget::Scroll).layout(Layout {
            height: Length::Fill,
            padding: 10.0,
            ..Default::default()
        });
        let mut content = p.panel(21);
        content.layout.gap = 8.0;
        match self.page {
            Page::Main => {
                let mut summary = self.row(&p);
                summary
                    .children
                    .push(if let Some(b) = self.state.battery.clone() {
                        self.battery_icon(b.percent, &b.status)
                    } else {
                        self.icon(Icon::Battery)
                    });
                let mut battery = self.stack(&p);
                battery.layout.gap = 2.0;
                if let Some(b) = self.state.battery.clone() {
                    battery.children.push(self.label(
                        &p,
                        format!("{}% · {}", b.percent, b.status),
                        false,
                    ));
                } else {
                    battery
                        .children
                        .push(self.label(&p, "No battery detected", true));
                }
                summary.children.push(battery);
                let profiles = self
                    .state
                    .power
                    .as_ref()
                    .map(|s| s.available.clone())
                    .unwrap_or_default();
                let mut profile = p.button(
                    PROFILE,
                    self.state
                        .power
                        .as_ref()
                        .map_or("Unavailable", |s| profile_name(&s.active)),
                    !profiles.is_empty(),
                );
                profile.layout.width = Length::Px(112.0);
                profile.layout.height = Length::Px(32.0);
                profile.layout.padding = 0.0;
                profile.layout.padding_edges = Some(Insets::symmetric(0.0, 8.0));
                profile = profile.class("quick-settings-profile");
                profile.tooltip = Some("Power mode".into());
                profile.semantics.name = profile.tooltip.clone();
                profile.widget = Widget::Menu {
                    label: self
                        .state
                        .power
                        .as_ref()
                        .map_or("Unavailable", |s| profile_name(&s.active))
                        .into(),
                    items: profiles
                        .iter()
                        .enumerate()
                        .map(|(i, s)| MenuItem::option(i as u64 + 1, profile_name(s)))
                        .collect(),
                };
                summary.children.push(profile);
                content.children.push(summary);
                let mut tiles = self.stack(&p);
                tiles.layout.gap = 2.;
                let network = self.state.network.as_ref().map_or_else(
                    || "Unavailable".to_owned(),
                    |network| {
                        if network.ethernet.is_some() {
                            "Ethernet".into()
                        } else if let Some(name) = &network.wireless {
                            name.clone()
                        } else if self.state.airplane_mode {
                            "Airplane mode".into()
                        } else if network.wifi {
                            "Wi-Fi on".into()
                        } else {
                            "Wi-Fi off".into()
                        }
                    },
                );
                let network_active = self.state.network.as_ref().is_some_and(|n| n.wifi);
                tiles.children.push(self.tile(
                    &p,
                    Icon::Network,
                    "Network",
                    network,
                    Target::Page(Page::Network),
                    (true, network_active),
                ));
                tiles.children.push(
                    self.tile(
                        &p,
                        Icon::Bluetooth,
                        "Bluetooth",
                        match self.state.bluetooth {
                            Some(true) => self
                                .state
                                .bluetooth_devices
                                .iter()
                                .find(|device| device.connected)
                                .map_or_else(|| "On".into(), |device| device.name.clone()),
                            Some(false) => "Off".into(),
                            None => "Unavailable".into(),
                        },
                        Target::Page(Page::Bluetooth),
                        (
                            self.state.bluetooth.is_some(),
                            self.state.bluetooth == Some(true),
                        ),
                    ),
                );
                content.children.push(tiles);
                let mut audio = self.stack(&p);
                audio.layout.gap = 6.0;
                audio.children.push(self.volume(&p, false));
                audio.children.push(self.separator());
                audio.children.push(self.volume(&p, true));
                audio.children.push(self.separator());
                let mut devices = self.button(
                    &p,
                    "Audio devices & apps  ↗",
                    Target::Command(QuickSettingsCommand::OpenAudio),
                    true,
                );
                devices = devices.class("quick-settings-device-link");
                devices.layout.height = Length::Px(34.0);
                devices.layout.padding = 0.0;
                devices.layout.padding_edges = Some(Insets::symmetric(0.0, 10.0));
                audio.children.push(devices);
                content.children.push(audio);
                let selected = self
                    .media_player
                    .as_ref()
                    .and_then(|name| {
                        self.state
                            .media
                            .iter()
                            .find(|player| &player.bus_name == name)
                    })
                    .or_else(|| self.state.media.first())
                    .cloned();
                let mut display = self.stack(&p);
                display.layout.gap = 6.0;
                let mut brightness = self.row(&p);
                brightness.children.push(self.icon(Icon::Brightness));
                let mut slider = p.slider(
                    BRIGHTNESS,
                    1.,
                    100.,
                    self.state.brightness.map_or(1., f64::from),
                    1.,
                    self.state.brightness.is_some(),
                );
                slider.semantics.name = Some("Brightness".into());
                brightness.children.push(slider);
                let mut value = self.label(
                    &p,
                    self.state
                        .brightness
                        .map_or("Unavailable".into(), |v| format!("{v}%")),
                    true,
                );
                value.layout.width = Length::Px(if self.state.brightness.is_some() {
                    48.
                } else {
                    98.
                });
                value = value.class("quick-settings-value");
                brightness.children.push(value);
                display.children.push(brightness);
                display.children.push(self.separator());
                let state = if self.state.night.active {
                    "On"
                } else if self.state.night.enabled {
                    "Scheduled"
                } else {
                    "Off"
                };
                let night = self.tile(
                    &p,
                    Icon::Moon,
                    "Night Light",
                    state.into(),
                    Target::Page(Page::Night),
                    (true, false),
                );
                display.children.push(night);
                content.children.push(display);
                if let Some(b) = self.state.battery.clone() {
                    let summary = b
                        .configured_limit
                        .or(b.driver_limit)
                        .map_or_else(|| "Unavailable".to_owned(), |percent| format!("{percent}%"));
                    let charge = self.tile(
                        &p,
                        Icon::Battery,
                        "Charge limit",
                        summary,
                        Target::Page(Page::Battery),
                        (true, false),
                    );
                    content.children.push(charge);
                }
                if let Some(player) = selected {
                    let mut media = self.group(&p);
                    media.layout.padding = 6.0;
                    media.layout.gap = 6.0;
                    if self.state.media.len() > 1 {
                        let mut switcher = p.button(MEDIA_PLAYER, player.name.clone(), true);
                        switcher.layout.height = Length::Px(30.0);
                        switcher.layout.padding = 0.0;
                        switcher.layout.padding_edges = Some(Insets::symmetric(0.0, 8.0));
                        switcher.widget = Widget::Menu {
                            label: player.name.clone(),
                            items: self
                                .state
                                .media
                                .iter()
                                .enumerate()
                                .map(|(index, player)| {
                                    MenuItem::option(index as u64 + 1, player.name.clone())
                                })
                                .collect(),
                        };
                        media.children.push(switcher);
                    } else {
                        media.children.push(self.label(&p, player.name, true));
                    }
                    let mut track = self.row(&p);
                    if let Some(artwork) = player.artwork
                        && let Some(image) = UiImage::from_rgba(
                            artwork.width(),
                            artwork.height(),
                            artwork.pixels().to_vec(),
                        )
                    {
                        track.children.push(
                            Element::new(self.id(), Widget::Image(image, Default::default()))
                                .layout(Layout {
                                    width: Length::Px(36.0),
                                    height: Length::Px(36.0),
                                    ..Default::default()
                                }),
                        );
                    }
                    let mut track_text = self.stack(&p);
                    track_text.layout.gap = 2.0;
                    track_text.layout.width = Length::Fill;
                    track_text.children.push(self.label(
                        &p,
                        if player.title.is_empty() {
                            "No track".into()
                        } else {
                            player.title
                        },
                        false,
                    ));
                    if !player.artist.is_empty() {
                        track_text
                            .children
                            .push(self.label(&p, player.artist, true));
                    }
                    track.children.push(track_text);

                    for (label, operation, enabled) in [
                        ("Previous", MediaAction::Previous, player.can_previous),
                        (
                            if player.playing { "Pause" } else { "Play" },
                            MediaAction::PlayPause,
                            player.can_play_pause,
                        ),
                        ("Next", MediaAction::Next, player.can_next),
                    ] {
                        let mut control = self.button(
                            &p,
                            "",
                            Target::Command(QuickSettingsCommand::ControlMedia {
                                bus_name: player.bus_name.clone(),
                                operation,
                            }),
                            enabled,
                        );
                        control.layout.height = Length::Px(32.0);
                        control.layout.padding = 0.0;
                        control.layout.padding_edges = Some(Insets::symmetric(0.0, 8.0));
                        control.layout.width = Length::Px(30.);
                        let icon = match operation {
                            MediaAction::Previous => Icon::Previous,
                            MediaAction::Next => Icon::Next,
                            MediaAction::PlayPause if player.playing => Icon::Pause,
                            MediaAction::PlayPause => Icon::Play,
                        };
                        track.children.push(self.icon_control(control, icon, label));
                    }
                    media.children.push(track);
                    content.children.push(media);
                }
            }
            Page::Network => {
                use QuickSettingsCommand::*;
                if let Some(name) = self.state.wifi_connecting.clone() {
                    content
                        .children
                        .push(self.label(&p, format!("Connecting to {name}…"), true));
                } else if let Some(error) = self.state.wifi_error.clone() {
                    content.children.push(self.label(&p, error, true));
                }
                if let Some(network) = self.state.network.clone() {
                    let mut radios = self.stack(&p);
                    let mut controls = self.row(&p);
                    controls.children.push(self.action_icon(
                        &p,
                        Icon::Network,
                        if network.wifi {
                            "Turn Wi-Fi off"
                        } else {
                            "Turn Wi-Fi on"
                        },
                        Target::Command(SetWifi {
                            enabled: !network.wifi,
                        }),
                        !self.state.airplane_mode,
                    ));
                    controls
                        .children
                        .push(self.label(&p, network.summary(), false));
                    let mut airplane = self.action_icon(
                        &p,
                        Icon::Airplane,
                        if self.state.airplane_mode {
                            "Turn airplane mode off"
                        } else {
                            "Turn airplane mode on"
                        },
                        Target::Command(SetAirplaneMode {
                            enabled: !self.state.airplane_mode,
                        }),
                        true,
                    );
                    if self.state.airplane_mode {
                        airplane = airplane.class("radio-enabled");
                    }
                    controls.children.push(airplane);
                    if network.wifi {
                        controls.children.push(self.action_icon(
                            &p,
                            Icon::Scan,
                            "Scan for networks",
                            Target::Command(ScanWifi),
                            true,
                        ));
                    }
                    radios.children.push(controls);
                    if let Some(device) = &network.ethernet {
                        let mut ethernet = self.row(&p);
                        ethernet.children.push(self.label(&p, device, true));
                        ethernet.children.push(
                            self.button(
                                &p,
                                "Disconnect",
                                Target::Command(DisconnectEthernet),
                                true,
                            )
                            .class("device-action"),
                        );
                        radios.children.push(ethernet);
                    }
                    content.children.push(radios);

                    if network.wifi {
                        let mut nearby = self.stack(&p);
                        nearby.children.push(self.label(&p, "Nearby Wi-Fi", false));
                        if network.access_points.is_empty() {
                            nearby.children.push(self.label(
                                &p,
                                "No networks found. Scan to try again.",
                                true,
                            ));
                        }
                        for point in network.access_points {
                            let detail = if point.active {
                                "Connected"
                            } else if point.secured {
                                "Secured"
                            } else {
                                "Open"
                            };
                            let name = point.name.clone();
                            let signal = format!("{}%", point.strength);
                            let saved = network
                                .connections
                                .iter()
                                .find(|saved| !saved.wired && saved.name == point.name);
                            let row_icon = if point.secured {
                                Icon::Secured
                            } else {
                                Icon::Network
                            };
                            let target = if point.active {
                                Target::Command(DisconnectWifi)
                            } else if let Some(saved) = saved {
                                Target::Command(Connect {
                                    uuid: saved.uuid.clone(),
                                })
                            } else if point.personal {
                                Target::WifiPassword(point)
                            } else if point.secured {
                                Target::Command(OpenNetwork)
                            } else {
                                Target::Command(ConnectOpen { path: point.path })
                            };
                            let action = match &target {
                                Target::Command(DisconnectWifi) => "Disconnect",
                                Target::Command(OpenNetwork) => "Manage",
                                _ => "Connect",
                            };
                            let mut row = self.row(&p);
                            row.children.push(self.icon(row_icon));
                            let mut ssid = self.label(&p, &name, false).ellipsize(true);
                            ssid.style.text.wrap = TextWrap::None;
                            ssid.tooltip = Some(name.clone());
                            row.children.push(ssid);
                            let mut strength = self.label(&p, &signal, true);
                            strength.layout.width = Length::Px(42.);
                            row.children.push(strength);
                            let mut button =
                                self.button(&p, action, target, true).class("device-action");
                            button.layout.width = Length::Px(98.);
                            button.semantics.name =
                                Some(format!("{action} {name}, {detail}, {signal} signal"));
                            row.children.push(button);
                            nearby.children.push(row);
                        }
                        content.children.push(nearby);
                    }
                    if !network.connections.is_empty() {
                        let mut saved = self.stack(&p);
                        saved
                            .children
                            .push(self.label(&p, "Saved connections", false));
                        for connection in network.connections.into_iter().take(64) {
                            let mut row = self.row(&p);
                            let mut activate = self.button(
                                &p,
                                connection.name,
                                Target::Command(Connect {
                                    uuid: connection.uuid.clone(),
                                }),
                                connection.wired || network.wifi,
                            );
                            activate.layout.width = Length::Fill;
                            activate = activate.class("saved-connection").ellipsize(true);
                            row.children.push(activate);
                            if !connection.wired {
                                row.children.push(self.action_icon(
                                    &p,
                                    Icon::Clear,
                                    "Forget network",
                                    Target::Confirm(ForgetWifi {
                                        uuid: connection.uuid,
                                    }),
                                    true,
                                ));
                            }
                            saved.children.push(row);
                        }
                        content.children.push(saved);
                    }
                } else {
                    content
                        .children
                        .push(self.label(&p, "NetworkManager is unavailable.", true));
                }
                content.children.push(self.button(
                    &p,
                    "Manage networks ↗",
                    Target::Command(OpenNetwork),
                    true,
                ));
            }
            Page::Bluetooth => {
                use BluetoothAction::*;
                if let Some(powered) = self.state.bluetooth {
                    let mut controls = self.row(&p);
                    controls.children.push(self.action_icon(
                        &p,
                        Icon::Bluetooth,
                        if powered {
                            "Turn Bluetooth off"
                        } else {
                            "Turn Bluetooth on"
                        },
                        Target::Command(QuickSettingsCommand::SetBluetooth { enabled: !powered }),
                        !self.state.airplane_mode,
                    ));
                    controls.children.push(self.label(
                        &p,
                        if powered {
                            "Bluetooth on"
                        } else {
                            "Bluetooth off"
                        },
                        false,
                    ));
                    if powered {
                        controls.children.push(self.action_icon(
                            &p,
                            Icon::Scan,
                            "Scan for devices",
                            Target::Command(QuickSettingsCommand::DiscoverBluetooth),
                            true,
                        ));
                    }
                    content.children.push(controls);
                    if self.state.bluetooth_pairing {
                        content
                            .children
                            .push(self.label(&p, "Pairing device…", true));
                        content.children.push(self.button(
                            &p,
                            "Cancel pairing",
                            Target::Command(QuickSettingsCommand::RespondBluetooth {
                                accepted: false,
                                value: String::new(),
                            }),
                            true,
                        ));
                    } else if let Some(error) = self.state.bluetooth_pairing_error.clone() {
                        content.children.push(self.label(&p, error, true));
                    }
                    if powered {
                        for paired in [true, false] {
                            let mut group = self.stack(&p);
                            group.children.push(self.label(
                                &p,
                                if paired {
                                    "Paired devices"
                                } else {
                                    "Nearby devices"
                                },
                                false,
                            ));
                            let mut devices = self
                                .state
                                .bluetooth_devices
                                .clone()
                                .into_iter()
                                .filter(|device| device.paired == paired)
                                .peekable();
                            if devices.peek().is_none() {
                                group.children.push(self.label(
                                    &p,
                                    if paired {
                                        "No paired devices"
                                    } else {
                                        "Scan to find nearby devices"
                                    },
                                    true,
                                ));
                            }
                            for device in devices {
                                let detail = match (device.connected, device.battery) {
                                    (true, Some(percent)) => {
                                        format!("Connected · {percent}% battery")
                                    }
                                    (true, None) => "Connected".into(),
                                    _ if paired => "Disconnected".into(),
                                    _ => "Ready to pair".into(),
                                };
                                let mut info = self.stack(&p);
                                info.layout.gap = 2.;
                                info.children.push(self.label(&p, &device.name, false));
                                info.children.push(self.label(&p, detail, true));
                                let (operation, label) = if device.connected {
                                    (Disconnect, "Disconnect")
                                } else if paired {
                                    (Connect, "Connect")
                                } else {
                                    (Pair, "Pair")
                                };
                                let mut actions = self.row(&p);
                                actions.children.push(info);
                                let mut button = self
                                    .button(
                                        &p,
                                        label,
                                        Target::Command(QuickSettingsCommand::BluetoothDevice {
                                            path: device.path.clone(),
                                            operation,
                                        }),
                                        true,
                                    )
                                    .class("device-action");
                                button.layout.width = Length::Px(96.);
                                button.semantics.name = Some(format!("{label} {}", device.name));
                                actions.children.push(button);
                                if paired {
                                    actions.children.push(self.action_icon(
                                        &p,
                                        Icon::Clear,
                                        &format!("Remove {}", device.name),
                                        Target::Confirm(QuickSettingsCommand::BluetoothDevice {
                                            path: device.path,
                                            operation: Remove,
                                        }),
                                        true,
                                    ));
                                }
                                group.children.push(actions);
                            }
                            content.children.push(group);
                        }
                    }
                }
            }
            Page::Night => {
                content.children.push(self.button(
                    &p,
                    if self.night.enabled {
                        "Night Light · On"
                    } else {
                        "Night Light · Off"
                    },
                    Target::NightToggle,
                    true,
                ));
                content.children.push(self.label(
                    &p,
                    format!("Color temperature · {} K", self.night.temperature),
                    false,
                ));
                content.children.push(p.slider(
                    TEMPERATURE,
                    2500.0,
                    6500.0,
                    f64::from(self.night.temperature),
                    100.0,
                    true,
                ));
                content.children.push(self.button(
                    &p,
                    if self.night.start.is_some() {
                        "Schedule · Custom hours"
                    } else {
                        "Schedule · Manual"
                    },
                    Target::Schedule,
                    true,
                ));
                if let (Some(start), Some(end)) = (self.night.start, self.night.end) {
                    for (id, label, v) in [(START, "From", start), (END, "Until", end)] {
                        content.children.push(self.label(
                            &p,
                            format!("{label} · {}", clock(v)),
                            false,
                        ));
                        content
                            .children
                            .push(p.slider(id, 0.0, 1439.0, f64::from(v), 15.0, true))
                    }
                }
            }
            Page::Battery => {
                if let Some(b) = self.state.battery.clone() {
                    content.children.push(self.label(
                        &p,
                        format!("Battery · {}% · {}", b.percent, b.status),
                        false,
                    ));
                    content.children.push(self.label(
                        &p,
                        format!("Selected limit · {}%", self.limit),
                        false,
                    ));
                    content.children.push(p.slider(
                        LIMIT,
                        50.0,
                        100.0,
                        f64::from(self.limit),
                        1.0,
                        b.driver_limit.is_some()
                            && !matches!(self.charge_feedback, ChargeFeedback::Applying(_)),
                    ));
                    content.children.push(self.button(
                        &p,
                        if matches!(self.charge_feedback, ChargeFeedback::Applying(_)) {
                            "Applying…"
                        } else {
                            "Apply selected limit"
                        },
                        Target::ApplyLimit,
                        b.driver_limit.is_some()
                            && !matches!(self.charge_feedback, ChargeFeedback::Applying(_)),
                    ));
                    content.children.push(self.label(
                        &p,
                        "Applying may request administrator authentication. The driver report does not confirm physical charging behavior.",
                        true,
                    ));
                    if let Some(driver_limit) = b.driver_limit {
                        content.children.push(self.label(
                            &p,
                            format!("Driver-reported threshold · {driver_limit}%"),
                            true,
                        ));
                    } else {
                        content.children.push(self.label(
                            &p,
                            "No driver-reported threshold is available for custom limits.",
                            true,
                        ));
                    }
                    match b.charge_limit.as_ref() {
                        Some(limit) if !limit.supported => content.children.push(self.label(
                            &p,
                            "UPower charge-limit preset unsupported.",
                            true,
                        )),
                        Some(limit) if !limit.enabled => {
                            content
                                .children
                                .push(self.label(&p, "UPower preset disabled.", true))
                        }
                        Some(limit) => {
                            let preset = match (limit.start_threshold, limit.end_threshold) {
                                (Some(start), Some(end)) => {
                                    format!("Start at {start}%, stop at {end}%")
                                }
                                (None, Some(end)) => format!("Stop at {end}%"),
                                (Some(start), None) => format!("Start at {start}%"),
                                (None, None) => "threshold not reported".into(),
                            };
                            content.children.push(self.label(
                                &p,
                                format!("UPower preset active · {preset}"),
                                true,
                            ));
                            content.children.push(self.label(
                                &p,
                                "Applying a custom limit disables the UPower preset.",
                                true,
                            ));
                        }
                        None => content.children.push(self.label(
                            &p,
                            "UPower charge-limit state is unavailable.",
                            true,
                        )),
                    }
                    let feedback = match &self.charge_feedback {
                        ChargeFeedback::Idle => None,
                        ChargeFeedback::Applying(percent) => Some(format!(
                            "Applying {percent}% limit… Complete authentication if requested."
                        )),
                        ChargeFeedback::Applied(percent) => {
                            Some(format!("Driver accepted the requested {percent}% limit."))
                        }
                        ChargeFeedback::Failed(error) => {
                            Some(format!("Could not update charge-limit state: {error}"))
                        }
                    };
                    if let Some(feedback) = feedback {
                        content.children.push(self.label(&p, feedback, false));
                    }
                }
            }
        }

        if let Some(error) = self.error.clone() {
            content
                .children
                .push(self.label(&p, error.chars().take(250).collect::<String>(), true))
        }
        if !self.state.errors.is_empty() {
            content.children.push(
                self.label(
                    &p,
                    self.state
                        .errors
                        .join("\n")
                        .chars()
                        .take(600)
                        .collect::<String>(),
                    true,
                ),
            )
        }
        scroll.children.push(content);
        panel.children.push(scroll);
        root.children.push(panel);
        let mut dialog = p
            .element(CONFIRMATION, Widget::Popup { modal: true })
            .layout(Layout {
                width: Length::Px((self.size[0] - 24.0).clamp(1.0, 340.0)),
                padding: 16.0,
                gap: 12.0,
                ..Default::default()
            });
        dialog.visible = self.has_dialog();
        dialog = dialog.class("quick-settings-dialog");
        dialog.component = Some(ComponentKind::Card);
        dialog.style.background = None;
        if let Some(prompt) = self.state.bluetooth_prompt.clone() {
            let (heading, description, entry, confirm) = match prompt.kind {
                BluetoothPromptKind::Confirm(code) => (
                    "Confirm Bluetooth passkey",
                    format!("Check that the other device shows {code}."),
                    false,
                    true,
                ),
                BluetoothPromptKind::Display(code) => (
                    "Bluetooth pairing",
                    format!("Enter {code} on the other device."),
                    false,
                    false,
                ),
                BluetoothPromptKind::Pin => (
                    "Enter Bluetooth PIN",
                    "Enter the PIN for the other device.".to_owned(),
                    true,
                    true,
                ),
                BluetoothPromptKind::Passkey => (
                    "Enter Bluetooth passkey",
                    "Enter the six digits shown on the other device.".to_owned(),
                    true,
                    true,
                ),
                BluetoothPromptKind::Authorize => (
                    "Allow Bluetooth pairing?",
                    "Allow this device to pair with Knave?".to_owned(),
                    false,
                    true,
                ),
            };
            dialog.children.push(self.label(&p, heading, false));
            dialog.children.push(self.label(&p, description, true));
            if entry {
                dialog.children.push(p.button(
                    WIFI_PASSWORD.0,
                    "•".repeat(self.wifi_password.chars().count()),
                    true,
                ));
            }
            let mut actions = self.row(&p);
            actions
                .children
                .push(p.button(CANCEL_CONFIRMATION, "Cancel", true));
            if confirm {
                let mut action = p.button(CONFIRM_ACTION, "Confirm", self.valid_pairing_input());
                action = action.class("quick-settings-confirm");
                actions.children.push(action);
            }
            dialog.children.push(actions);
        } else if let Some(name) = self
            .state
            .wifi_password_prompt
            .clone()
            .or_else(|| self.wifi_prompt.as_ref().map(|point| point.name.clone()))
        {
            dialog
                .children
                .push(self.label(&p, format!("Connect to {name}"), false));
            dialog.children.push(self.label(&p, "Wi-Fi password", true));
            let mut field = p.button(
                WIFI_PASSWORD.0,
                "•".repeat(self.wifi_password.chars().count()),
                true,
            );
            field.tooltip = Some("Wi-Fi password".into());
            dialog.children.push(field);
            let mut actions = self.row(&p);
            actions
                .children
                .push(p.button(CANCEL_CONFIRMATION, "Cancel", true));
            let mut connect = p.button(CONFIRM_ACTION, "Connect", self.wifi_password.len() >= 8);
            connect = connect.class("quick-settings-confirm");
            actions.children.push(connect);
            dialog.children.push(actions);
        } else if let Some(command) = self.confirmation.clone() {
            let (title, body, action) = match command {
                QuickSettingsCommand::BluetoothDevice {
                    operation: BluetoothAction::Remove,
                    ..
                } => (
                    "Remove Bluetooth device?",
                    "Pair the device again to reconnect.",
                    "Remove device",
                ),
                QuickSettingsCommand::ForgetWifi { .. } => (
                    "Forget Wi-Fi network?",
                    "Connecting again may require the network password.",
                    "Forget network",
                ),
                QuickSettingsCommand::Suspend => {
                    ("Suspend?", "Put the computer to sleep?", "Suspend")
                }
                QuickSettingsCommand::Logout => {
                    ("Log out?", "Unsaved work may be lost.", "Log out")
                }
                QuickSettingsCommand::Reboot => {
                    ("Restart?", "Unsaved work may be lost.", "Restart")
                }
                _ => ("Shut down?", "Unsaved work may be lost.", "Shut down"),
            };
            dialog.children.push(self.label(&p, title, false));
            dialog.children.push(self.label(&p, body, true));
            let mut actions = self.row(&p);
            actions
                .children
                .push(p.button(CANCEL_CONFIRMATION, "Cancel", true));
            let mut confirm = p.button(CONFIRM_ACTION, action, true);
            confirm = confirm.class("quick-settings-confirm");
            actions.children.push(confirm);
            dialog.children.push(actions);
        }
        root.children.push(dialog);
        knave_shell_ui::styles::root(root, self.theme)
    }
}

#[cfg(test)]
mod icon_tests {
    use super::*;
    #[test]
    fn user_theme_icon_color_updates_and_invalid_css_is_atomic() {
        let mut app = QuickSettings::new();
        app.theme_policy_changed(Theme::Light.into(), "icon { color: #123456; }")
            .expect("valid user icon color");
        assert_eq!(app.icon_color, Color::rgba(0x12, 0x34, 0x56, 255));
        assert_eq!(app.scene.theme(), Theme::Light);

        assert!(
            app.theme_policy_changed(Theme::Dark.into(), "icon { color: invalid; }")
                .is_err()
        );
        assert_eq!(app.icon_color, Color::rgba(0x12, 0x34, 0x56, 255));
        assert_eq!(app.scene.theme(), Theme::Light);
    }

    #[test]
    fn battery_fill_and_cache_follow_real_charge_state() {
        assert_eq!(battery_fill_width(0), 0.0);
        assert_eq!(battery_fill_width(100), 11.0);
        assert_eq!(battery_fill_width(255), 11.0);
        let color = text_color(Theme::Dark.into(), "").expect("default theme is valid");
        let empty = battery_image(0, "Not charging", color);
        let full = battery_image(100, "Not charging", color);
        let charging = battery_image(100, "Charging", color);
        let filled_columns = |image: &UiImage| {
            (6..17)
                .filter(|x| image.pixels()[(12 * 24 + x) * 4 + 3] > 0)
                .count()
        };
        assert_eq!(
            empty.cache_key(),
            battery_image(0, "Not charging", color).cache_key()
        );
        assert_eq!(filled_columns(&empty), 0);
        assert_eq!(filled_columns(&full), 11);
        assert_ne!(empty.pixels(), full.pixels());
        assert_ne!(full.pixels(), charging.pixels());
    }

    #[test]
    fn monochrome_policy_tints_shell_icons_neutrally() {
        let policy = ThemePolicy::new(Theme::Dark, Contrast::High, Chroma::Monochrome);
        let color = text_color(policy, "").expect("bundled monochrome policy is valid");
        assert_eq!(color.red, color.green);
        assert_eq!(color.green, color.blue);
    }
}
