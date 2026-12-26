//! Workspace-first overview with a compact minimized-window icon tray.
mod drag;
pub(crate) mod icons;
pub(crate) mod loader;
mod pins_reload;
mod view;
mod watch;
use knave_apps::{Catalog, Environment};
use knave_desktop_api::{
    DesktopCommand, DesktopSnapshot, OverviewPane, OverviewWindowAction, WindowId, WindowSummary,
    WorkspaceId,
};
use knave_icons::IconLookup;
use knave_ui::{DisplayList, toolkit::*};
use knave_wayland::{Application, HostRequest};
use loader::{Done, Job, Loader};
use std::collections::HashMap;

const SEARCH: ElementId = ElementId(2);
#[cfg(test)]
use knave_shell_ui::status_bar::STATUS_BAR_HEIGHT;
use knave_shell_ui::status_bar::StatusBar;
const MAX_WINDOWS: usize = 1024;
const MAX_WORKSPACES: usize = 128;
const PAGE_SIZE: usize = 5;
const MAX_RESULTS: usize = 64;

#[derive(Clone, Copy)]
struct PaneGeometry {
    workspace: WorkspaceId,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    card: ElementId,
}

#[derive(Clone)]
enum Target {
    Workspace(WorkspaceId),
    EnterWorkspace(WorkspaceId),
    StatusBar(knave_shell_ui::UiAction),
    Window(WindowId),
    WindowControl(WindowId, OverviewWindowAction),
    App(usize),
    AllApps,
    Page(bool),
    DockWindow(WindowId),
    DockApp { app_id: String, pin: bool },
    DockPage(bool),
    WorkspaceStripPage(bool),
}

/// The catalog loads on a worker after the first query or when a snapshot
/// first shows minimized windows, so neither startup nor typing ever waits on
/// the filesystem.
enum Apps {
    Unloaded,
    Loading,
    Ready(Catalog),
    Unavailable,
}

fn app_element(index: usize) -> ElementId {
    ElementId(0x300_0000_0000 + index as u64)
}

