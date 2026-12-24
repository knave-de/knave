//! Complete status bar presentation shared by desktop and overview hosts.
use crate::{DisplayList, UiScene};
use knave_desktop_api::{
    DesktopSnapshot,
    notifications::NotificationSnapshot,
    plugin_bar::{Group, Item},
};
use knave_ui::{
    Color, Rect, TextStyle,
    toolkit::{
        ButtonVariant, Element, ElementId, Flow, Layout, Length, Scene as ToolkitScene, TextLayout,
        TextMeasurer, Widget,
    },
};

pub const STATUS_BAR_HEIGHT: f32 = 36.0;

const EDGE: f32 = 8.0;
const GROUP_GAP: f32 = 6.0;
const WORKSPACE_WIDTH: f32 = 22.0;
const WORKSPACE_GAP: f32 = 3.0;
const APPLET_PITCH: f32 = 25.0;
const APPLET_WIDTH: f32 = 22.0;
const BELL_WIDTH: f32 = 28.0;

/// Presentation data only; D-Bus endpoints remain owned by the tray worker.
#[derive(Clone, Debug, PartialEq)]
pub struct Applet {
    pub id: u64,
    pub title: String,
    pub image: Option<knave_ui::UiImage>,
    pub attention: bool,
}

/// Shell-resolved presentation of a plugin contribution.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginItem {
    pub item: Item,
    pub image: Option<knave_ui::UiImage>,
}

/// Which workspace a status bar marks as current.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CurrentWorkspace<'a> {
    /// The keyboard-focused workspace, for bars shown on the focused output.
    Focused,
    /// The workspace displayed on the bar's own output. An unknown output
    /// marks no workspace rather than guessing from keyboard focus.
    Output(Option<&'a str>, Option<knave_desktop_api::WindowId>),
}

impl CurrentWorkspace<'_> {
    /// Resolve the title and icon together, retaining local focus when another output takes input.
    pub fn window(self, snapshot: &DesktopSnapshot) -> Option<&knave_desktop_api::WindowSummary> {
        let workspace = snapshot.workspaces.iter().find(|w| self.matches(w))?;
        let mut windows = snapshot
            .windows
            .iter()
            .filter(|w| !w.minimized && w.workspace == workspace.workspace);
        if workspace.active {
            return windows.find(|w| w.focused);
        }
        let Self::Output(_, remembered) = self else {
            return None;
        };
        // A restarted bar has no focus history. Only infer a window when unambiguous.
        windows
            .clone()
            .find(|w| w.fullscreen)
            .or_else(|| windows.clone().find(|w| Some(w.id) == remembered))
            .or_else(|| {
                let only = windows.next()?;
                windows.next().is_none().then_some(only)
            })
    }

    fn matches(self, workspace: &knave_desktop_api::WorkspaceSummary) -> bool {
        match self {
            Self::Focused => workspace.active,
            Self::Output(output, _) => output.is_some() && workspace.output.as_deref() == output,
        }
    }
}

pub struct StatusBar {
    status: crate::status_icons::SystemStatus,
    pub scene: UiScene,
    pub display: DisplayList,
    toolkit_scene: ToolkitScene,
    toolkit_root: Element,
    size: [f32; 2],
}

impl StatusBar {
    /// Apply the selected bundled toolkit palette to the widgets in this bar.
    pub fn set_theme(
        &mut self,
        theme: knave_ui::toolkit::Theme,
    ) -> Result<(), knave_ui::toolkit::StylesheetError> {
        let mut policy = self.scene.theme_policy();
        policy.scheme = theme;
        let css = self.toolkit_scene.user_theme_stylesheet().to_owned();
        self.set_user_policy(policy, &css)
    }

    /// Apply the shell theme and user theme CSS while retaining any bar-level overrides.
    pub fn set_user_theme(
        &mut self,
        theme: knave_ui::toolkit::Theme,
        css: &str,
    ) -> Result<(), knave_ui::toolkit::StylesheetError> {
        self.set_user_policy(
            knave_ui::toolkit::ThemePolicy::new(
                theme,
                knave_ui::toolkit::Contrast::Standard,
                knave_ui::toolkit::Chroma::FullColor,
            ),
            css,
        )
    }

    pub fn set_user_policy(
        &mut self,
        policy: knave_ui::toolkit::ThemePolicy,
        css: &str,
    ) -> Result<(), knave_ui::toolkit::StylesheetError> {
        self.toolkit_scene
            .replace(crate::styles::root(
                self.toolkit_root.clone(),
                policy.scheme,
            ))
            .expect("status bar element identities are unique");
        self.toolkit_scene
            .set_theme_policy_stylesheets(policy, crate::styles::STYLESHEET, css)?;
        self.scene.set_theme_policy(policy);
        self.refresh_toolkit_output();
        Ok(())
    }

    /// Apply a replacement stylesheet to the standard toolkit widgets in this bar.
    pub fn set_stylesheet(
        &mut self,
        source: &str,
    ) -> Result<(), knave_ui::toolkit::StylesheetError> {
        self.toolkit_scene.set_stylesheet(source)?;
        self.refresh_toolkit_output();
        Ok(())
    }

    fn refresh_toolkit_output(&mut self) {
        let mut metrics = StatusTextMetrics;
        self.toolkit_scene.layout(self.size, &mut metrics);
        for (index, target) in self.scene.targets.iter_mut().enumerate() {
            if let Some(bounds) = self.toolkit_scene.bounds(ElementId(50_000 + index as u64)) {
                target.bounds = bounds;
            }
        }
        self.display = self
            .toolkit_scene
            .display_list(self.size, &mut metrics)
            .clone();
        let icon_colors = [40_000, 40_001, 40_002].map(|id| {
            self.toolkit_scene
                .computed_style(ElementId(60_000 + id))
                .map_or(Color::TEXT, |style| style.style.text.color)
        });
        let status_icons = [
            crate::status_icons::bell(),
            self.status.network(),
            self.status.audio(),
        ];
        let brand_source = crate::brand::image();
        let themed_brand = crate::brand::image_for(self.scene.theme_policy());
        for command in &mut self.display.commands {
            let knave_ui::DisplayCommand::Image { image, .. } = command else {
                continue;
            };
            if let Some(color) = status_icons
                .iter()
                .zip(icon_colors)
                .find_map(|(source, color)| {
                    source
                        .as_ref()
                        .filter(|source| source.cache_key() == image.cache_key())
                        .map(|_| color)
                })
            {
                *image = crate::status_icons::tint(image, color);
            } else if brand_source
                .as_ref()
                .is_some_and(|source| source.cache_key() == image.cache_key())
                && let Some(replacement) = &themed_brand
            {
                *image = replacement.clone();
            }
        }
        self.display.revision = self.scene.revision();
    }
}