pub struct Overview {
    snapshot: Option<DesktopSnapshot>,
    notifications: Option<knave_desktop_api::notifications::NotificationSnapshot>,
    bar_config: knave_config::bar::BarConfig,
    system_status: knave_shell_ui::status_icons::SystemStatus,
    applets: Vec<knave_shell_ui::status_bar::Applet>,
    plugin_items: Vec<knave_shell_ui::status_bar::PluginItem>,
    focused_icon: Option<knave_ui::UiImage>,
    theme: knave_ui::toolkit::Theme,
    notifications_enabled: bool,
    notifications_after_hide: bool,
    quick_settings_after_hide: bool,
    panes: Vec<PaneGeometry>,
    main_pane: Option<knave_ui::Rect>,
    hovered_window: Option<WindowId>,
    window_drag: Option<drag::WindowDrag>,
    pane_cards: Vec<(ElementId, WorkspaceId, ElementId)>,
    workspace: Option<WorkspaceId>,
    scene: Scene,
    display: DisplayList,
    targets: HashMap<ElementId, Target>,
    dock_hit_regions: Vec<(knave_ui::Rect, String)>,
    dock_context: Option<(String, [f32; 2])>,
    dock_context_menu_bounds: Option<knave_ui::Rect>,
    window_ids: HashMap<WindowId, ElementId>,
    next_id: u64,
    query: TextEdit,
    apps: Apps,
    /// A ready catalog loaded by a worker that has since stopped, along with its
    /// application watch; the next visit reloads it in the background.
    catalog_stale: bool,
    icons: icons::Icons,
    loader: Option<Loader>,
    /// Consumed when the worker starts.
    lookup: Option<IconLookup>,
    catalog_env: Option<Environment>,
    pinned_apps: Vec<String>,
    pins_reload: Option<pins_reload::PinsReload>,
    waker: Option<knave_wayland::Waker>,
    /// Enter arrived while the catalog was still loading.
    launch_when_ready: bool,
    page: usize,
    dock_page: usize,
    result_page: usize,
    all_apps: bool,
    workspace_scroll_offset: usize,
    connected: bool,
    size: [f32; 2],
    dirty: bool,
    pending: bool,
    hide_after_action: bool,
    request: Option<HostRequest>,
    error: Option<String>,
    surface_focused: bool,
    background_pressed: bool,
    pointer: Option<[f32; 2]>,
}
impl Default for Overview {
    fn default() -> Self {
        Self::new()
    }
}
impl Overview {
    fn bar_height(&self) -> f32 {
        f32::from(self.bar_config.height)
    }
    fn bottom_bar(&self) -> bool {
        self.bar_config.position == knave_config::bar::BarPosition::Bottom
    }
    fn bar_y(&self) -> f32 {
        if self.bottom_bar() {
            self.size[1] - self.bar_height()
        } else {
            0.
        }
    }
    fn status_bar_component(&self, width: f32) -> StatusBar {
        let mut bar = StatusBar::with_plugins(
            0,
            width,
            self.bar_height(),
            self.snapshot.as_ref(),
            self.notifications_enabled,
            self.notifications.as_ref(),
            &self.applets,
            self.focused_icon.as_ref(),
            knave_shell_ui::status_bar::CurrentWorkspace::Focused,
            self.system_status,
            &self.bar_config,
            &self.plugin_items,
            None,
        );
        bar.set_user_policy(
            self.scene.theme_policy(),
            self.scene.user_theme_stylesheet(),
        )
        .expect("selected shell theme stylesheet is valid");
        bar
    }
    pub fn new() -> Self {
        Self::with_theme(knave_ui::toolkit::Theme::Dark)
    }
    pub fn with_theme(theme: knave_ui::toolkit::Theme) -> Self {
        let mut scene = Scene::new(Element::new(0, Widget::Panel)).expect("valid empty scene");
        scene
            .set_desktop_theme(theme, knave_shell_ui::styles::STYLESHEET)
            .expect("bundled shell theme stylesheet is valid");
        Self {
            display: DisplayList::default(),
            snapshot: None,
            notifications: None,
            bar_config: Default::default(),
            system_status: Default::default(),
            applets: Vec::new(),
            plugin_items: Vec::new(),
            focused_icon: None,
            theme,
            notifications_enabled: true,
            notifications_after_hide: false,
            quick_settings_after_hide: false,
            panes: Vec::new(),
            main_pane: None,
            hovered_window: None,
            window_drag: None,
            pane_cards: Vec::new(),
            workspace: None,
            scene,
            targets: HashMap::new(),
            dock_hit_regions: Vec::new(),
            dock_context: None,
            dock_context_menu_bounds: None,
            window_ids: HashMap::new(),
            next_id: 100_000,
            query: TextEdit::new("").expect("empty text"),
            apps: Apps::Unloaded,
            catalog_stale: false,
            icons: icons::Icons::default(),
            loader: None,
            lookup: None,
            catalog_env: None,
            pinned_apps: Vec::new(),
            pins_reload: None,
            waker: None,
            launch_when_ready: false,
            page: 0,
            dock_page: 0,
            result_page: 0,
            all_apps: false,
            workspace_scroll_offset: 0,
            connected: false,
            size: [0.0; 2],
            dirty: true,
            pending: false,
            hide_after_action: false,
            request: None,
            error: None,
            surface_focused: true,
            background_pressed: false,
            pointer: None,
        }
    }
    /// Use an already-loaded catalog instead of scanning the XDG directories.
    pub fn with_catalog(mut self, catalog: Catalog) -> Self {
        self.apps = Apps::Ready(catalog);
        self
    }
    pub fn with_icon_lookup(mut self, lookup: IconLookup) -> Self {
        self.lookup = Some(lookup);
        self
    }
    /// Scan these directories instead of the process's XDG environment.
    pub fn with_catalog_environment(mut self, env: Environment) -> Self {
        self.catalog_env = Some(env);
        self
    }
    /// Desktop-file IDs shown before apps running in the active workspace.
    pub fn with_pinned_apps(mut self, pinned_apps: Vec<String>) -> Self {
        self.pinned_apps = pinned_apps;
        if !self.pinned_apps.is_empty() {
            self.ensure_catalog();
        }
        self
    }
    /// True while the worker still owes the UI a catalog or icons.
    pub fn is_loading(&self) -> bool {
        matches!(self.apps, Apps::Loading) || self.icons.is_loading()
    }
    fn absorb_pins(&mut self) {
        if let Some(pins) = self
            .pins_reload
            .as_ref()
            .and_then(pins_reload::PinsReload::take)
        {
            self.pinned_apps = pins;
            self.dock_page = 0;
            if !self.pinned_apps.is_empty() {
                self.ensure_catalog();
            }
            self.dirty = true;
        }
    }
    pub fn browsed_workspace(&self) -> Option<WorkspaceId> {
        self.workspace
    }
    pub fn snapshot(&self) -> Option<&DesktopSnapshot> {
        self.snapshot.as_ref()
    }
    pub fn scene(&self) -> &Scene {
        &self.scene
    }
    fn window(&self, id: WindowId) -> Option<&WindowSummary> {
        self.snapshot.as_ref()?.windows.iter().find(|w| w.id == id)
    }
    fn minimized(&self, ws: WorkspaceId) -> Vec<&WindowSummary> {
        self.snapshot.as_ref().map_or_else(Vec::new, |s| {
            s.windows
                .iter()
                .filter(|w| w.workspace == ws && w.minimized)
                .collect()
        })
    }
    fn browse(&mut self, ws: WorkspaceId) {
        if !self.pending
            && self.workspace != Some(ws)
            && self
                .snapshot
                .as_ref()
                .is_some_and(|s| s.workspaces.iter().any(|w| w.workspace == ws))
        {
            self.dispatch(DesktopCommand::FocusWorkspace { workspace: ws });
            self.hide_after_action = false;
        }
    }

    fn adjacent(&mut self, next: bool) {
        let Some(s) = &self.snapshot else { return };
        let Some(index) = s
            .workspaces
            .iter()
            .position(|w| Some(w.workspace) == self.workspace)
        else {
            return;
        };
        let target = if next {
            index.saturating_add(1)
        } else {
            index.saturating_sub(1)
        };
        if let Some(w) = s.workspaces.get(target) {
            self.browse(w.workspace);
        }
    }
    fn dispatch(&mut self, command: DesktopCommand) {
        if !self.connected {
            self.error = Some("Desktop connection unavailable".into());
            self.dirty = true;
        } else if !self.pending {
            self.hide_after_action = !matches!(
                command,
                DesktopCommand::SetOverviewVisible { .. }
                    | DesktopCommand::ControlOverviewWindow { .. }
                    | DesktopCommand::MoveOverviewWindowToWorkspace { .. }
            );
            self.request = Some(HostRequest::Desktop(command));
            self.pending = true;
            self.error = None;
            self.dirty = true;
        }
    }
    fn activate(&mut self, id: ElementId) {
        if self.pending {
            return;
        }
        match self.targets.get(&id).cloned() {
            Some(Target::Workspace(ws)) => self.browse(ws),
            Some(Target::WorkspaceStripPage(next)) => self.page_workspace_strip(next),
            Some(Target::EnterWorkspace(ws)) => {
                self.dispatch(DesktopCommand::FocusWorkspace { workspace: ws })
            }
            Some(Target::StatusBar(knave_shell_ui::UiAction::FocusWorkspace(ws))) => {
                self.browse(ws)
            }
            Some(Target::StatusBar(knave_shell_ui::UiAction::OpenOverview)) => {
                // The overview is visible here, so the shared brand control hides it.
                if self.connected {
                    self.dispatch(DesktopCommand::SetOverviewVisible { visible: false });
                }
            }
            Some(Target::StatusBar(knave_shell_ui::UiAction::ToggleQuickSettings)) => {
                if self.connected {
                    self.quick_settings_after_hide = true;
                    self.dispatch(DesktopCommand::SetOverviewVisible { visible: false });
                }
            }
            Some(Target::StatusBar(knave_shell_ui::UiAction::ToggleNotifications)) => {
                if self.connected {
                    self.notifications_after_hide = true;
                    self.dispatch(DesktopCommand::SetOverviewVisible { visible: false });
                }
            }
            Some(Target::StatusBar(knave_shell_ui::UiAction::Applet(id))) => {
                self.request = Some(HostRequest::Applet(id));
            }
            Some(Target::StatusBar(knave_shell_ui::UiAction::PluginItem(id))) => {
                self.request = Some(HostRequest::PluginItem(id));
            }
            Some(Target::StatusBar(_)) => {}
            Some(Target::WindowControl(window, control))
                if self.hovered_preview().is_some_and(|(id, _)| id == window) =>
            {
                self.dispatch(DesktopCommand::ControlOverviewWindow { window, control });
            }
            Some(Target::WindowControl(..)) => {}
            Some(Target::Window(id)) => {
                if let Some(window) = self.window(id) {
                    self.dispatch(if window.minimized {
                        DesktopCommand::RestoreWindow { window: id }
                    } else {
                        DesktopCommand::FocusWindow { window: id }
                    });
                }
            }
            Some(Target::App(index)) => self.launch(index),
            Some(Target::AllApps) => {
                self.all_apps = !self.all_apps;
                self.result_page = 0;
                if self.all_apps {
                    self.clear_search();
                    self.ensure_catalog();
                } else {
                    self.clear_query();
                }
                self.dirty = true;
            }
            Some(Target::DockWindow(id)) => {
                if let Some(window) = self.window(id) {
                    self.dispatch(if window.minimized {
                        DesktopCommand::RestoreWindow { window: id }
                    } else {
                        DesktopCommand::FocusWindow { window: id }
                    });
                }
            }
            Some(Target::DockApp { app_id, pin }) => {
                let mut document = match knave_config::ConfigDocument::at_default_path() {
                    Ok(document) => document,
                    Err(error) => {
                        self.error = Some(error.to_string());
                        self.dirty = true;
                        return;
                    }
                };
                let mut config = document.config().clone();
                let existing = config.shell.pinned_apps.iter().position(|item| {
                    view::desktop_id_key(item) == view::desktop_id_key(&app_id)
                        || matches!(&self.apps, Apps::Ready(catalog) if view::catalog_index(catalog, item)
                            .and_then(|index| catalog.get(index))
                            .is_some_and(|app| view::desktop_id_key(&app.id) == view::desktop_id_key(&app_id)))
                });
                if pin && existing.is_none() {
                    config.shell.pinned_apps.push(app_id);
                } else if !pin && let Some(index) = existing {
                    config.shell.pinned_apps.remove(index);
                }
                match document.write(config) {
                    Ok(()) => self.pinned_apps = document.config().shell.pinned_apps.clone(),
                    Err(error) => self.error = Some(error.to_string()),
                }
                self.dirty = true;
            }
            Some(Target::Page(next)) => {
                let page = if self.query.text().is_empty() && !self.all_apps {
                    &mut self.page
                } else {
                    &mut self.result_page
                };
                *page = if next {
                    page.saturating_add(1)
                } else {
                    page.saturating_sub(1)
                };
                self.dirty = true;
            }
            Some(Target::DockPage(next)) => {
                self.dock_page = if next {
                    self.dock_page.saturating_add(1)
                } else {
                    self.dock_page.saturating_sub(1)
                };
                self.dirty = true;
            }
            None => {}
        }
    }
    fn launch(&mut self, index: usize) {
        if let Apps::Ready(catalog) = &self.apps
            && let Some(app) = catalog.get(index)
        {
            let argv = app.argv.clone();
            self.dispatch(DesktopCommand::Spawn { argv });
        }
    }
    fn clear_query(&mut self) {
        self.clear_search();
        self.all_apps = false;
    }
    fn clear_search(&mut self) {
        let _ = self.scene.set_focus(None);
        self.query = TextEdit::new("").expect("empty text");
        self.scene
            .set_widget(SEARCH, Widget::TextInput(self.query.clone()))
            .expect("search input exists in the overview scene");
        self.result_page = 0;
        self.dirty = true;
    }
    fn reset_view(&mut self) {
        self.query = TextEdit::new("").expect("empty text");
        // Drop the old text widget and its captured input as well as the model,
        // so a late key release cannot copy the old query back into state.
        let user_theme_css = self.scene.user_theme_stylesheet().to_owned();
        let policy = self.scene.theme_policy();
        self.scene = Scene::new(Element::new(0, Widget::Panel)).expect("valid empty scene");
        self.scene
            .set_theme_policy_stylesheets(
                policy,
                knave_shell_ui::styles::STYLESHEET,
                &user_theme_css,
            )
            .expect("selected shell theme stylesheet is valid");
        self.targets.clear();
        self.panes.clear();
        self.pane_cards.clear();
        self.main_pane = None;
        self.hovered_window = None;
        self.window_drag = None;
        self.workspace = None;
        self.page = 0;
        self.dock_page = 0;
        self.result_page = 0;
        self.all_apps = false;
        self.workspace_scroll_offset = 0;
        self.launch_when_ready = false;
        self.hide_after_action = false;
        self.background_pressed = false;
        self.pointer = None;
        self.error = None;
        self.dirty = true;
    }
    fn is_background(&self, point: [f32; 2]) -> bool {
        // Disabled paging controls and empty catalog space still belong to the panel.
        let in_catalog = self.scene.bounds(ElementId(40)).is_some_and(|bounds| {
            point[0] >= bounds.x
                && point[0] < bounds.x + bounds.width
                && point[1] >= bounds.y
                && point[1] < bounds.y + bounds.height
        });
        !in_catalog && self.scene.hit_test(point).is_none()
    }