use knave_config::bar::{BarClockFormat, BarConfig, BarModule, BarSystemItem, BarWorkspacesShow};
impl StatusBar {
    pub fn new(
        revision: u64,
        width: f32,
        height: f32,
        desktop: Option<&DesktopSnapshot>,
        notifications_enabled: bool,
        notifications: Option<&NotificationSnapshot>,
        applets: &[Applet],
    ) -> Self {
        Self::with_focused_icon(
            revision,
            width,
            height,
            desktop,
            notifications_enabled,
            notifications,
            applets,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_focused_icon(
        revision: u64,
        width: f32,
        height: f32,
        desktop: Option<&DesktopSnapshot>,
        notifications_enabled: bool,
        notifications: Option<&NotificationSnapshot>,
        applets: &[Applet],
        focused_icon: Option<&knave_ui::UiImage>,
    ) -> Self {
        Self::with_current_workspace(
            revision,
            width,
            height,
            desktop,
            notifications_enabled,
            notifications,
            applets,
            focused_icon,
            CurrentWorkspace::Focused,
            Default::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_current_workspace(
        revision: u64,
        width: f32,
        height: f32,
        desktop: Option<&DesktopSnapshot>,
        notifications_enabled: bool,
        notifications: Option<&NotificationSnapshot>,
        applets: &[Applet],
        focused_icon: Option<&knave_ui::UiImage>,
        current: CurrentWorkspace<'_>,
        status: crate::status_icons::SystemStatus,
    ) -> Self {
        Self::with_config(
            revision,
            width,
            height,
            desktop,
            notifications_enabled,
            notifications,
            applets,
            focused_icon,
            current,
            status,
            &BarConfig::default(),
        )
    }

    /// Compose the bar from the typed `[shell.bar]` module layout.
    #[allow(clippy::too_many_arguments)]
    pub fn with_config(
        revision: u64,
        width: f32,
        height: f32,
        desktop: Option<&DesktopSnapshot>,
        notifications_enabled: bool,
        notifications: Option<&NotificationSnapshot>,
        applets: &[Applet],
        focused_icon: Option<&knave_ui::UiImage>,
        current: CurrentWorkspace<'_>,
        status: crate::status_icons::SystemStatus,
        config: &BarConfig,
    ) -> Self {
        Self::with_plugins(
            revision,
            width,
            height,
            desktop,
            notifications_enabled,
            notifications,
            applets,
            focused_icon,
            current,
            status,
            config,
            &[],
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_plugins(
        revision: u64,
        width: f32,
        height: f32,
        desktop: Option<&DesktopSnapshot>,
        notifications_enabled: bool,
        notifications: Option<&NotificationSnapshot>,
        applets: &[Applet],
        focused_icon: Option<&knave_ui::UiImage>,
        current: CurrentWorkspace<'_>,
        status: crate::status_icons::SystemStatus,
        config: &BarConfig,
        plugins: &[PluginItem],
        hovered: Option<u64>,
    ) -> Self {
        let metrics = Metrics::new(height);
        let focus = desktop.and_then(|snapshot| current.window(snapshot));
        let title = focus
            .map(|window| window.title.replace(['\n', '\r'], " "))
            .filter(|title| !title.is_empty());
        let has_focus_content = focus.is_some() && (title.is_some() || focused_icon.is_some());
        let plan = plan_layout(&LayoutInput {
            width,
            desktop,
            current,
            notifications_enabled,
            applet_count: applets.len(),
            has_focus_content,
            has_icon: focused_icon.is_some(),
            has_title: title.is_some(),
            config,
        });

        let mut scene = UiScene::bar_background(revision, width, height);
        let mut painter = Painter {
            scene: &mut scene,
            metrics,
            config,
            status,
        };
        for placed in &plan.placed {
            match placed.module {
                BarModule::Launcher => painter.launcher(placed.x),
                BarModule::Workspaces => {
                    painter.workspaces(placed.x, placed.width, &plan.workspaces)
                }
                BarModule::WindowTitle => {
                    if let Some(layout) = plan.title {
                        painter.window_title(placed.x, layout, focused_icon, title.as_deref());
                    }
                }
                BarModule::Clock => {
                    if let Some(kind) = plan.clock {
                        painter.clock(placed.x, placed.width, kind);
                    }
                }
                BarModule::Tray => {
                    painter.tray(placed.x, placed.width, &applets[..plan.tray_count])
                }
                BarModule::Notifications => painter.notifications(placed.x, notifications),
                BarModule::System => painter.system(placed.x, placed.width),
                BarModule::Battery
                | BarModule::Bluetooth
                | BarModule::Microphone
                | BarModule::Brightness
                | BarModule::Power => painter.standalone(placed.module, placed.x, placed.width),
            }
        }

        painter.plugins(width, &plan.placed, plugins, hovered);

        // Islands paint below every action and content node.
        let mut island_nodes = Vec::new();
        scene.nodes.retain(|node| {
            if is_island_node(node) {
                island_nodes.push(node.clone());
                false
            } else {
                true
            }
        });
        scene.nodes.splice(1..1, island_nodes);
        scene.brand_node_indices = scene
            .nodes
            .iter()
            .position(|node| matches!(node, crate::UiNode::Image { id, .. } if id.0 == 3))
            .into_iter()
            .collect();

        let theme = knave_ui::toolkit::Theme::Dark;
        let toolkit_root = build_toolkit_root(&scene, desktop, current, config.position);
        let toolkit_scene = build_toolkit_scene(toolkit_root.clone(), theme);
        let mut result = Self {
            status,
            scene,
            display: DisplayList::new(revision, Color::BACKGROUND),
            toolkit_scene,
            toolkit_root,
            size: [width, height],
        };
        result.refresh_toolkit_output();
        result
    }
}

const LAUNCHER_WIDTH: f32 = 28.0;
const WORKSPACE_MIN_WIDTH: f32 = 8.0 + WORKSPACE_WIDTH;
const MIN_TITLE_WIDTH: f32 = 34.0;
const SYSTEM_PADDING: f32 = 5.0;
const SYSTEM_ITEM_GAP: f32 = 6.0;
const STANDALONE_PADDING: f32 = 6.0;
const MODULE_COUNT: usize = 12;

/// Vertical placement derived from the configured bar height; 36 px reproduces the default bar.
#[derive(Clone, Copy, Debug)]
struct Metrics {
    bar_h: f32,
    island_y: f32,
    island_h: f32,
    icon_y: f32,
    brand_size: f32,
    brand_y: f32,
    ws_btn_y: f32,
    ws_btn_h: f32,
}

impl Metrics {
    fn new(height: f32) -> Self {
        let bar_h = if height.is_finite() {
            height.max(24.0)
        } else {
            STATUS_BAR_HEIGHT
        };
        let island_h = (bar_h - 8.0).clamp(18.0, 44.0);
        let island_y = ((bar_h - island_h) / 2.0).floor();
        let brand_size = (island_h - 6.0).clamp(16.0, 22.0);
        let ws_btn_h = (island_h - 6.0).clamp(16.0, 28.0);
        Self {
            bar_h,
            island_y,
            island_h,
            icon_y: ((bar_h - 16.0) / 2.0).floor(),
            brand_size,
            brand_y: ((bar_h - brand_size) / 2.0).floor(),
            ws_btn_y: island_y + ((island_h - ws_btn_h) / 2.0).floor(),
            ws_btn_h,
        }
    }
}

fn module_index(module: BarModule) -> usize {
    match module {
        BarModule::Launcher => 0,
        BarModule::Workspaces => 1,
        BarModule::WindowTitle => 2,
        BarModule::Clock => 3,
        BarModule::Tray => 4,
        BarModule::Notifications => 5,
        BarModule::System => 6,
        BarModule::Battery => 7,
        BarModule::Bluetooth => 8,
        BarModule::Microphone => 9,
        BarModule::Brightness => 10,
        BarModule::Power => 11,
    }
}

fn system_item_width(item: BarSystemItem) -> f32 {
    match item {
        BarSystemItem::Network | BarSystemItem::Volume => 16.0,
        BarSystemItem::Battery => 58.0,
        BarSystemItem::Bluetooth => 40.0,
        BarSystemItem::Microphone => 58.0,
        BarSystemItem::Brightness => 52.0,
    }
}

fn system_width(items: &[BarSystemItem]) -> f32 {
    if items.is_empty() {
        return 0.0;
    }
    SYSTEM_PADDING * 2.0
        + items.iter().copied().map(system_item_width).sum::<f32>()
        + SYSTEM_ITEM_GAP * (items.len() - 1) as f32
}

fn standalone_text_width(module: BarModule) -> f32 {
    match module {
        BarModule::Battery => 58.0,
        BarModule::Bluetooth => 40.0,
        BarModule::Microphone => 58.0,
        BarModule::Brightness => 52.0,
        _ => 26.0,
    }
}

/// Width of modules that never shrink; flexible modules return `None`.
fn fixed_width(module: BarModule, config: &BarConfig) -> Option<f32> {
    match module {
        BarModule::Launcher => Some(LAUNCHER_WIDTH),
        BarModule::Notifications => Some(BELL_WIDTH),
        BarModule::System => Some(system_width(&config.system.items)),
        BarModule::Battery
        | BarModule::Bluetooth
        | BarModule::Microphone
        | BarModule::Brightness
        | BarModule::Power => Some(standalone_text_width(module) + STANDALONE_PADDING * 2.0),
        BarModule::Workspaces | BarModule::WindowTitle | BarModule::Clock | BarModule::Tray => None,
    }
}

fn tray_width(count: usize) -> f32 {
    8.0 + count as f32 * APPLET_WIDTH + count.saturating_sub(1) as f32 * WORKSPACE_GAP
}

fn tray_capacity(room: f32) -> usize {
    // A tray island of n applets is 25n + 5 px wide.
    (((room - 5.0) / APPLET_PITCH).floor().max(0.0)) as usize
}

fn workspace_capacity(room: f32) -> usize {
    (((room - 8.0 + WORKSPACE_GAP) / (WORKSPACE_WIDTH + WORKSPACE_GAP))
        .floor()
        .max(0.0)) as usize
}

fn workspaces_width(count: usize) -> f32 {
    8.0 + count as f32 * WORKSPACE_WIDTH + count.saturating_sub(1) as f32 * WORKSPACE_GAP
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TitleLayout {
    width: f32,
    text_offset: f32,
    text_width: f32,
}

fn title_layout(available: f32, has_icon: bool, has_title: bool) -> Option<TitleLayout> {
    if available < MIN_TITLE_WIDTH || !(has_icon || has_title) {
        return None;
    }
    let text_offset = 6.0 + if has_icon { 16.0 + 7.0 } else { 0.0 };
    let max_text = if has_icon { 203.0 } else { 226.0 };
    let text_width = (available - text_offset - 6.0).clamp(0.0, max_text);
    let content_right = if has_title && text_width > 0.0 {
        text_offset + text_width
    } else if has_icon {
        6.0 + 16.0
    } else {
        6.0
    };
    Some(TitleLayout {
        width: (content_right + 6.0).max(28.0).min(available),
        text_offset,
        text_width,
    })
}

struct LayoutInput<'a> {
    width: f32,
    desktop: Option<&'a DesktopSnapshot>,
    current: CurrentWorkspace<'a>,
    notifications_enabled: bool,
    applet_count: usize,
    has_focus_content: bool,
    has_icon: bool,
    has_title: bool,
    config: &'a BarConfig,
}

#[derive(Clone, Copy, Debug)]
struct Placed {
    module: BarModule,
    x: f32,
    width: f32,
}

struct LayoutPlan<'a> {
    placed: Vec<Placed>,
    workspaces: Vec<&'a knave_desktop_api::WorkspaceSummary>,
    tray_count: usize,
    clock: Option<ClockText>,
    title: Option<TitleLayout>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

/// Allocate widths in priority order so lower-priority modules yield first:
/// fixed side modules, tray, workspaces, side clock, center group, then the
/// window title. Side groups pack toward their edge; the center stays centered.
fn plan_layout<'a>(input: &LayoutInput<'a>) -> LayoutPlan<'a> {
    let config = input.config;
    let width = input.width;
    let mut seen = [false; MODULE_COUNT];
    let mut take = |list: &[BarModule]| -> Vec<BarModule> {
        list.iter()
            .copied()
            .filter(|module| !std::mem::replace(&mut seen[module_index(*module)], true))
            .filter(|module| match module {
                BarModule::Notifications => input.notifications_enabled,
                BarModule::System => !config.system.items.is_empty(),
                _ => true,
            })
            .collect()
    };
    let mut left = take(&config.left);
    let center = take(&config.center);
    let mut right = take(&config.right);

    let mut widths = [0.0f32; MODULE_COUNT];
    // Cursors include one trailing gap so each module consumes `gap + width`.
    let mut left_cursor = EDGE - GROUP_GAP;
    let mut right_cursor = width - EDGE + GROUP_GAP;

    let mut keep = left.len();
    for (index, module) in left.iter().enumerate() {
        if let Some(w) = fixed_width(*module, config) {
            if left_cursor + GROUP_GAP + w > width - EDGE {
                keep = index;
                break;
            }
            left_cursor += GROUP_GAP + w;
            widths[module_index(*module)] = w;
        }
    }
    left.truncate(keep);

    let mut first_kept = 0;
    for index in (0..right.len()).rev() {
        if let Some(w) = fixed_width(right[index], config) {
            let x = right_cursor - GROUP_GAP - w;
            if x < left_cursor + GROUP_GAP {
                first_kept = index + 1;
                break;
            }
            right_cursor = x;
            widths[module_index(right[index])] = w;
        }
    }
    right.drain(..first_kept);

    let side_of = |module: BarModule, left: &[BarModule], right: &[BarModule]| {
        if left.contains(&module) {
            Some(Side::Left)
        } else if right.contains(&module) {
            Some(Side::Right)
        } else {
            None
        }
    };
    let consume = |side: Side, w: f32, left_cursor: &mut f32, right_cursor: &mut f32| match side {
        Side::Left => *left_cursor += GROUP_GAP + w,
        Side::Right => *right_cursor -= GROUP_GAP + w,
    };

    let workspace_side = side_of(BarModule::Workspaces, &left, &right);
    let reserve = if workspace_side.is_some() {
        WORKSPACE_MIN_WIDTH + GROUP_GAP
    } else {
        0.0
    };
    let wanted_applets = input.applet_count.min(config.tray.max_visible);

    let mut tray_count = 0;
    if let Some(side) = side_of(BarModule::Tray, &left, &right) {
        let budget = right_cursor - left_cursor - GROUP_GAP;
        let count = wanted_applets.min(tray_capacity(budget - reserve - GROUP_GAP));
        if count > 0 {
            tray_count = count;
            widths[module_index(BarModule::Tray)] = tray_width(count);
            consume(side, tray_width(count), &mut left_cursor, &mut right_cursor);
        }
    }

    let mut workspaces = Vec::new();
    if let Some(side) = workspace_side {
        let room = (right_cursor - GROUP_GAP) - (left_cursor + GROUP_GAP);
        workspaces = visible_workspaces(
            input.desktop,
            input.current,
            workspace_capacity(room),
            config.workspaces.show,
        );
        if !workspaces.is_empty() {
            let w = workspaces_width(workspaces.len());
            widths[module_index(BarModule::Workspaces)] = w;
            consume(side, w, &mut left_cursor, &mut right_cursor);
        }
    }

    let mut clock = None;
    if let Some(side) = side_of(BarModule::Clock, &left, &right) {
        let budget = right_cursor - left_cursor - GROUP_GAP;
        if let Some(kind) = clock_candidates(config.clock.format)
            .iter()
            .copied()
            .find(|kind| kind.width() + GROUP_GAP <= budget)
        {
            clock = Some(kind);
            widths[module_index(BarModule::Clock)] = kind.width();
            consume(side, kind.width(), &mut left_cursor, &mut right_cursor);
        }
    }

    let mut title = None;
    let region_left = left_cursor + GROUP_GAP;
    let region_right = right_cursor - GROUP_GAP;
    let mut center_span: Option<(f32, f32)> = None;
    let mut center_placed = Vec::new();
    if center == [BarModule::Clock] {
        if let Some((rect, kind)) = clock_slot_for(
            width,
            region_left,
            region_right,
            clock_candidates(config.clock.format),
            STATUS_BAR_HEIGHT,
        ) {
            clock = Some(kind);
            center_span = Some((rect.x, rect.width));
            center_placed.push(Placed {
                module: BarModule::Clock,
                x: rect.x,
                width: rect.width,
            });
        }
    } else if !center.is_empty() {
        let region_width = (region_right - region_left).max(0.0);
        let mut chosen: Vec<(BarModule, f32)> = Vec::new();
        let used = |chosen: &[(BarModule, f32)]| {
            chosen.iter().map(|(_, w)| *w).sum::<f32>()
                + GROUP_GAP * chosen.len().saturating_sub(1) as f32
        };
        let remaining = |chosen: &[(BarModule, f32)]| {
            region_width - used(chosen) - if chosen.is_empty() { 0.0 } else { GROUP_GAP }
        };
        for module in &center {
            if let Some(w) = fixed_width(*module, config)
                && w <= remaining(&chosen)
            {
                chosen.push((*module, w));
            }
        }
        for module in [BarModule::Tray, BarModule::Workspaces, BarModule::Clock] {
            if !center.contains(&module) {
                continue;
            }
            let room = remaining(&chosen);
            let w = match module {
                BarModule::Tray => {
                    tray_count = wanted_applets.min(tray_capacity(room));
                    (tray_count > 0).then(|| tray_width(tray_count))
                }
                BarModule::Workspaces => {
                    workspaces = visible_workspaces(
                        input.desktop,
                        input.current,
                        workspace_capacity(room),
                        config.workspaces.show,
                    );
                    (!workspaces.is_empty()).then(|| workspaces_width(workspaces.len()))
                }
                _ => clock_candidates(config.clock.format)
                    .iter()
                    .copied()
                    .find(|kind| kind.width() <= room)
                    .map(|kind| {
                        clock = Some(kind);
                        kind.width()
                    }),
            };
            if let Some(w) = w {
                chosen.push((module, w));
            }
        }
        if center.contains(&BarModule::WindowTitle)
            && input.has_focus_content
            && let Some(layout) = title_layout(remaining(&chosen), input.has_icon, input.has_title)
        {
            title = Some(layout);
            chosen.push((BarModule::WindowTitle, layout.width));
        }
        let total = used(&chosen);
        if !chosen.is_empty() {
            let x = ((width - total) / 2.0)
                .floor()
                .min(region_right - total)
                .max(region_left);
            center_span = Some((x, total));
            let mut cursor = x;
            for module in &center {
                if let Some((_, w)) = chosen.iter().find(|(m, _)| m == module) {
                    center_placed.push(Placed {
                        module: *module,
                        x: cursor,
                        width: *w,
                    });
                    cursor += *w + GROUP_GAP;
                }
            }
        }
    }

    if let Some(side) = side_of(BarModule::WindowTitle, &left, &right)
        && input.has_focus_content
    {
        let (start, end) = match (side, center_span) {
            (Side::Left, Some((x, _))) => (region_left, x - GROUP_GAP),
            (Side::Right, Some((x, w))) => (x + w + GROUP_GAP, region_right),
            _ => (region_left, region_right),
        };
        if let Some(layout) = title_layout(end - start, input.has_icon, input.has_title) {
            title = Some(layout);
            widths[module_index(BarModule::WindowTitle)] = layout.width;
        }
    }

    let mut placed = Vec::new();
    let mut x = EDGE;
    for module in &left {
        let w = widths[module_index(*module)];
        if w > 0.0 {
            placed.push(Placed {
                module: *module,
                x,
                width: w,
            });
            x += w + GROUP_GAP;
        }
    }
    placed.extend(center_placed);
    let right_present: Vec<_> = right
        .iter()
        .map(|module| (*module, widths[module_index(*module)]))
        .filter(|(_, w)| *w > 0.0)
        .collect();
    let right_total = right_present.iter().map(|(_, w)| *w).sum::<f32>()
        + GROUP_GAP * right_present.len().saturating_sub(1) as f32;
    let mut x = width - EDGE - right_total;
    for (module, w) in right_present {
        placed.push(Placed {
            module,
            x,
            width: w,
        });
        x += w + GROUP_GAP;
    }
    LayoutPlan {
        placed,
        workspaces,
        tray_count,
        clock,
        title,
    }
}

struct Painter<'s> {
    scene: &'s mut UiScene,
    metrics: Metrics,
    config: &'s BarConfig,
    status: crate::status_icons::SystemStatus,
}

impl Painter<'_> {
    fn island(&mut self, id: u64, x: f32, width: f32) -> Rect {
        let bounds = Rect::new(x, self.metrics.island_y, width, self.metrics.island_h);
        self.scene.push(crate::UiNode::Panel {
            id: crate::NodeId(id),
            bounds,
            color: Color::rgba(0, 0, 0, 0),
        });
        bounds
    }

    fn icon(&mut self, id: u64, x: f32, image: knave_ui::UiImage) {
        self.scene.push(crate::UiNode::Image {
            id: crate::NodeId(id),
            bounds: Rect::new(x, self.metrics.icon_y, 16.0, 16.0),
            image,
        });
    }

    fn label(&mut self, id: u64, x: f32, width: f32, text: String) {
        self.scene.push(crate::UiNode::Label {
            id: crate::NodeId(id),
            bounds: Rect::new(x, 0.0, width, self.metrics.bar_h),
            color: Color::TEXT,
            text,
        });
    }

    fn launcher(&mut self, x: f32) {
        let bounds = self.island(4_000, x, LAUNCHER_WIDTH);
        self.scene.target(bounds, crate::UiAction::OpenOverview);
        // The icon-only Knave mark opens the Overview; no wordmark is painted.
        if let Some(image) = crate::brand::image() {
            let size = self.metrics.brand_size;
            self.scene.push(crate::UiNode::Image {
                id: crate::NodeId(3),
                bounds: Rect::new(
                    x + (LAUNCHER_WIDTH - size) / 2.0,
                    self.metrics.brand_y,
                    size,
                    size,
                ),
                image,
            });
        }
    }

    fn workspaces(
        &mut self,
        x: f32,
        width: f32,
        workspaces: &[&knave_desktop_api::WorkspaceSummary],
    ) {
        for (index, workspace) in workspaces.iter().enumerate() {
            let bounds = Rect::new(
                x + 4.0 + index as f32 * (WORKSPACE_WIDTH + WORKSPACE_GAP),
                self.metrics.ws_btn_y,
                WORKSPACE_WIDTH,
                self.metrics.ws_btn_h,
            );
            self.scene.push(crate::UiNode::Label {
                id: crate::NodeId(10 + u64::from(workspace.workspace.0)),
                bounds,
                color: Color::TEXT,
                text: if workspace.number == 10 {
                    "0".into()
                } else {
                    workspace.number.to_string()
                },
            });
            self.scene
                .target(bounds, crate::UiAction::FocusWorkspace(workspace.workspace));
        }
        self.island(4_999, x, width);
    }

    fn window_title(
        &mut self,
        x: f32,
        layout: TitleLayout,
        icon: Option<&knave_ui::UiImage>,
        title: Option<&str>,
    ) {
        if let Some(image) = icon {
            self.scene.push(crate::UiNode::Image {
                id: crate::NodeId(9),
                bounds: Rect::new(x + 6.0, self.metrics.icon_y, 16.0, 16.0),
                image: image.clone(),
            });
        }
        if let Some(text) = title
            && layout.text_width > 0.0
        {
            self.scene.push(crate::UiNode::Label {
                id: crate::NodeId(8),
                bounds: Rect::new(
                    x + layout.text_offset,
                    0.0,
                    layout.text_width,
                    self.metrics.bar_h,
                ),
                color: Color::TEXT,
                text: text.to_owned(),
            });
        }
        self.island(7_000, x, layout.width);
    }

    fn clock(&mut self, x: f32, width: f32, kind: ClockText) {
        if let Some(text) = format_clock(kind) {
            self.label(40_014, x, width, text);
        }
    }

    fn plugins(
        &mut self,
        width: f32,
        placed: &[Placed],
        plugins: &[PluginItem],
        hovered: Option<u64>,
    ) {
        let mut free = vec![(EDGE, width - EDGE)];
        for module in placed {
            let start = module.x - GROUP_GAP;
            let end = module.x + module.width + GROUP_GAP;
            free = free
                .into_iter()
                .flat_map(|(a, b)| {
                    [(a, b.min(start)), (a.max(end), b)]
                        .into_iter()
                        .filter(|(a, b)| a < b)
                })
                .collect();
        }
        for (index, plugin) in plugins.iter().enumerate() {
            let item = &plugin.item;
            let text_width = (item.text.chars().count() as f32 * 8.0).clamp(24.0, 140.0);
            let icon_width = if plugin.image.is_some() { 20.0 } else { 0.0 };
            let item_width = text_width + icon_width + 12.0;
            let preferred = match item.group {
                Group::Left => 0.0,
                Group::Center => width / 2.0,
                Group::Right => width,
            };
            let best = free
                .iter()
                .enumerate()
                .filter(|(_, (a, b))| b - a >= item_width)
                .map(|(index, &(a, b))| {
                    let x = (preferred - item_width / 2.0).clamp(a, b - item_width);
                    (index, x, (preferred - x - item_width / 2.0).abs())
                })
                .min_by(|left, right| left.2.total_cmp(&right.2));
            let Some((gap, x, _)) = best else { continue };
            let (a, b) = free.swap_remove(gap);
            free.extend([(a, x - GROUP_GAP), (x + item_width + GROUP_GAP, b)]);
            let id = 100_000 + index as u64 * 2;
            let metrics = self.metrics;
            self.scene.target(
                Rect::new(x, metrics.island_y, item_width, metrics.island_h),
                crate::UiAction::PluginItem(item.id),
            );
            if let Some(image) = &plugin.image {
                self.icon(id, x + 6.0, image.clone());
            }
            let text = if hovered == Some(item.id) {
                item.tooltip.as_deref().unwrap_or(&item.text)
            } else {
                &item.text
            };
            self.scene.push(crate::UiNode::Label {
                id: crate::NodeId(id + 1),
                bounds: Rect::new(
                    x + 6.0 + icon_width,
                    metrics.island_y,
                    text_width,
                    metrics.island_h,
                ),
                color: Color::TEXT,
                text: crate::bounded_text(text, (text_width / 8.0) as usize),
            });
        }
    }

    fn tray(&mut self, x: f32, width: f32, applets: &[Applet]) {
        if applets.is_empty() {
            return;
        }
        self.island(6_000, x, width);
        let metrics = self.metrics;
        for (index, item) in applets.iter().enumerate() {
            let bounds = Rect::new(
                x + 4.0 + index as f32 * APPLET_PITCH,
                metrics.island_y,
                APPLET_WIDTH,
                metrics.island_h,
            );
            self.scene.target(bounds, crate::UiAction::Applet(item.id));
            if let Some(image) = &item.image {
                self.icon(20_000 + item.id, bounds.x + 3.0, image.clone());
            } else {
                self.scene.push(crate::UiNode::Label {
                    id: crate::NodeId(20_000 + item.id),
                    bounds: Rect::new(bounds.x + 3.0, metrics.icon_y - 4.0, 16.0, 24.0),
                    color: Color::TEXT,
                    text: item.title.chars().next().unwrap_or('?').to_string(),
                });
            }
            if item.attention {
                self.scene.push(crate::UiNode::Panel {
                    id: crate::NodeId(30_000 + item.id),
                    bounds: Rect::new(
                        bounds.x + 7.0,
                        metrics.island_y + metrics.island_h - 3.0,
                        8.0,
                        2.0,
                    ),
                    color: Color::ACCENT,
                });
            }
        }
    }

    fn notifications(&mut self, x: f32, snapshot: Option<&NotificationSnapshot>) {
        let bounds = Rect::new(x, self.metrics.island_y, BELL_WIDTH, self.metrics.island_h);
        self.scene
            .target(bounds, crate::UiAction::ToggleNotifications);
        if let Some(image) = crate::status_icons::bell() {
            self.icon(40_000, x + 6.0, image);
        }
        self.island(4_001, x, BELL_WIDTH);
        append_bell(self.scene, x, self.metrics, snapshot);
    }

    fn system(&mut self, x: f32, width: f32) {
        let bounds = Rect::new(x, self.metrics.island_y, width, self.metrics.island_h);
        self.scene
            .target(bounds, crate::UiAction::ToggleQuickSettings);
        let mut cursor = x + SYSTEM_PADDING;
        for &item in &self.config.system.items {
            let item_width = system_item_width(item);
            match item {
                BarSystemItem::Network => {
                    if let Some(image) = self.status.network() {
                        self.icon(40_001, cursor, image);
                    }
                }
                BarSystemItem::Volume => {
                    if let Some(image) = self.status.audio() {
                        self.icon(40_002, cursor, image);
                    }
                }
                BarSystemItem::Battery => {
                    let text = self.status.battery_label();
                    self.label(40_030, cursor, item_width, text);
                }
                BarSystemItem::Bluetooth => {
                    let text = self.status.bluetooth_label().to_owned();
                    self.label(40_031, cursor, item_width, text);
                }
                BarSystemItem::Microphone => {
                    let text = self.status.microphone_label();
                    self.label(40_032, cursor, item_width, text);
                }
                BarSystemItem::Brightness => {
                    let text = self.status.brightness_label();
                    self.label(40_033, cursor, item_width, text);
                }
            }
            cursor += item_width + SYSTEM_ITEM_GAP;
        }
        self.island(8_000, x, width);
    }

    fn standalone(&mut self, module: BarModule, x: f32, width: f32) {
        let (island, label, text) = match module {
            BarModule::Battery => (4_002, 40_020, self.status.battery_label()),
            BarModule::Bluetooth => (4_003, 40_021, self.status.bluetooth_label().to_owned()),
            BarModule::Microphone => (4_004, 40_022, self.status.microphone_label()),
            BarModule::Brightness => (4_005, 40_023, self.status.brightness_label()),
            _ => (4_006, 40_024, "PWR".to_owned()),
        };
        let bounds = self.island(island, x, width);
        self.scene
            .target(bounds, crate::UiAction::ToggleQuickSettings);
        self.label(
            label,
            x + STANDALONE_PADDING,
            width - STANDALONE_PADDING * 2.0,
            text,
        );
    }
}

fn visible_workspaces<'a>(
    desktop: Option<&'a DesktopSnapshot>,
    current: CurrentWorkspace<'_>,
    capacity: usize,
    show: BarWorkspacesShow,
) -> Vec<&'a knave_desktop_api::WorkspaceSummary> {
    let Some(snapshot) = desktop else {
        return Vec::new();
    };
    if capacity == 0 {
        return Vec::new();
    }
    let owner = match current {
        CurrentWorkspace::Focused => snapshot
            .workspaces
            .iter()
            .find(|workspace| workspace.active)
            .and_then(|workspace| workspace.owner.as_deref()),
        CurrentWorkspace::Output(output, _) => output,
    };
    let mut workspaces: Vec<_> = snapshot
        .workspaces
        .iter()
        .filter(|workspace| workspace.owner.is_none() || workspace.owner.as_deref() == owner)
        .filter(|workspace| match show {
            BarWorkspacesShow::All => true,
            BarWorkspacesShow::Occupied => workspace.window_count > 0 || current.matches(workspace),
            BarWorkspacesShow::ActiveOnly => current.matches(workspace),
        })
        .collect();
    workspaces.sort_by_key(|workspace| workspace.workspace.0);
    let mut visible: Vec<_> = workspaces.into_iter().take(capacity).collect();
    if !visible.iter().any(|workspace| current.matches(workspace))
        && let Some(active) = snapshot
            .workspaces
            .iter()
            .find(|workspace| current.matches(workspace))
    {
        if let Some(last) = visible.last_mut() {
            *last = active;
        } else {
            visible.push(active);
        }
        visible.sort_by_key(|workspace| workspace.workspace.0);
    }
    visible
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClockText {
    Time24,
    Time12,
    DateTime24,
    DateTime12,
}

impl ClockText {
    fn width(self) -> f32 {
        match self {
            Self::Time24 => 40.0,
            Self::Time12 => 60.0,
            Self::DateTime24 => 116.0,
            Self::DateTime12 => 136.0,
        }
    }
}

fn clock_candidates(format: BarClockFormat) -> &'static [ClockText] {
    match format {
        BarClockFormat::Auto | BarClockFormat::DateTime24 => {
            &[ClockText::DateTime24, ClockText::Time24]
        }
        BarClockFormat::Short24 => &[ClockText::Time24],
        BarClockFormat::Short12 => &[ClockText::Time12],
        BarClockFormat::DateTime12 => &[ClockText::DateTime12, ClockText::Time12],
    }
}