    fn pane_corner_radius(&self, element: ElementId) -> Option<u16> {
        let radius = self.scene.computed_style(element)?.style.radius;
        if !radius.is_finite() || radius < 0.0 {
            return None;
        }
        Some(
            radius
                .round()
                .clamp(0.0, f32::from(knave_desktop_api::MAX_OVERVIEW_PANE_RADIUS))
                as u16,
        )
    }
    fn search_page_size(&self) -> usize {
        (((self.size[1]
            - self.bar_height()
            - 28.0f32.min(self.size[1] * 0.04)
            - 54.0f32.min(self.size[1] * 0.15)
            // Keep its gap, 62px heading, 48px footer, and bottom dock visible.
            - 12.0
            - 110.0
            - 80.0)
            / 60.0)
            .floor() as usize)
            .clamp(1, 8)
    }
    /// Validate the composition without a Wayland connection or GPU.
    pub fn check(&mut self, size: [f32; 2]) -> Result<(), UiError> {
        self.size = size;
        let mut scene = Scene::new(self.compose())?;
        scene
            .set_theme_policy_stylesheets(
                self.scene.theme_policy(),
                knave_shell_ui::styles::STYLESHEET,
                self.scene.user_theme_stylesheet(),
            )
            .expect("selected shell theme stylesheet is valid");
        Ok(())
    }
    fn loader(&mut self) -> &Loader {
        if self.loader.is_none() {
            let lookup = self.lookup.take().unwrap_or_else(IconLookup::from_process);
            self.loader = Some(Loader::start(lookup, self.waker.clone()));
        }
        self.loader.as_ref().expect("started above")
    }
    fn ensure_catalog(&mut self) {
        let unloaded = matches!(self.apps, Apps::Unloaded);
        if !unloaded && !self.catalog_stale {
            return;
        }
        let env = self
            .catalog_env
            .clone()
            .unwrap_or_else(Environment::from_process);
        let submitted = self.loader().submit(Job::Catalog(env));
        if unloaded {
            self.apps = if submitted {
                Apps::Loading
            } else {
                Apps::Unavailable
            };
        } else if submitted {
            // Keep showing the stale catalog until its replacement arrives.
            self.catalog_stale = false;
        }
    }
    /// Move finished worker results into UI state.
    fn absorb(&mut self) {
        let done = match &self.loader {
            Some(loader) => loader.take(),
            None => return,
        };
        for result in done {
            match result {
                Done::Catalog(Ok(catalog)) => {
                    if catalog.truncated() {
                        eprintln!("knave-shell: application catalog is incomplete (scan limit)");
                    }
                    // Catalog indexes can now name different apps; do not retain row focus.
                    if self.scene.focus() != Some(SEARCH) {
                        let _ = self.scene.set_focus(None);
                    }
                    self.apps = Apps::Ready(catalog);
                    self.result_page = 0;
                    if std::mem::take(&mut self.launch_when_ready)
                        && let Some(&index) = self.search().first()
                    {
                        self.launch(index);
                    }
                }
                Done::Catalog(Err(error)) => {
                    eprintln!("knave-shell: {error}");
                    if !matches!(self.apps, Apps::Ready(_)) {
                        self.apps = Apps::Unavailable;
                    }
                    self.launch_when_ready = false;
                }
                Done::Icon(name, image) => self.icons.finish(name, image),
            }
            self.dirty = true;
        }
    }
    /// Catalog indexes for the current query, best match first.
    fn search(&self) -> Vec<usize> {
        match &self.apps {
            Apps::Ready(catalog) if self.all_apps && self.query.text().trim().is_empty() => {
                (0..catalog.len()).collect()
            }
            Apps::Ready(catalog) => catalog.search(self.query.text(), MAX_RESULTS),
            Apps::Unloaded | Apps::Loading | Apps::Unavailable => Vec::new(),
        }
    }
    fn sync_query(&mut self) {
        if let Some(Widget::TextInput(edit)) = self.scene.widget(SEARCH) {
            let changed = self.query.text() != edit.text();
            self.query = edit.clone();
            if changed {
                self.launch_when_ready = false;
                if !self.query.text().is_empty() {
                    self.ensure_catalog();
                }
                self.result_page = 0;
                self.dirty = true;
            }
        }
    }
    fn rebuild(&mut self, text: &mut dyn TextMeasurer) {
        let focus = self.scene.focus();
        let user_theme_css = self.scene.user_theme_stylesheet().to_owned();
        let policy = self.scene.theme_policy();
        let root = self.compose_with_context_menu(Some((text, policy, &user_theme_css)));
        match Scene::new(root) {
            Ok(mut scene) => {
                if let Err(error) = scene.set_theme_policy_stylesheets(
                    policy,
                    knave_shell_ui::styles::STYLESHEET,
                    &user_theme_css,
                ) {
                    self.host_error(&format!("Could not apply appearance theme: {error}"));
                    return;
                }
                scene.layout(self.size, text);
                if !self.surface_focused {
                    scene.event(Input::FocusLost);
                }
                if let Some(id) = focus {
                    let _ = scene.set_focus(Some(id));
                }
                if scene.focus().is_none() {
                    let fallback = if !self.query.text().is_empty() {
                        Some(SEARCH)
                    } else {
                        self.targets.iter().find_map(|(id, t)| {
                            matches!(t, Target::EnterWorkspace(_)).then_some(*id)
                        })
                    };
                    let _ = scene.set_focus(fallback);
                }
                if let Some(p) = self.pointer
                    && self.active_drag().is_none()
                {
                    scene.event(Input::PointerMove(p));
                }
                self.scene = scene;
            }
            Err(error) => {
                self.error = Some(error.to_string());
            }
        }
        self.dirty = false;
    }
    fn scroll_workspace_grid(&mut self, position: [f32; 2], delta: [f32; 2]) -> bool {
        let Some(viewport) = self.scene.bounds(ElementId(0x120_0000_0000)) else {
            return false;
        };
        if position[0] < viewport.x
            || position[0] >= viewport.x + viewport.width
            || position[1] < viewport.y
            || position[1] >= viewport.y + viewport.height
        {
            return false;
        }
        let Some(snapshot) = &self.snapshot else {
            return false;
        };
        let max_offset = snapshot
            .workspaces
            .len()
            .saturating_sub(self.workspace_strip_capacity());
        let direction = if delta[1] != 0.0 { delta[1] } else { delta[0] };
        if !direction.is_finite() || direction == 0.0 {
            return false;
        }
        let next = if direction > 0.0 {
            self.workspace_scroll_offset
                .saturating_add(1)
                .min(max_offset)
        } else {
            self.workspace_scroll_offset.saturating_sub(1)
        };
        if next == self.workspace_scroll_offset {
            return false;
        }
        self.workspace_scroll_offset = next;
        self.dirty = true;
        true
    }