#[cfg(test)]
fn clock_slot(width: f32, left: f32, right: f32) -> Option<(Rect, bool)> {
    clock_slot_for(
        width,
        left,
        right,
        clock_candidates(BarClockFormat::Auto),
        STATUS_BAR_HEIGHT,
    )
    .map(|(rect, kind)| (rect, kind == ClockText::DateTime24))
}

/// Center the first candidate that fits wholly between `left` and `right`.
fn clock_slot_for(
    width: f32,
    left: f32,
    right: f32,
    candidates: &[ClockText],
    height: f32,
) -> Option<(Rect, ClockText)> {
    candidates.iter().copied().find_map(|kind| {
        let size = kind.width();
        let x = ((width - size) / 2.0).floor();
        (x >= left && x + size <= right).then(|| (Rect::new(x, 0.0, size, height), kind))
    })
}

fn local_time() -> Option<libc::tm> {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs()
        .try_into()
        .ok()?;
    let mut out = std::mem::MaybeUninit::uninit();
    // SAFETY: localtime_r fills caller-owned storage on success.
    unsafe {
        if libc::localtime_r(&timestamp, out.as_mut_ptr()).is_null() {
            return None;
        }
        Some(out.assume_init())
    }
}

fn format_clock_at(local: &libc::tm, kind: ClockText) -> Option<String> {
    let time = match kind {
        ClockText::Time24 | ClockText::DateTime24 => {
            format!("{:02}:{:02}", local.tm_hour, local.tm_min)
        }
        ClockText::Time12 | ClockText::DateTime12 => format!(
            "{}:{:02} {}",
            (local.tm_hour + 11) % 12 + 1,
            local.tm_min,
            if local.tm_hour < 12 { "AM" } else { "PM" }
        ),
    };
    if matches!(kind, ClockText::Time24 | ClockText::Time12) {
        return Some(time);
    }
    let day = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"].get(local.tm_wday as usize)?;
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .get(local.tm_mon as usize)?;
    Some(format!("{day} {month} {}  {time}", local.tm_mday))
}

fn format_clock(kind: ClockText) -> Option<String> {
    format_clock_at(&local_time()?, kind)
}

#[cfg(test)]
fn local_clock(full: bool) -> Option<String> {
    format_clock(if full {
        ClockText::DateTime24
    } else {
        ClockText::Time24
    })
}

#[cfg(test)]
#[test]
fn clock_yields_to_controls_before_overlapping() {
    assert!(clock_slot(800., 200., 600.).unwrap().1);
    assert!(!clock_slot(800., 370., 425.).unwrap().1);
    assert!(clock_slot(800., 390., 600.).is_none());
    assert!(clock_slot(800., 200., 410.).is_none());
    assert_eq!(local_clock(false).unwrap().len(), 5);
}

#[cfg(test)]
#[test]
fn twelve_hour_clock_formats_midnight_noon_and_afternoon() {
    // SAFETY: libc::tm is plain data; zeroed fields are valid placeholders.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_min = 5;
    tm.tm_mday = 13;
    tm.tm_mon = 11;
    tm.tm_wday = 0;
    for (hour, expected) in [(0, "12:05 AM"), (12, "12:05 PM"), (15, "3:05 PM")] {
        tm.tm_hour = hour;
        assert_eq!(format_clock_at(&tm, ClockText::Time12).unwrap(), expected);
    }
    tm.tm_hour = 15;
    assert_eq!(
        format_clock_at(&tm, ClockText::DateTime12).unwrap(),
        "Sun Dec 13  3:05 PM"
    );
    assert_eq!(
        format_clock_at(&tm, ClockText::DateTime24).unwrap(),
        "Sun Dec 13  15:05"
    );
}