    fn page_workspace_strip(&mut self, next: bool) {
        let capacity = self.workspace_strip_capacity();
        let count = self.snapshot.as_ref().map_or(0, |s| s.workspaces.len());
        let max_offset = count.saturating_sub(capacity);
        let page = capacity.saturating_sub(1);
        let offset = if next {
            self.workspace_scroll_offset
                .saturating_add(page)
                .min(max_offset)
        } else {
            self.workspace_scroll_offset.saturating_sub(page)
        };
        if offset != self.workspace_scroll_offset {
            self.workspace_scroll_offset = offset;
            self.dirty = true;
        }
    }

    fn workspace_strip_capacity(&self) -> usize {
        let item_gap = 10.0;
        let pad = (self.size[0] * 0.045).clamp(12.0, 64.0);
        let width = (self.size[0] - 2.0 * pad - 84.0).max(1.0);
        (((width + item_gap) / (132.0 + item_gap)).floor() as usize).max(1)
    }
}
impl Application for Overview {
    fn theme_policy_changed(
        &mut self,
        policy: knave_ui::toolkit::ThemePolicy,
        css: &str,
    ) -> Result<(), knave_ui::toolkit::StylesheetError> {
        self.scene
            .set_theme_policy_stylesheets(policy, knave_shell_ui::styles::STYLESHEET, css)?;
        self.theme = policy.scheme;
        self.dirty = true;
        Ok(())
    }
    fn system_status(&mut self, status: knave_shell_ui::status_icons::SystemStatus) {
        self.system_status = status;
    }
    fn applets(&mut self, applets: &[knave_shell_ui::status_bar::Applet]) {
        self.applets = applets.to_vec();
        self.dirty = true;
    }
    fn plugin_items(&mut self, items: &[knave_shell_ui::status_bar::PluginItem]) {
        self.plugin_items = items.to_vec();
        self.dirty = true;
    }
    fn bar_config_changed(&mut self, config: &knave_config::bar::BarConfig) {
        self.bar_config = config.clone();
        self.dirty = true;
    }
    fn bar_applet_at(&self, point: [f32; 2]) -> Option<u64> {
        self.targets.iter().find_map(|(element, target)| {
            if let Target::StatusBar(knave_shell_ui::UiAction::Applet(id)) = target
                && view::contains(self.scene.bounds(*element)?, point)
            {
                Some(*id)
            } else {
                None
            }
        })
    }
    fn uses_status_bar(&self) -> bool {
        true
    }
    fn notifications_enabled(&mut self, enabled: bool) {
        self.notifications_enabled = enabled;
        self.dirty = true;
    }
    fn notification_snapshot(
        &mut self,
        snapshot: Option<&knave_desktop_api::notifications::NotificationSnapshot>,
    ) {
        self.notifications = snapshot.cloned();
        self.dirty = true;
    }
    fn uses_desktop(&self) -> bool {
        true
    }
    fn desktop_snapshot(&mut self, snapshot: &DesktopSnapshot) {
        let owner = snapshot
            .workspaces
            .iter()
            .find(|workspace| workspace.active)
            .and_then(|workspace| workspace.owner.as_deref());
        let local_workspaces = snapshot
            .workspaces
            .iter()
            .filter(|workspace| owner.is_none() || workspace.owner.as_deref() == owner);
        if snapshot.windows.len() > MAX_WINDOWS || local_workspaces.clone().count() > MAX_WORKSPACES
        {
            self.connected = false;
            // Cancel an activation not yet handed to the host against the rejected model.
            if matches!(self.request, Some(HostRequest::Desktop(_))) {
                self.request = None;
                self.pending = false;
            }
            self.host_error("Desktop exceeds the supported overview capacity");
            return;
        }
        let mut local_snapshot = snapshot.clone();
        if owner.is_some() {
            local_snapshot.workspaces = local_workspaces.cloned().collect();
            let workspace_ids: std::collections::HashSet<_> = local_snapshot
                .workspaces
                .iter()
                .map(|w| w.workspace)
                .collect();
            local_snapshot
                .windows
                .retain(|w| workspace_ids.contains(&w.workspace));
        }
        let snapshot = &local_snapshot;
        if self.snapshot.as_ref() == Some(snapshot) && self.connected {
            return;
        }
        if self.surface_visible() != snapshot.overview_visible {
            self.reset_view();
        }
        self.connected = true;
        self.error = None;
        if !snapshot.overview_visible {
            self.hide_after_action = false;
        }
        let previous = self.workspace;
        self.workspace = snapshot
            .workspaces
            .iter()
            .find(|w| w.active)
            .or(snapshot.workspaces.first())
            .map(|w| w.workspace);
        if self.workspace != previous {
            self.page = 0;
            self.dock_page = 0;
            // Workspace-specific controls can vanish with the switch, but a
            // search in progress keeps its focus so typing continues.
            if self.scene.focus() != Some(SEARCH) {
                let _ = self.scene.set_focus(None);
            }
        }
        self.window_ids
            .retain(|id, _| snapshot.windows.iter().any(|w| w.id == *id));
        for w in &snapshot.windows {
            if !self.window_ids.contains_key(&w.id) {
                self.window_ids.insert(w.id, ElementId(self.next_id));
                self.next_id += 1;
            }
        }
        self.snapshot = Some(local_snapshot);
        self.revalidate_window_drag();
        // Minimized icons resolve through the catalog; warm it up before any
        // query when the desktop already reports minimized windows. This is
        // event-driven here, never on the frame path.
        if self.surface_visible() && (matches!(self.apps, Apps::Unloaded) || self.catalog_stale) {
            self.ensure_catalog();
        }
        self.dirty = true;
    }
    fn focused_app_icon(&mut self, app_id: Option<&str>, image: Option<&knave_ui::UiImage>) {
        if let Some(app_id) = app_id {
            let current_app = self.snapshot.as_ref().and_then(|snapshot| {
                let workspace = snapshot
                    .workspaces
                    .iter()
                    .find(|workspace| workspace.active)?;
                snapshot
                    .windows
                    .iter()
                    .find(|window| {
                        window.focused
                            && !window.minimized
                            && window.workspace == workspace.workspace
                    })
                    .map(|window| window.app_id.as_str())
            });
            if current_app != Some(app_id) {
                return;
            }
        }
        self.focused_icon = image.cloned();
        self.dirty = true;
    }
    fn desktop_unavailable(&mut self) {
        self.focused_icon = None;
        self.notifications_after_hide = false;
        self.quick_settings_after_hide = false;
        self.reset_view();
        self.connected = false;
        if self.request.take().is_some() {
            self.pending = false;
        }
        self.hide_after_action = false;
        self.host_error("Desktop connection unavailable — retrying");
    }
    fn overview_panes(&self) -> Option<Vec<OverviewPane>> {
        let mut panes = Vec::with_capacity(self.panes.len() + self.pane_cards.len());
        for pane in &self.panes {
            let Some(corner_radius) = self.pane_corner_radius(pane.card) else {
                continue;
            };
            panes.push(OverviewPane {
                workspace: pane.workspace,
                x: pane.x,
                y: pane.y,
                width: pane.width,
                height: pane.height,
                corner_radius,
            });
        }
        for (element, workspace, viewport) in &self.pane_cards {
            let (Some(card), Some(viewport)) =
                (self.scene.bounds(*element), self.scene.bounds(*viewport))
            else {
                continue;
            };
            let Some(visible) = card.intersection(viewport) else {
                continue;
            };
            if visible.width <= 4.0 || visible.height <= 4.0 {
                continue;
            }
            let Some(corner_radius) = self.pane_corner_radius(*element) else {
                continue;
            };
            panes.push(OverviewPane {
                workspace: *workspace,
                x: (visible.x + 2.0).round() as i32,
                y: (visible.y + 2.0).round() as i32,
                width: (visible.width - 4.0).round() as u32,
                height: (visible.height - 4.0).round() as u32,
                corner_radius,
            });
        }
        Some(panes)
    }
    fn desktop_action_finished(&mut self, result: Result<(), String>) {
        if !self.pending {
            return;
        }
        self.pending = false;
        let notifications_after_hide = std::mem::take(&mut self.notifications_after_hide);
        let quick_settings_after_hide = std::mem::take(&mut self.quick_settings_after_hide);
        match result {
            Ok(()) if quick_settings_after_hide => {
                self.request = Some(HostRequest::ToggleQuickSettings);
            }
            Ok(()) if notifications_after_hide => {
                self.request = Some(HostRequest::ToggleNotifications);
            }
            Ok(()) if self.hide_after_action && self.surface_visible() => {
                self.hide_after_action = false;
                self.dispatch(DesktopCommand::SetOverviewVisible { visible: false });
            }
            Ok(()) => self.hide_after_action = false,
            Err(error) => self.error = Some(error),
        }
        self.dirty = true;
    }
    fn host_error(&mut self, message: &str) {
        self.error = Some(message.chars().take(256).collect());
        self.dirty = true;
    }
    fn cursor(&self) -> CursorShape {
        if self.active_drag().is_some() {
            return CursorShape::Grabbing;
        }
        self.scene.cursor()
    }
    fn text_input(&self) -> Option<TextInputState> {
        self.scene.text_input_state()
    }
    fn take_request(&mut self) -> Option<HostRequest> {
        self.request.take()
    }
    fn should_close(&self) -> bool {
        false
    }
    fn surface_visible(&self) -> bool {
        self.connected
            && self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.overview_visible)
    }
    fn surface_unmapped(&mut self) {
        self.reset_view();
        self.panes.shrink_to_fit();
        self.pane_cards.shrink_to_fit();
        self.display = knave_ui::DisplayList::default();
        self.focused_icon = None;
        // The worker owns the application watch, and a pending catalog result
        // goes with it: reload on the next visit instead of trusting either.
        self.loader = None;
        match self.apps {
            Apps::Ready(_) => self.catalog_stale = true,
            Apps::Loading | Apps::Unavailable => self.apps = Apps::Unloaded,
            Apps::Unloaded => {}
        }
    }
    fn needs_frame(&self) -> bool {
        self.dirty
            || self.scene.needs_frame()
            || self
                .pins_reload
                .as_ref()
                .is_some_and(|worker| worker.has_update())
            || self.loader.as_ref().is_some_and(Loader::has_results)
    }
    fn set_waker(&mut self, waker: knave_wayland::Waker) {
        self.waker = Some(waker.clone());
        self.pins_reload = Some(pins_reload::PinsReload::start(waker));
    }
    fn input(&mut self, event: Input) {
        if self.window_drag_input(&event) {
            return;
        }
        if let Input::ContextMenu(point) = &event {
            self.dock_context = self
                .dock_hit_regions
                .iter()
                .find(|(rect, _)| view::contains(*rect, *point))
                .map(|(_, app)| (app.clone(), *point));
            self.dirty = true;
        }
        if let Input::Scroll { position, delta } = &event
            && self.query.text().is_empty()
            && self.scroll_workspace_grid(*position, *delta)
        {
            self.pointer = Some(*position);
        }
        match &event {
            Input::FocusGained => self.surface_focused = true,
            Input::FocusLost => {
                self.surface_focused = false;
                self.background_pressed = false;
            }
            Input::PointerMove(p) => self.pointer = Some(*p),
            Input::PointerLeave => {
                self.pointer = None;
                self.background_pressed = false;
            }
            Input::PointerDown(p) => {
                if !self
                    .dock_context_menu_bounds
                    .is_some_and(|rect| view::contains(rect, *p))
                    && self.dock_context.take().is_some()
                {
                    self.dirty = true;
                }
                self.background_pressed = self.is_background(*p);
            }
            Input::PointerUp(p) => {
                if self.background_pressed && self.is_background(*p) {
                    if self.query.text().is_empty() {
                        self.dispatch(DesktopCommand::SetOverviewVisible { visible: false });
                    } else {
                        self.clear_query();
                    }
                }
                self.background_pressed = false;
            }
            Input::Key {
                key,
                pressed: true,
                repeat,
                modifiers,
            } => {
                if self.dock_context.take().is_some() {
                    self.dirty = true;
                }
                if *key == Key::Escape && !repeat {
                    self.dispatch(DesktopCommand::SetOverviewVisible { visible: false });
                    return;
                }
                if *key == Key::Character('k') && modifiers.control {
                    let _ = self.scene.set_focus(Some(SEARCH));
                    return;
                }
                if matches!(key, Key::Left | Key::Right)
                    && (modifiers.alt
                        || (self.query.text().is_empty() && self.scene.focus() != Some(SEARCH)))
                {
                    self.adjacent(*key == Key::Right);
                    return;
                }
                if *key == Key::Enter && !repeat && self.scene.focus() == Some(SEARCH) {
                    if let Some(&index) = self
                        .search()
                        .get(self.result_page * self.search_page_size())
                    {
                        self.launch(index);
                    } else if matches!(self.apps, Apps::Loading) {
                        self.launch_when_ready = true;
                    }
                    return;
                }
                if *key == Key::Down
                    && self.scene.focus() == Some(SEARCH)
                    && !self.query.text().is_empty()
                {
                    if let Some(&index) = self
                        .search()
                        .get(self.result_page * self.search_page_size())
                    {
                        let _ = self.scene.set_focus(Some(app_element(index)));
                    }
                    return;
                }
            }
            Input::Text(value)
                if value.chars().any(|c| !c.is_control()) && self.surface_focused =>
            {
                let _ = self.scene.set_focus(Some(SEARCH));
            }
            _ => {}
        }
        if matches!(event, Input::PointerMove(_) | Input::PointerLeave)
            && self.hovered_preview().map(|(window, _)| window) != self.hovered_window
        {
            self.dirty = true;
        }
        let result = self.scene.event(event);
        self.sync_query();
        match result.action {
            Some(Action::Activated(id)) => self.activate(id),
            Some(Action::Selected(owner, 1)) => self.activate(owner),
            Some(Action::Copy(value) | Action::Cut { copied: value, .. }) => {
                if !self.pending {
                    self.request = Some(HostRequest::Copy(value));
                }
            }
            Some(Action::RequestPaste(id)) if !self.pending => {
                self.request = Some(HostRequest::Paste(id))
            }
            _ => {}
        }
    }
    fn frame(&mut self, size: [f32; 2], text: &mut dyn TextMeasurer) -> &DisplayList {
        self.absorb_pins();
        self.absorb();
        if size != self.size {
            self.size = size;
            self.dirty = true;
        }
        if self.dirty {
            self.rebuild(text);
        }
        self.display = self.scene.display_list(size, text).clone();
        let mut commands = self.status_bar_component(size[0]).display.commands;
        if self.bottom_bar() {
            use knave_ui::DisplayCommand::*;
            for command in &mut commands {
                match command {
                    Shape { bounds, clip, .. }
                    | Text { bounds, clip, .. }
                    | RichText { bounds, clip, .. }
                    | Image { bounds, clip, .. } => {
                        bounds.y += self.bar_y();
                        if let Some(rect) = clip {
                            rect.y += self.bar_y();
                        }
                    }
                    _ => {}
                }
            }
        }
        self.display.commands.extend(commands);
        self.display.clear_color = knave_ui::Color::rgba(0, 0, 0, 0);
        &self.display
    }
}

pub(crate) fn host_surface(theme: Theme, pinned_apps: Vec<String>) -> knave_wayland::HostSurface {
    knave_wayland::HostSurface::application(
        knave_wayland::SurfaceOptions {
            keyboard: knave_wayland::KeyboardMode::Exclusive,
            layer: knave_wayland::SurfaceLayer::Overlay,
            namespace: "knave-shell-overview".into(),
            ..Default::default()
        },
        Overview::with_theme(theme).with_pinned_apps(pinned_apps),
    )
}

#[cfg(test)]
mod tests;