fn element_at(id: u64, widget: Widget, bounds: Rect, class: &str, style_id: &str) -> Element {
    Element::new(id, widget)
        .class(class)
        .style_id(style_id)
        .layout(Layout {
            width: Length::Px(bounds.width),
            height: Length::Px(bounds.height),
            flow: Flow::Overlay,
            align: knave_ui::toolkit::Align::Start,
            offset: [bounds.x, bounds.y],
            ..Layout::default()
        })
}

fn action_class(action: crate::UiAction) -> &'static str {
    match action {
        crate::UiAction::OpenOverview => "statusbar__overview-action",
        crate::UiAction::FocusWorkspace(_) => "statusbar__workspace-action",
        crate::UiAction::ToggleNotifications => "statusbar__notifications-action",
        crate::UiAction::ToggleQuickSettings => "statusbar__quick-settings-action",
        crate::UiAction::Applet(_) | crate::UiAction::PluginItem(_) => "statusbar__applet-action",
        _ => "statusbar__action",
    }
}

fn node_class(node: &crate::UiNode) -> &'static str {
    match node {
        crate::UiNode::Panel { id, .. } if id.0 == 4_000 => "statusbar__overview-island",
        crate::UiNode::Panel { id, .. } if id.0 == 4_001 => "statusbar__notification-island",
        crate::UiNode::Panel { id, .. } if id.0 == 4_999 => "statusbar__workspace-island",
        crate::UiNode::Panel { id, .. } if id.0 == 6_000 => "statusbar__applet-island",
        crate::UiNode::Panel { id, .. } if id.0 == 7_000 => "statusbar__focus-island",
        crate::UiNode::Panel { id, .. } if id.0 == 8_000 => "statusbar__system-island",
        crate::UiNode::Panel { id, .. } if id.0 == 40_010 => "statusbar__unread-badge",
        crate::UiNode::Panel { .. } => "statusbar__applet-attention",
        crate::UiNode::Label { id, .. } => match id.0 {
            40_014 => "statusbar__clock",
            40_020 => "statusbar__battery-label",
            40_021 => "statusbar__bluetooth-label",
            40_022 => "statusbar__microphone-label",
            40_023 => "statusbar__brightness-label",
            40_024 => "statusbar__power-label",
            40_030..=40_033 => "statusbar__system-item",
            8 => "statusbar__focused-title",
            40_011 => "statusbar__unread-count",
            40_012 => "statusbar__dnd-marker",
            40_013 => "statusbar__notification-state",
            10..=9_999 => "statusbar__workspace-label",
            100_000.. => "statusbar__content",
            20_000.. => "statusbar__applet-label",
            _ => "statusbar__content",
        },
        crate::UiNode::Image { id, .. } => match id.0 {
            3 => "statusbar__brand",
            9 => "statusbar__focused-icon",
            40_000 => "statusbar__notification-icon",
            40_001 => "statusbar__network-icon",
            40_002 => "statusbar__volume-icon",
            20_000.. => "statusbar__applet-icon",
            _ => "statusbar__content",
        },
    }
}

fn is_island_node(node: &crate::UiNode) -> bool {
    matches!(
        node,
        crate::UiNode::Panel { id, .. }
            if matches!(id.0, 4_000..=4_006 | 4_999 | 6_000 | 7_000 | 8_000)
    )
}

fn build_toolkit_root(
    scene: &UiScene,
    desktop: Option<&DesktopSnapshot>,
    current: CurrentWorkspace<'_>,
    position: knave_config::bar::BarPosition,
) -> Element {
    let action_elements = scene.targets.iter().enumerate().map(|(index, target)| {
        let element_id = 50_000 + index as u64;
        let class = action_class(target.action);
        let (widget, variant) = if let crate::UiAction::FocusWorkspace(workspace_id) = target.action
        {
            let workspace = desktop.and_then(|snapshot| {
                snapshot
                    .workspaces
                    .iter()
                    .find(|workspace| workspace.workspace == workspace_id)
            });
            let variant = if workspace.is_some_and(|workspace| current.matches(workspace)) {
                ButtonVariant::Primary
            } else if workspace.is_some_and(|workspace| workspace.window_count > 0) {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::Ghost
            };
            (Widget::Button(String::new()), Some(variant))
        } else {
            (Widget::Button(String::new()), None)
        };
        let mut element = element_at(element_id, widget, target.bounds, class, class);
        element.button_variant = variant;
        if let crate::UiAction::FocusWorkspace(workspace_id) = target.action {
            let number = desktop
                .and_then(|snapshot| {
                    snapshot
                        .workspaces
                        .iter()
                        .find(|w| w.workspace == workspace_id)
                })
                .map_or(workspace_id.0, |w| w.number);
            let label = if number == 10 {
                "0".into()
            } else {
                number.to_string()
            };
            element.semantics.name = Some(format!("Workspace {label}"));
        }
        element
    });
    let node_element = |node: &crate::UiNode| match node {
        crate::UiNode::Panel { id, .. } if id.0 == 1 => None,
        crate::UiNode::Panel { id, bounds, .. } => Some(element_at(
            60_000 + id.0,
            Widget::Panel,
            *bounds,
            node_class(node),
            node_class(node),
        )),
        crate::UiNode::Label {
            id, bounds, text, ..
        } => {
            let mut element = element_at(
                60_000 + id.0,
                Widget::Text(text.clone()),
                *bounds,
                node_class(node),
                node_class(node),
            )
            .text_wrap(knave_ui::TextWrap::None);
            if (10..=9_999).contains(&id.0)
                && let Some(workspace) = desktop.and_then(|snapshot| {
                    snapshot
                        .workspaces
                        .iter()
                        .find(|workspace| workspace.workspace.0 == (id.0 - 10) as u32)
                })
            {
                if current.matches(workspace) {
                    element = element.class("statusbar__workspace-label--active");
                }
                if workspace.window_count > 0 {
                    element = element.class("statusbar__workspace-label--occupied");
                }
            }
            Some(element)
        }
        crate::UiNode::Image { id, bounds, image } => Some(element_at(
            60_000 + id.0,
            Widget::Image(image.clone(), knave_ui::ImageStyle::default()),
            *bounds,
            node_class(node),
            node_class(node),
        )),
    };
    let island_elements = scene
        .nodes
        .iter()
        .filter(|node| is_island_node(node))
        .filter_map(node_element);
    let content_elements = scene
        .nodes
        .iter()
        .filter(|node| !is_island_node(node))
        .filter_map(node_element);
    let children = island_elements
        .chain(action_elements)
        .chain(content_elements)
        .collect();
    Element::new(1, Widget::Panel)
        .class("statusbar")
        .class(match position {
            knave_config::bar::BarPosition::Top => "statusbar--top",
            knave_config::bar::BarPosition::Bottom => "statusbar--bottom",
        })
        .style_id("statusbar")
        .layout(Layout {
            width: Length::Fill,
            height: Length::Fill,
            flow: Flow::Overlay,
            align: knave_ui::toolkit::Align::Start,
            clip: knave_ui::toolkit::ClipMode::Visible,
            gap: 0.0,
            ..Layout::default()
        })
        .children(children)
}

fn build_toolkit_scene(root: Element, theme: knave_ui::toolkit::Theme) -> ToolkitScene {
    let mut toolkit_scene = ToolkitScene::new(crate::styles::root(root, theme))
        .expect("status bar element identities are unique");
    toolkit_scene
        .set_desktop_theme(theme, crate::styles::STYLESHEET)
        .expect("shared shell stylesheet is valid");
    toolkit_scene
}

struct StatusTextMetrics;

impl TextMeasurer for StatusTextMetrics {
    fn measure(&mut self, _: &str, style: &TextStyle, _: f32) -> TextLayout {
        // Status-bar text has fixed bounds and never participates in intrinsic sizing.
        TextLayout {
            size: [0.0, style.line_height],
            carets: Vec::new(),
        }
    }

    fn measure_spans(
        &mut self,
        spans: &[knave_ui::TextSpan],
        style: &TextStyle,
        width: f32,
    ) -> TextLayout {
        let text = spans
            .iter()
            .map(|span| span.text.as_str())
            .collect::<String>();
        self.measure(&text, style, width)
    }
}

/// Notification data remains in the shared scene; widget classes own its presentation.
fn append_bell(
    scene: &mut UiScene,
    x: f32,
    metrics: Metrics,
    snapshot: Option<&NotificationSnapshot>,
) {
    let count = snapshot
        .filter(|s| s.owned)
        .map_or(0, NotificationSnapshot::unread);
    if count > 0 {
        let text = if count > 99 {
            "99+".to_owned()
        } else {
            count.to_string()
        };
        let w = if count > 99 { 16.0 } else { 14.0 };
        scene.push(crate::UiNode::Panel {
            id: crate::NodeId(40_010),
            bounds: Rect::new(x + 14.0, metrics.island_y, w, 14.0),
            color: Color::ACCENT,
        });
        scene.push(crate::UiNode::Label {
            id: crate::NodeId(40_011),
            bounds: Rect::new(x + 14.0, metrics.island_y, w, 14.0),
            color: Color::TEXT,
            text,
        });
    }
    if snapshot.is_some_and(|s| s.dnd) {
        scene.push(crate::UiNode::Label {
            id: crate::NodeId(40_012),
            bounds: Rect::new(x + 1.0, metrics.bar_h - metrics.island_y - 10.0, 5.0, 10.0),
            color: Color::ACCENT,
            text: "z".into(),
        });
    } else if snapshot.is_none_or(|s| !s.owned) {
        scene.push(crate::UiNode::Label {
            id: crate::NodeId(40_013),
            bounds: Rect::new(x + 22.0, metrics.bar_h - metrics.island_y - 10.0, 6.0, 10.0),
            color: Color::ACCENT,
            text: if snapshot.is_some() { "E" } else { "!" }.into(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{UiAction, UiNode};
    use knave_desktop_api::{WorkspaceId, WorkspaceSummary};

    fn desktop() -> DesktopSnapshot {
        DesktopSnapshot {
            generation: 1,
            overview_visible: false,
            overview_layout: None,
            workspaces: vec![
                WorkspaceSummary {
                    workspace: WorkspaceId(0),
                    number: 0,
                    owner: None,
                    active: false,
                    output: None,
                    window_count: 0,
                    visible_window_count: 0,
                },
                WorkspaceSummary {
                    workspace: WorkspaceId(1),
                    number: 1,
                    owner: None,
                    active: true,
                    output: None,
                    window_count: 2,
                    visible_window_count: 1,
                },
                WorkspaceSummary {
                    workspace: WorkspaceId(2),
                    number: 2,
                    owner: None,
                    active: false,
                    output: None,
                    window_count: 1,
                    visible_window_count: 1,
                },
            ],
            windows: Vec::new(),
        }
    }

    fn applets(count: u64) -> Vec<Applet> {
        (1..=count)
            .map(|id| Applet {
                id,
                title: "Applet".into(),
                image: None,
                attention: false,
            })
            .collect()
    }

    #[test]
    fn compact_bar_orders_workspaces_applets_bell_and_system_controls() {
        let applets = applets(3);
        let bar = StatusBar::new(1, 1280.0, 36.0, Some(&desktop()), true, None, &applets);
        assert_eq!(bar.display.revision, bar.scene.revision());
        let workspace = bar
            .scene
            .hit_targets()
            .find_map(|(bounds, action)| {
                matches!(action, UiAction::FocusWorkspace(_)).then_some(bounds)
            })
            .unwrap();
        let applet_action = bar
            .scene
            .hit_targets()
            .find(|(_, action)| *action == UiAction::Applet(1))
            .expect("first applet remains actionable");
        let bell = bar
            .scene
            .hit_targets()
            .find_map(|(bounds, action)| {
                (action == UiAction::ToggleNotifications).then_some(bounds)
            })
            .unwrap();
        let system = bar
            .scene
            .hit_targets()
            .find_map(|(bounds, action)| {
                (action == UiAction::ToggleQuickSettings).then_some(bounds)
            })
            .unwrap();
        let tray = applet_action.0;
        assert!(workspace.x < tray.x && tray.x < bell.x && bell.x < system.x);
        assert_eq!(system.x, 1224.0);
        assert_eq!(bell.x, 1190.0);
        assert_eq!(system.width, 48.0);
        assert!(bar.scene.nodes().iter().any(|node| matches!(node,
            UiNode::Image { id, bounds, .. } if id.0 == 40_001 && bounds.width == 16.0)));
        assert!(bar.scene.nodes().iter().any(|node| matches!(node,
            UiNode::Image { id, bounds, .. } if id.0 == 40_002 && bounds.width == 16.0)));
        assert!(bar.scene.nodes().iter().any(|node| matches!(node,
            UiNode::Image { id, bounds, .. } if id.0 == 40_000 && bounds.width == 16.0)));
        assert!(!bar.scene.nodes().iter().any(|node| matches!(node,
            UiNode::Label { text, .. } if text == "Settings")));
    }

    #[test]
    fn theme_reload_updates_only_the_knave_mark_in_both_bar_render_paths() {
        let app_icon = knave_ui::UiImage::from_rgba(1, 1, vec![7, 11, 13, 255]).unwrap();
        let applets = [Applet {
            id: 1,
            title: "Applet".into(),
            image: Some(app_icon.clone()),
            attention: false,
        }];
        let mut bar = StatusBar::new(1, 800.0, 36.0, None, true, None, &applets);
        let light_mono = knave_ui::toolkit::ThemePolicy::new(
            knave_ui::toolkit::Theme::Light,
            knave_ui::toolkit::Contrast::High,
            knave_ui::toolkit::Chroma::Monochrome,
        );
        bar.set_user_policy(light_mono, "").unwrap();

        let scene_mark = bar
            .scene
            .nodes()
            .iter()
            .find_map(|node| match node {
                UiNode::Image { id, image, .. } if id.0 == 3 => Some(image),
                _ => None,
            })
            .expect("bar scene retains its registered brand mark");
        let expected_mark = crate::brand::image_for(light_mono).unwrap();
        assert_eq!(scene_mark.cache_key(), expected_mark.cache_key());
        assert!(bar.scene.display_list().commands.iter().any(|command| {
            matches!(command, knave_ui::DisplayCommand::Image { image, .. }
                if image.cache_key() == expected_mark.cache_key())
        }));
        assert!(bar.display.commands.iter().any(|command| {
            matches!(command, knave_ui::DisplayCommand::Image { image, .. }
                if image.cache_key() == expected_mark.cache_key())
        }));
        assert!(bar.display.commands.iter().any(|command| {
            matches!(command, knave_ui::DisplayCommand::Image { image, .. }
                if image.cache_key() == app_icon.cache_key())
        }));
    }

    #[test]
    fn scheme_setter_updates_brand_and_keeps_accessibility_and_user_css() {
        let mut bar = StatusBar::new(1, 800.0, 36.0, None, true, None, &[]);
        let css = ".statusbar { color: #123456; }";
        let initial = knave_ui::toolkit::ThemePolicy::new(
            knave_ui::toolkit::Theme::Dark,
            knave_ui::toolkit::Contrast::High,
            knave_ui::toolkit::Chroma::Monochrome,
        );
        bar.set_user_policy(initial, css).unwrap();
        bar.set_theme(knave_ui::toolkit::Theme::Light).unwrap();

        let actual = bar.scene.theme_policy();
        assert_eq!(actual.scheme, knave_ui::toolkit::Theme::Light);
        assert_eq!(actual.contrast, knave_ui::toolkit::Contrast::High);
        assert_eq!(actual.chroma, knave_ui::toolkit::Chroma::Monochrome);
        assert_eq!(bar.toolkit_scene.user_theme_stylesheet(), css);
        let expected = crate::brand::image_for(actual).unwrap();
        assert!(bar.display.commands.iter().any(|command| {
            matches!(command, knave_ui::DisplayCommand::Image { image, .. }
                if image.cache_key() == expected.cache_key())
        }));
    }

    #[test]
    fn statusbar_workspace_buttons_use_primary_secondary_and_ghost_variants() {
        let bar = StatusBar::new(1, 600.0, 36.0, Some(&desktop()), true, None, &[]);
        assert!(bar.scene.nodes().iter().any(|node| matches!(node,
            UiNode::Label { text, .. } if text == "0")));
        assert!(!bar.scene.nodes().iter().any(|node| matches!(node,
            UiNode::Panel { id, .. } if (5_000..6_000).contains(&id.0))));
        assert!(
            bar.display
                .commands
                .iter()
                .any(|command| matches!(command, knave_ui::DisplayCommand::Shape { .. }))
        );

        let variant_fill = |workspace: u32| {
            let index = bar
                .scene
                .targets
                .iter()
                .position(|target| {
                    target.action == UiAction::FocusWorkspace(WorkspaceId(workspace))
                })
                .expect("workspace action");
            bar.toolkit_scene
                .computed_style(ElementId(50_000 + index as u64))
                .unwrap()
                .style
                .background
                .and_then(|paint| paint.fill)
        };
        assert_eq!(variant_fill(1), Some(Color::rgba(96, 203, 237, 255)));
        assert!(variant_fill(2).is_some());
        assert_ne!(variant_fill(2), variant_fill(1));
        assert!(variant_fill(0).is_none_or(|color| color.alpha == 0));
        assert_eq!(
            bar.toolkit_scene
                .computed_style(ElementId(60_011))
                .unwrap()
                .style
                .text
                .color,
            Color::rgba(0x11, 0x13, 0x17, 255),
            "the active workspace number should use dark on-accent text"
        );
    }

    #[test]
    fn output_bar_filters_hidden_and_visible_workspaces_by_owner() {
        let mut snapshot = desktop();
        snapshot.workspaces[0].owner = Some("left".into());
        snapshot.workspaces[1].owner = Some("left".into());
        snapshot.workspaces[1].output = Some("left".into());
        snapshot.workspaces[2].owner = Some("right".into());
        snapshot.workspaces[2].output = Some("right".into());
        snapshot.workspaces[2].number = 1;

        let right = visible_workspaces(
            Some(&snapshot),
            CurrentWorkspace::Output(Some("right"), None),
            10,
            BarWorkspacesShow::All,
        );
        assert_eq!(
            right
                .iter()
                .map(|w| (w.workspace.0, w.number))
                .collect::<Vec<_>>(),
            [(2, 1)]
        );
        let focused = visible_workspaces(
            Some(&snapshot),
            CurrentWorkspace::Focused,
            10,
            BarWorkspacesShow::All,
        );
        assert_eq!(
            focused.iter().map(|w| w.workspace.0).collect::<Vec<_>>(),
            [0, 1]
        );
    }

    #[test]
    fn output_bar_marks_the_workspace_its_output_displays() {
        let mut snapshot = desktop();
        snapshot.workspaces[1].output = Some("left".into());
        snapshot.workspaces[2].output = Some("right".into());
        let primary = |current| {
            let bar = StatusBar::with_current_workspace(
                1,
                600.0,
                36.0,
                Some(&snapshot),
                true,
                None,
                &[],
                None,
                current,
                Default::default(),
            );
            let accent = Color::rgba(96, 203, 237, 255);
            bar.scene
                .targets
                .iter()
                .enumerate()
                .filter_map(|(index, target)| {
                    let UiAction::FocusWorkspace(workspace) = target.action else {
                        return None;
                    };
                    let fill = bar
                        .toolkit_scene
                        .computed_style(ElementId(50_000 + index as u64))?
                        .style
                        .background
                        .and_then(|paint| paint.fill);
                    (fill == Some(accent)).then_some(workspace.0)
                })
                .collect::<Vec<_>>()
        };
        // Workspace 1 holds keyboard focus on the left output throughout.
        assert_eq!(primary(CurrentWorkspace::Focused), vec![1]);
        assert_eq!(
            primary(CurrentWorkspace::Output(Some("left"), None)),
            vec![1]
        );
        assert_eq!(
            primary(CurrentWorkspace::Output(Some("right"), None)),
            vec![2]
        );
        assert!(primary(CurrentWorkspace::Output(None, None)).is_empty());
        assert!(primary(CurrentWorkspace::Output(Some("gone"), None)).is_empty());
    }

    #[test]
    fn high_contrast_monochrome_keeps_workspace_primary_legible_in_both_schemes() {
        let mut bar = StatusBar::new(1, 600.0, 36.0, Some(&desktop()), true, None, &[]);
        let workspace_style = |bar: &StatusBar, workspace: u32| {
            let index = bar
                .scene
                .targets
                .iter()
                .position(|target| {
                    target.action == UiAction::FocusWorkspace(WorkspaceId(workspace))
                })
                .expect("workspace action");
            bar.toolkit_scene
                .computed_style(ElementId(50_000 + index as u64))
                .unwrap()
                .style
        };

        let contrast_ratio = |first: Color, second: Color| {
            let luminance = |color: Color| {
                let channel = |value: u8| {
                    let value = f64::from(value) / 255.0;
                    if value <= 0.04045 {
                        value / 12.92
                    } else {
                        ((value + 0.055) / 1.055).powf(2.4)
                    }
                };
                0.2126 * channel(color.red)
                    + 0.7152 * channel(color.green)
                    + 0.0722 * channel(color.blue)
            };
            let first = luminance(first);
            let second = luminance(second);
            let (lighter, darker) = if first >= second {
                (first, second)
            } else {
                (second, first)
            };
            (lighter + 0.05) / (darker + 0.05)
        };

        for (scheme, expected_fill, expected_text, expected_inactive_text) in [
            (
                knave_ui::toolkit::Theme::Dark,
                Color::rgba(255, 255, 255, 255),
                Color::rgba(17, 17, 17, 255),
                Color::rgba(255, 255, 255, 255),
            ),
            (
                knave_ui::toolkit::Theme::Light,
                Color::rgba(0, 0, 0, 255),
                Color::rgba(255, 255, 255, 255),
                Color::rgba(0, 0, 0, 255),
            ),
        ] {
            bar.set_user_policy(
                knave_ui::toolkit::ThemePolicy::new(
                    scheme,
                    knave_ui::toolkit::Contrast::High,
                    knave_ui::toolkit::Chroma::Monochrome,
                ),
                "",
            )
            .unwrap();

            let active = workspace_style(&bar, 1);
            let inactive = workspace_style(&bar, 2);
            let active_fill = active
                .background
                .and_then(|paint| paint.fill)
                .expect("active workspace has a primary fill");
            let inactive_fill = inactive
                .background
                .and_then(|paint| paint.fill)
                .expect("occupied inactive workspace has a secondary fill");

            assert_eq!(active_fill, expected_fill);
            assert_eq!(active.text.color, expected_text);
            assert_eq!(inactive.text.color, expected_inactive_text);
            assert_ne!(active_fill, inactive_fill);
            assert_ne!(active.text.color, inactive.text.color);
            assert!(contrast_ratio(active.text.color, active_fill) >= 7.0);
        }
    }

    #[test]
    fn inactive_output_retains_only_its_own_non_minimized_window() {
        use knave_desktop_api::{WindowId, WindowSummary};
        let mut state = desktop();
        state.workspaces[2].output = Some("right".into());
        let right = CurrentWorkspace::Output(Some("right"), Some(WindowId(2)));
        for id in 1..=3 {
            state.windows.push(WindowSummary {
                pid: None,
                geometry: None,
                id: WindowId(id),
                title: format!("Window {id}"),
                app_id: format!("app{id}"),
                workspace: WorkspaceId(if id == 1 { 1 } else { 2 }),
                focused: id == 1,
                minimized: false,
                floating: false,
                fullscreen: false,
                maximized: false,
            });
        }
        assert_eq!(right.window(&state).unwrap().title, "Window 2");
        assert!(
            CurrentWorkspace::Output(Some("right"), None)
                .window(&state)
                .is_none()
        );
        state.windows[1].minimized = true;
        assert_eq!(right.window(&state).unwrap().app_id, "app3");
        state.windows[2].workspace = WorkspaceId(1);
        assert!(right.window(&state).is_none());
    }

    #[test]
    fn focused_title_keeps_its_widget_allocation_and_single_line_clip() {
        let mut desktop = desktop();
        desktop.windows.push(knave_desktop_api::WindowSummary {
            pid: None,
            geometry: None,
            id: knave_desktop_api::WindowId(9),
            title: "文書作成 — a very long focused application title".into(),
            app_id: "org.example.Editor".into(),
            workspace: WorkspaceId(1),
            focused: true,
            minimized: false,
            floating: false,
            fullscreen: false,
            maximized: false,
        });
        let image = knave_ui::UiImage::from_rgba(1, 1, vec![1, 2, 3, 255]).unwrap();
        let bar = StatusBar::with_focused_icon(
            1,
            800.0,
            36.0,
            Some(&desktop),
            true,
            None,
            &[],
            Some(&image),
        );
        let (bounds, text) = bar
            .scene
            .nodes()
            .iter()
            .find_map(|node| match node {
                UiNode::Label {
                    id, bounds, text, ..
                } if id.0 == 8 => Some((*bounds, text)),
                _ => None,
            })
            .expect("focused title");
        assert!(bounds.width <= 205.0);
        assert!(bar.display.commands.iter().any(|command| matches!(command,
            knave_ui::DisplayCommand::Text { bounds: clip_bounds, style, clip: Some(clip), text: rendered, .. }
                if clip_bounds == &bounds && clip == &bounds && rendered == text
                    && style.wrap == knave_ui::TextWrap::None)));
        assert!(bar.scene.nodes().iter().any(|node| matches!(node,
            UiNode::Image { id, bounds, .. } if id.0 == 9 && bounds.width == 16.0)));
    }

    #[test]
    fn focused_section_yields_first_and_controls_do_not_overlap_at_narrow_widths() {
        let applets = applets(32);
        for width in [64.0, 80.0, 100.0, 140.0, 180.0, 250.0] {
            let bar = StatusBar::new(1, width, 36.0, Some(&desktop()), true, None, &applets);
            let mut targets: Vec<_> = bar.scene.hit_targets().map(|(bounds, _)| bounds).collect();
            targets.sort_by(|left, right| left.x.total_cmp(&right.x));
            assert!(
                targets
                    .iter()
                    .all(|bounds| bounds.x >= 0.0 && bounds.x + bounds.width <= width)
            );
            assert!(
                targets
                    .windows(2)
                    .all(|pair| pair[0].x + pair[0].width <= pair[1].x)
            );
            if width >= 200.0 {
                assert!(
                    bar.scene
                        .hit_targets()
                        .any(|(_, action)| { action == UiAction::FocusWorkspace(WorkspaceId(1)) })
                );
            }
            if width < 250.0 {
                assert!(!bar.scene.nodes().iter().any(|node| matches!(node,
                    UiNode::Label { id, .. } if id.0 == 8)));
            }
        }
    }

    #[test]
    fn custom_layout_limits_tray_and_keeps_active_workspace_centered() {
        let config = BarConfig {
            left: vec![BarModule::Tray],
            center: vec![BarModule::Workspaces],
            right: vec![BarModule::Launcher],
            tray: knave_config::bar::BarTrayConfig { max_visible: 1 },
            workspaces: knave_config::bar::BarWorkspacesConfig {
                show: BarWorkspacesShow::ActiveOnly,
            },
            ..Default::default()
        };
        for height in [24., 52., 64.] {
            let bar = StatusBar::with_config(
                1,
                800.,
                height,
                Some(&desktop()),
                true,
                None,
                &applets(4),
                None,
                CurrentWorkspace::Focused,
                Default::default(),
                &config,
            );
            let targets: Vec<_> = bar.scene.hit_targets().collect();
            assert_eq!(targets.len(), 3);
            assert_eq!(
                bar.scene.hit_test(20., height / 2.),
                Some(UiAction::Applet(1))
            );
            assert!(matches!(
                bar.scene.hit_test(400., height / 2.),
                Some(UiAction::FocusWorkspace(_))
            ));
            assert!(
                targets
                    .iter()
                    .all(|(r, _)| r.y >= 0. && r.y + r.height <= height)
            );
        }
    }

    #[test]
    fn disabled_notifications_release_the_bell_slot_for_applets() {
        let applets = applets(32);
        let count = |enabled| {
            StatusBar::new(1, 800., 36., None, enabled, None, &applets)
                .scene
                .hit_targets()
                .filter(|(_, action)| matches!(action, UiAction::Applet(_)))
                .count()
        };
        assert!(count(false) > count(true));
        let bar = StatusBar::new(1, 800.0, 36.0, None, false, None, &applets);
        assert!(
            !bar.scene
                .hit_targets()
                .any(|(_, action)| action == UiAction::ToggleNotifications)
        );
        assert!(
            bar.scene
                .hit_targets()
                .any(|(_, action)| action == UiAction::ToggleQuickSettings)
        );
    }

    #[test]
    fn bundled_status_symbols_follow_theme_text_color_without_tinting_applets() {
        let applet_image =
            knave_ui::UiImage::from_rgba(48, 48, [7, 11, 13, 255].repeat(48 * 48)).unwrap();
        let applet = Applet {
            id: 7,
            title: "Third-party applet".into(),
            image: Some(applet_image.clone()),
            attention: false,
        };
        let mut bar = StatusBar::new(1, 800.0, 36.0, None, true, None, &[applet]);

        fn symbols<'a>(
            bar: &'a StatusBar,
            applet_image: &knave_ui::UiImage,
        ) -> Vec<&'a knave_ui::UiImage> {
            bar.display
                .commands
                .iter()
                .filter_map(|command| match command {
                    knave_ui::DisplayCommand::Image { image, .. }
                        if image.width() == 48 && image.height() == 48 && image != applet_image =>
                    {
                        Some(image)
                    }
                    _ => None,
                })
                .collect()
        }
        let check_color = |bar: &StatusBar, expected: [u8; 3]| {
            let symbols = symbols(bar, &applet_image);
            assert_eq!(symbols.len(), 3);
            for image in symbols {
                let visible_pixel = image
                    .pixels()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .find(|pixel| pixel[3] > 200)
                    .expect("symbol contains an opaque pixel");
                assert_eq!(&visible_pixel[..3], &expected);
            }
            assert!(bar.display.commands.iter().any(|command| matches!(command,
                knave_ui::DisplayCommand::Image { image, .. } if image == &applet_image)));
        };

        check_color(&bar, [227, 236, 239]);
        bar.set_theme(knave_ui::toolkit::Theme::Light).unwrap();
        check_color(&bar, [21, 43, 52]);
        bar.set_theme(knave_ui::toolkit::Theme::Dark).unwrap();
        check_color(&bar, [227, 236, 239]);
        bar.set_stylesheet(
            ".statusbar__notification-icon { color: #123456; } \
             .statusbar__network-icon { color: #234567; } \
             .statusbar__volume-icon { color: #345678; }",
        )
        .unwrap();
        let themed_symbols = symbols(&bar, &applet_image);
        for (source, color) in [
            (
                crate::status_icons::bell(),
                Color::rgba(0x12, 0x34, 0x56, 255),
            ),
            (bar.status.network(), Color::rgba(0x23, 0x45, 0x67, 255)),
            (bar.status.audio(), Color::rgba(0x34, 0x56, 0x78, 255)),
        ] {
            let expected = crate::status_icons::tint(&source.unwrap(), color);
            assert!(themed_symbols.contains(&&expected));
        }

        let mut notifications_disabled = StatusBar::new(2, 800.0, 36.0, None, false, None, &[]);
        notifications_disabled
            .set_theme(knave_ui::toolkit::Theme::Light)
            .unwrap();
        let symbols = notifications_disabled
            .display
            .commands
            .iter()
            .filter_map(|command| match command {
                knave_ui::DisplayCommand::Image { image, .. }
                    if image.width() == 48 && image.height() == 48 =>
                {
                    Some(image)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(symbols.len(), 2);
        for image in symbols {
            let visible_pixel = image
                .pixels()
                .as_chunks::<4>()
                .0
                .iter()
                .find(|pixel| pixel[3] > 200)
                .expect("symbol contains an opaque pixel");
            assert_eq!(&visible_pixel[..3], &[21, 43, 52]);
        }
    }

    #[test]
    fn untitled_focus_keeps_its_icon_and_missing_focus_clears_the_island() {
        let mut snapshot = desktop();
        snapshot.windows.push(knave_desktop_api::WindowSummary {
            pid: None,
            geometry: None,
            id: knave_desktop_api::WindowId(9),
            title: String::new(),
            app_id: String::new(),
            workspace: WorkspaceId(1),
            focused: true,
            minimized: false,
            floating: false,
            fullscreen: false,
            maximized: false,
        });
        let image = knave_ui::UiImage::from_rgba(1, 1, vec![1, 2, 3, 255]).unwrap();
        let compose = |snapshot: &DesktopSnapshot| {
            StatusBar::with_focused_icon(
                1,
                800.0,
                36.0,
                Some(snapshot),
                true,
                None,
                &[],
                Some(&image),
            )
        };
        let bar = compose(&snapshot);
        assert!(bar.scene.nodes().iter().any(|node| matches!(node,
            UiNode::Image { id, .. } if id.0 == 9)));
        assert!(!bar.scene.nodes().iter().any(|node| matches!(node,
            UiNode::Label { id, .. } if id.0 == 8)));
        snapshot.windows[0].focused = false;
        let bar = compose(&snapshot);
        assert!(!bar.scene.nodes().iter().any(|node| matches!(node,
            UiNode::Image { id, .. } if id.0 == 9)));
        assert!(!bar.scene.nodes().iter().any(|node| matches!(node,
            UiNode::Panel { id, .. } if id.0 == 7_000)));
    }

    #[test]
    fn statusbar_classes_resolve_widget_styles_and_interaction_states() {
        let mut snapshot = desktop();
        snapshot.windows.push(knave_desktop_api::WindowSummary {
            pid: None,
            geometry: None,
            id: knave_desktop_api::WindowId(9),
            title: "CSS styled focus".into(),
            app_id: "org.example.Editor".into(),
            workspace: WorkspaceId(1),
            focused: true,
            minimized: false,
            floating: false,
            fullscreen: false,
            maximized: false,
        });
        let mut bar = StatusBar::new(1, 600.0, 36.0, Some(&snapshot), true, None, &[]);
        let active_index = bar
            .scene
            .targets
            .iter()
            .position(|target| target.action == UiAction::FocusWorkspace(WorkspaceId(1)))
            .unwrap();
        let idle_index = bar
            .scene
            .targets
            .iter()
            .position(|target| target.action == UiAction::FocusWorkspace(WorkspaceId(2)))
            .unwrap();
        let sheet = ".statusbar__workspace-action { margin: 1px; padding: 2px; border-radius: 3px; } \
            .statusbar__workspace-action.primary { background-color: #123456; } \
            .statusbar__workspace-action:hover { background-color: #abcdef; } \
            .statusbar__focused-title { font-size: 17px; }";
        bar.set_stylesheet(sheet).unwrap();
        let styled = bar.scene.targets[active_index].bounds;
        assert_eq!(
            bar.scene.hit_test(
                styled.x + styled.width / 2.0,
                styled.y + styled.height / 2.0
            ),
            Some(UiAction::FocusWorkspace(WorkspaceId(1)))
        );
        for (index, target) in bar.scene.targets.iter().enumerate() {
            assert_eq!(
                bar.toolkit_scene.bounds(ElementId(50_000 + index as u64)),
                Some(target.bounds),
                "action target follows its toolkit element"
            );
        }
        let active = bar
            .toolkit_scene
            .computed_style(ElementId(50_000 + active_index as u64))
            .unwrap();
        assert_eq!(active.padding, knave_ui::toolkit::Insets::all(2.0));
        assert_eq!(active.margin, knave_ui::toolkit::Insets::all(1.0));
        assert_eq!(active.style.radius, 3.0);
        assert_eq!(
            active
                .style
                .background
                .as_ref()
                .and_then(|paint| paint.fill),
            Some(Color::rgba(0x12, 0x34, 0x56, 255))
        );
        let hover = bar
            .toolkit_scene
            .computed_style_for(
                ElementId(50_000 + idle_index as u64),
                knave_ui::toolkit::InteractionState::default().hovered(true),
            )
            .unwrap();
        assert_eq!(
            hover.style.background.as_ref().and_then(|paint| paint.fill),
            Some(Color::rgba(0xab, 0xcd, 0xef, 255))
        );
        assert_eq!(
            bar.toolkit_scene
                .computed_style(ElementId(60_008))
                .unwrap()
                .style
                .text
                .font_size,
            17.0
        );
        bar.set_theme(knave_ui::toolkit::Theme::Light).unwrap();
        assert_eq!(bar.toolkit_scene.theme(), knave_ui::toolkit::Theme::Light);
        let light_hover = bar
            .toolkit_scene
            .computed_style_for(
                ElementId(50_000 + idle_index as u64),
                knave_ui::toolkit::InteractionState::default().hovered(true),
            )
            .unwrap();
        assert_eq!(
            light_hover
                .style
                .background
                .as_ref()
                .and_then(|paint| paint.fill),
            Some(Color::rgba(0xab, 0xcd, 0xef, 255)),
            "theme changes keep the application hover override"
        );
        assert_eq!(
            bar.toolkit_scene
                .computed_style(ElementId(50_000 + active_index as u64))
                .unwrap()
                .style
                .background
                .as_ref()
                .and_then(|paint| paint.fill),
            Some(Color::rgba(0x12, 0x34, 0x56, 255)),
            "theme changes keep the application stylesheet override"
        );
    }

    #[test]
    fn status_bar_uses_toolkit_palette_and_an_accent_notification_badge() {
        let mut snapshot = desktop();
        snapshot.workspaces[0].window_count = 1;
        snapshot.windows.push(knave_desktop_api::WindowSummary {
            pid: None,
            geometry: None,
            id: knave_desktop_api::WindowId(9),
            title: "Focused editor".into(),
            app_id: "org.example.Editor".into(),
            workspace: WorkspaceId(1),
            focused: true,
            minimized: false,
            floating: false,
            fullscreen: false,
            maximized: false,
        });
        let mut notifications = NotificationSnapshot {
            owned: true,
            ..Default::default()
        };
        notifications
            .notifications
            .push(knave_desktop_api::notifications::Notification {
                unread: true,
                ..Default::default()
            });
        let applet = Applet {
            id: 7,
            title: "Fixture applet".into(),
            image: None,
            attention: false,
        };
        let mut bar = StatusBar::new(
            1,
            1280.0,
            36.0,
            Some(&snapshot),
            true,
            Some(&notifications),
            &[applet],
        );

        fn fill(bar: &StatusBar, id: u64) -> Option<Color> {
            bar.toolkit_scene
                .computed_style(ElementId(id))
                .unwrap_or_else(|| panic!("missing status bar toolkit element {id}"))
                .style
                .background
                .and_then(|paint| paint.fill)
        }
        fn palette(theme: knave_ui::toolkit::Theme, token: &str) -> Color {
            let mut scene = ToolkitScene::new(Element::new(1, Widget::Panel)).unwrap();
            scene.set_theme(theme).unwrap();
            scene
                .set_stylesheet(&format!("panel {{ background-color: var({token}); }}"))
                .unwrap();
            scene
                .computed_style(ElementId(1))
                .unwrap()
                .style
                .background
                .unwrap()
                .fill
                .unwrap()
        }
        for theme in [
            knave_ui::toolkit::Theme::Dark,
            knave_ui::toolkit::Theme::Light,
        ] {
            bar.set_theme(theme).unwrap();
            assert_eq!(fill(&bar, 1), Some(palette(theme, "--panel-surface")));
            assert_eq!(fill(&bar, 100_010), Some(palette(theme, "--accent")));
            let badge = bar
                .toolkit_scene
                .computed_style(ElementId(100_011))
                .unwrap();
            assert_eq!(badge.style.text.color, palette(theme, "--on-accent"));
            for id in [1, 64_000, 64_999, 66_000, 68_000, 64_001] {
                let style = bar.toolkit_scene.computed_style(ElementId(id)).unwrap();
                assert!(style.outline.is_none_or(|outline| outline.width == 0.0));
            }
        }
    }

    #[test]
    fn notification_count_and_dnd_state_remain_in_the_styled_scene() {
        let mut notifications = NotificationSnapshot {
            owned: true,
            dnd: true,
            ..Default::default()
        };
        notifications
            .notifications
            .push(knave_desktop_api::notifications::Notification {
                unread: true,
                ..Default::default()
            });
        let bar = StatusBar::new(
            1,
            800.0,
            36.0,
            Some(&desktop()),
            true,
            Some(&notifications),
            &[],
        );
        assert!(bar.scene.nodes().iter().any(|node| matches!(node,
            UiNode::Label { id, text, .. } if id.0 == 40_011 && text == "1")));
        assert!(bar.scene.nodes().iter().any(|node| matches!(node,
            UiNode::Label { id, text, .. } if id.0 == 40_012 && text == "z")));
        assert!(
            bar.scene
                .hit_targets()
                .any(|(_, action)| action == UiAction::ToggleNotifications)
        );
    }
}
