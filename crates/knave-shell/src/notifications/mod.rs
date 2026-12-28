//! Passive banners and an interactive history panel sharing one D-Bus client.
#[cfg(test)]
mod tests;
mod view;
use crate::overview::{
    icons::Icons,
    loader::{Done, Job, Loader},
};
use knave_desktop_api::notifications::*;
use knave_ui::{Color, DisplayList, Rect, toolkit::*};
use knave_wayland::{
    Application, HostSurface, KeyboardMode, SurfaceLayer, SurfaceOptions, Waker,
    notifications::NotificationClient,
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

const PANEL: ElementId = ElementId(1);
const CLOSE: u64 = 2;
const DND: u64 = 3;
const CLEAR: u64 = 4;
const READ: u64 = 5;
const PREVIOUS: u64 = 6;
const NEXT: u64 = 7;
const SCROLL: u64 = 8;
const PAGE: usize = 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SurfaceMode {
    /// Legacy combined surface (used by standalone mode and unit tests).
    Combined,
    /// Single interactive notification center surface placed on clicked bar output.
    Center,
    /// Per-output passive banner surface.
    Banner,
}

#[derive(Default)]
pub(crate) struct SharedNotifications {
    client: Option<NotificationClient>,
    waker: Option<Waker>,
    loader: Option<Loader>,
    icons: Icons,
    state: NotificationSnapshot,
    connected: bool,
    error: Option<String>,
    revision: u64,
    icon_revision: u64,
}

impl SharedNotifications {
    pub(crate) fn new() -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self::default()))
    }

    fn ensure_client(&mut self, waker: Waker) {
        if self.waker.is_none() {
            self.waker = Some(waker.clone());
        }
        if self.client.is_none() {
            self.client = Some(NotificationClient::start(waker));
        }
    }

    fn ensure_loader(&mut self) -> Option<&Loader> {
        if self.loader.is_none()
            && let Some(waker) = &self.waker
        {
            self.loader = Some(Loader::start(
                knave_icons::IconLookup::from_process(),
                Some(waker.clone()),
            ));
        }
        self.loader.as_ref()
    }

    fn send(&mut self, command: NotificationCommand) {
        if let Some(client) = &self.client
            && let Err(error) = client.command(command)
        {
            self.error = Some(error);
            self.revision = self.revision.wrapping_add(1);
        }
    }

    fn update(&mut self) {
        if let Some(result) = self.client.as_ref().and_then(NotificationClient::latest) {
            match result {
                Ok(state) => {
                    self.state = state;
                    self.connected = true;
                    self.error = None;
                }
                Err(error) => {
                    self.connected = false;
                    self.state.center_open = false;
                    for n in &mut self.state.notifications {
                        n.banner = false;
                    }
                    self.error = Some(format!("Notifications unavailable: {error}"));
                }
            }
            self.revision = self.revision.wrapping_add(1);
        }
        if let Some(error) = self.client.as_ref().and_then(NotificationClient::error) {
            self.error = Some(error);
            self.revision = self.revision.wrapping_add(1);
        }
        if let Some(loader) = &self.loader {
            let mut icons_changed = false;
            for done in loader.take() {
                if let Done::Icon(name, image) = done {
                    self.icons.finish(name, image);
                    icons_changed = true;
                }
            }
            if icons_changed {
                self.icon_revision = self.icon_revision.wrapping_add(1);
            }
        }
    }

    fn drop_loader_if_idle(&mut self) {
        if !self.state.center_open && !self.state.notifications.iter().any(|n| n.banner) {
            self.icons = Icons::default();
            self.loader = None;
        }
    }
}

#[derive(Clone)]
enum Target {
    Dismiss(u64),
    Invoke(u64, String),
    AppBanners(String, bool),
    Expand(u64),
}
pub struct Notifications {
    mode: SurfaceMode,
    shared: Option<Rc<RefCell<SharedNotifications>>>,
    seen_revision: Option<u64>,
    seen_icon_revision: u64,
    output_active: bool,
    theme: Theme,
    pub(super) state: NotificationSnapshot,
    client: Option<NotificationClient>,
    waker: Option<Waker>,
    loader: Option<Loader>,
    icons: Icons,
    previews: HashMap<u64, (NotificationImage, knave_ui::UiImage)>,
    scene: Scene,
    display: DisplayList,
    targets: HashMap<ElementId, Target>,
    size: [f32; 2],
    dirty: bool,
    connected: bool,
    error: Option<String>,
    page: usize,
    expanded: HashSet<u64>,
    seen: HashSet<u64>,
    regions: Vec<Rect>,
    pointer_down_outside: bool,
    pressed_card: Option<u64>,
    pressed: bool,
    pending_state: Option<NotificationSnapshot>,
    focus_on_open: bool,
    keyboard_focus_visible: bool,
}
impl Default for Notifications {
    fn default() -> Self {
        Self::new()
    }
}
impl Notifications {
    pub fn new() -> Self {
        Self::with_theme(Theme::Dark)
    }
    pub fn with_theme(theme: Theme) -> Self {
        Self::new_inner(theme, SurfaceMode::Combined, None)
    }
    fn with_shared(
        theme: Theme,
        mode: SurfaceMode,
        shared: Rc<RefCell<SharedNotifications>>,
    ) -> Self {
        Self::new_inner(theme, mode, Some(shared))
    }
    fn new_inner(
        theme: Theme,
        mode: SurfaceMode,
        shared: Option<Rc<RefCell<SharedNotifications>>>,
    ) -> Self {
        let mut scene = Scene::new(Element::new(0, Widget::Panel)).unwrap();
        scene
            .set_theme_stylesheets(theme, knave_shell_ui::styles::DROPDOWNS, "")
            .expect("panel accessibility stylesheet is valid");
        Self {
            mode,
            shared,
            seen_revision: None,
            seen_icon_revision: 0,
            output_active: true,
            theme,
            state: NotificationSnapshot::default(),
            client: None,
            waker: None,
            loader: None,
            icons: Icons::default(),
            previews: HashMap::new(),
            scene,
            display: DisplayList::default(),
            targets: HashMap::new(),
            size: [0.0; 2],
            dirty: true,
            connected: false,
            error: None,
            page: 0,
            expanded: HashSet::new(),
            seen: HashSet::new(),
            regions: Vec::new(),
            pointer_down_outside: false,
            pressed_card: None,
            pressed: false,
            pending_state: None,
            focus_on_open: false,
            keyboard_focus_visible: false,
        }
    }
    fn is_center_mode(&self) -> bool {
        self.mode == SurfaceMode::Center
    }
    fn is_banner_mode(&self) -> bool {
        self.mode == SurfaceMode::Banner
    }
    pub(super) fn show_center(&self) -> bool {
        match self.mode {
            SurfaceMode::Center => true,
            SurfaceMode::Banner => false,
            SurfaceMode::Combined => self.state.center_open,
        }
    }
    pub(super) fn icon_image(&mut self, icon: &str) -> Option<knave_ui::UiImage> {
        if let Some(shared) = &self.shared {
            let mut shared = shared.borrow_mut();
            if shared.icons.needs_request(icon)
                && shared
                    .ensure_loader()
                    .is_some_and(|loader| loader.submit(Job::Icon(icon.into())))
            {
                shared.icons.requested(icon);
            }
            return shared.icons.get(icon).cloned();
        }
        if self.icons.needs_request(icon)
            && self
                .ensure_loader()
                .is_some_and(|loader| loader.submit(Job::Icon(icon.into())))
        {
            self.icons.requested(icon);
        }
        self.icons.get(icon).cloned()
    }
    pub(super) fn ensure_loader(&mut self) -> Option<&Loader> {
        if self.loader.is_none()
            && let Some(waker) = &self.waker
        {
            self.loader = Some(Loader::start(
                knave_icons::IconLookup::from_process(),
                Some(waker.clone()),
            ));
        }
        self.loader.as_ref()
    }
    fn send(&mut self, command: NotificationCommand) {
        if let Some(shared) = &self.shared {
            shared.borrow_mut().send(command);
            return;
        }
        if let Some(client) = &self.client
            && let Err(error) = client.command(command)
        {
            self.error = Some(error);
            self.dirty = true;
        }
    }
    fn apply(&mut self, mut state: NotificationSnapshot) {
        if !self.state.center_open && state.center_open && !self.is_banner_mode() {
            self.focus_on_open = true;
            self.keyboard_focus_visible = false;
            self.page = 0;
            self.seen.clear();
        }
        self.previews.retain(|id, (source, _)| {
            let Some(notification) = state
                .notifications
                .iter_mut()
                .find(|n| n.id == *id && n.image.as_ref() == Some(source))
            else {
                return false;
            };
            notification.image = Some(source.clone());
            true
        });
        self.expanded
            .retain(|id| state.notifications.iter().any(|n| n.id == *id));
        self.seen
            .retain(|id| state.notifications.iter().any(|n| n.id == *id));
        self.page = self
            .page
            .min(state.history().count().saturating_sub(1) / PAGE);
        self.state = state;
        self.dirty = true;
        self.connected = true;
        self.error = None;
    }
    fn activate(&mut self, id: ElementId) {
        match id.0 {
            CLOSE => self.send(NotificationCommand::CloseCenter),
            DND => self.send(NotificationCommand::SetDnd {
                enabled: !self.state.dnd,
            }),
            CLEAR => self.send(NotificationCommand::Clear),
            READ => self.send(NotificationCommand::Seen {
                ids: self.state.notifications.iter().map(|n| n.id).collect(),
            }),
            PREVIOUS => {
                self.page = self.page.saturating_sub(1);
                self.dirty = true;
            }
            NEXT => {
                self.page =
                    (self.page + 1).min(self.state.history().count().saturating_sub(1) / PAGE);
                self.dirty = true;
            }
            _ => match self.targets.get(&id).cloned() {
                Some(Target::Dismiss(id)) => self.send(NotificationCommand::Dismiss { id }),
                Some(Target::Invoke(id, action)) => {
                    self.send(NotificationCommand::Invoke { id, action })
                }
                Some(Target::AppBanners(app_id, enabled)) => {
                    self.send(NotificationCommand::SetAppBanners { app_id, enabled });
                }
                Some(Target::Expand(id)) => {
                    if !self.expanded.remove(&id) {
                        self.expanded.insert(id);
                    }
                    self.dirty = true;
                }
                None => {}
            },
        }
    }
    fn mark_visible(&mut self) {
        if self.is_banner_mode() || !self.state.center_open {
            return;
        }
        let Some(scroll) = self.scene.bounds(ElementId(SCROLL)) else {
            return;
        };
        let ids: Vec<_> = self
            .state
            .notifications
            .iter()
            .filter(|n| n.unread && !self.seen.contains(&n.id))
            .filter(|n| {
                self.scene
                    .bounds(ElementId(view::card_id(n.id)))
                    .is_some_and(|b| {
                        b.y >= scroll.y && b.y < scroll.y + scroll.height && b.height > 0.0
                    })
            })
            .map(|n| n.id)
            .collect();
        if !ids.is_empty() {
            let result =
                if let Some(shared) = &self.shared {
                    shared.borrow().client.as_ref().map(|client| {
                        client.command(NotificationCommand::Seen { ids: ids.clone() })
                    })
                } else {
                    self.client.as_ref().map(|client| {
                        client.command(NotificationCommand::Seen { ids: ids.clone() })
                    })
                };
            if let Some(result) = result {
                match result {
                    Ok(()) => self.seen.extend(ids),
                    Err(error) => {
                        self.error = Some(error);
                        self.dirty = true;
                    }
                }
            }
        }
    }
}
impl Application for Notifications {
    fn theme_policy_changed(
        &mut self,
        policy: ThemePolicy,
        css: &str,
    ) -> Result<(), StylesheetError> {
        self.scene
            .set_theme_policy_stylesheets(policy, knave_shell_ui::styles::DROPDOWNS, css)?;
        self.theme = policy.scheme;
        self.dirty = true;
        Ok(())
    }
    fn set_waker(&mut self, waker: Waker) {
        self.waker = Some(waker.clone());
        if let Some(shared) = &self.shared {
            shared.borrow_mut().ensure_client(waker);
        } else {
            self.client = Some(NotificationClient::start(waker));
        }
    }
    fn set_output_active(&mut self, active: bool) -> bool {
        if self.output_active == active {
            return false;
        }
        self.output_active = active;
        self.dirty = true;
        true
    }
    fn surface_unmapped(&mut self) {
        self.state.notifications.clear();
        self.state.notifications.shrink_to_fit();
        self.previews.clear();
        self.previews.shrink_to_fit();
        self.targets.clear();
        self.targets.shrink_to_fit();
        self.regions.clear();
        self.regions.shrink_to_fit();
        self.display = DisplayList::default();
        self.pending_state = None;
        self.seen_revision = None;
        if let Some(shared) = &self.shared {
            shared.borrow_mut().drop_loader_if_idle();
        } else {
            self.icons = Icons::default();
            self.loader = None;
        }
        let policy = self.scene.theme_policy();
        let css = self.scene.user_theme_stylesheet().to_owned();
        self.scene = Scene::new(Element::new(0, Widget::Panel)).expect("valid empty scene");
        let _ = self.scene.set_theme_policy_stylesheets(
            policy,
            knave_shell_ui::styles::DROPDOWNS,
            &css,
        );
        self.dirty = true;
    }
    fn update(&mut self) {
        if let Some(shared) = &self.shared {
            let (revision, icon_revision, snapshot, connected, error) = {
                let mut shared = shared.borrow_mut();
                shared.update();
                let changed = self.seen_revision != Some(shared.revision);
                (
                    shared.revision,
                    shared.icon_revision,
                    changed.then(|| shared.state.clone()),
                    shared.connected,
                    shared.error.clone(),
                )
            };
            if let Some(state) = snapshot {
                self.seen_revision = Some(revision);
                self.connected = connected;
                if connected {
                    if self.pressed {
                        self.pending_state = Some(state);
                    } else {
                        self.apply(state);
                    }
                    if error.is_some() {
                        self.error = error;
                        self.dirty = true;
                    }
                } else {
                    self.state = state;
                    self.error = error;
                    self.dirty = true;
                }
            }
            if self.seen_icon_revision != icon_revision {
                self.seen_icon_revision = icon_revision;
                self.dirty = true;
            }
            return;
        }
        if let Some(result) = self.client.as_ref().and_then(NotificationClient::latest) {
            match result {
                Ok(state) => {
                    if self.pressed {
                        self.pending_state = Some(state);
                    } else {
                        self.apply(state);
                    }
                }
                Err(error) => {
                    self.connected = false;
                    self.state.center_open = false;
                    for n in &mut self.state.notifications {
                        n.banner = false;
                    }
                    self.error = Some(format!("Notifications unavailable: {error}"));
                    self.dirty = true;
                }
            }
        }
        if let Some(error) = self.client.as_ref().and_then(NotificationClient::error) {
            self.error = Some(error);
            self.dirty = true;
        }
        if let Some(loader) = &self.loader {
            for done in loader.take() {
                if let Done::Icon(name, image) = done {
                    self.icons.finish(name, image);
                    self.dirty = true;
                }
            }
        }
    }
    fn surface_visible(&self) -> bool {
        let (connected, center_open, has_banner) = if let Some(shared) = &self.shared {
            let shared = shared.borrow();
            (
                shared.connected,
                shared.state.center_open,
                shared.state.notifications.iter().any(|n| n.banner),
            )
        } else {
            (
                self.connected,
                self.state.center_open,
                self.state.notifications.iter().any(|n| n.banner),
            )
        };
        if !connected {
            return false;
        }
        match self.mode {
            SurfaceMode::Combined => center_open || has_banner,
            SurfaceMode::Center => center_open,
            SurfaceMode::Banner => self.output_active && !center_open && has_banner,
        }
    }
    fn keyboard_mode(&self) -> Option<KeyboardMode> {
        Some(match self.mode {
            SurfaceMode::Center => KeyboardMode::Exclusive,
            SurfaceMode::Banner => KeyboardMode::None,
            SurfaceMode::Combined => {
                if self.state.center_open {
                    KeyboardMode::Exclusive
                } else {
                    KeyboardMode::None
                }
            }
        })
    }
    fn input_region(&self) -> Option<Vec<Rect>> {
        Some(if self.show_center() {
            vec![Rect::new(0.0, 0.0, self.size[0], self.size[1])]
        } else {
            self.regions.clone()
        })
    }
    fn cursor(&self) -> CursorShape {
        self.scene.cursor()
    }
    fn input(&mut self, event: Input) {
        let keyboard_focus = match &event {
            Input::Key { pressed: true, .. } => Some(true),
            Input::PointerDown(_) => Some(false),
            _ => None,
        };
        if let Some(visible) = keyboard_focus
            && self.keyboard_focus_visible != visible
        {
            self.keyboard_focus_visible = visible;
            self.dirty = true;
        }
        if !self.is_banner_mode()
            && matches!(
                event,
                Input::Key {
                    key: Key::Escape,
                    pressed: true,
                    ..
                }
            )
        {
            self.send(NotificationCommand::CloseCenter);
            return;
        }
        if !self.is_banner_mode() && matches!(event, Input::FocusLost) && self.state.center_open {
            self.send(NotificationCommand::CloseCenter);
        }
        if let Input::PointerDown(p) = &event {
            self.pressed = true;
            self.pressed_card = self
                .state
                .notifications
                .iter()
                .filter(|n| n.actions.iter().any(|a| a.key == "default"))
                .find(|n| {
                    self.scene
                        .bounds(ElementId(view::card_id(n.id)))
                        .is_some_and(|r| contains(r, *p))
                })
                .map(|n| n.id);
            if self
                .targets
                .keys()
                .any(|id| self.scene.bounds(*id).is_some_and(|r| contains(r, *p)))
            {
                self.pressed_card = None;
            }
            self.pointer_down_outside =
                self.show_center() && self.scene.bounds(PANEL).is_some_and(|r| !contains(r, *p));
        }
        let is_up = matches!(
            event,
            Input::PointerUp(_) | Input::Cancel | Input::FocusLost
        );
        let clicked_card = if let Input::PointerUp(p) = &event {
            self.pressed_card.filter(|id| {
                self.scene
                    .bounds(ElementId(view::card_id(*id)))
                    .is_some_and(|r| contains(r, *p))
            })
        } else {
            None
        };
        let result = self.scene.event(event);
        if result.action.is_none()
            && let Some(id) = clicked_card
        {
            self.send(NotificationCommand::Invoke {
                id,
                action: "default".into(),
            });
        }
        match result.action {
            Some(Action::Activated(id)) => self.activate(id),
            Some(Action::Toggled(id, checked)) if id == ElementId(DND) => {
                self.send(NotificationCommand::SetDnd { enabled: checked });
            }
            _ => {}
        }
        if is_up {
            if self.pointer_down_outside {
                self.send(NotificationCommand::CloseCenter);
            }
            self.pressed = false;
            self.pressed_card = None;
            self.pointer_down_outside = false;
            if let Some(state) = self.pending_state.take() {
                self.apply(state);
            }
        }
    }
    fn needs_frame(&self) -> bool {
        let shared_dirty = self.shared.as_ref().is_some_and(|shared| {
            let shared = shared.borrow();
            self.seen_revision != Some(shared.revision)
                || self.seen_icon_revision != shared.icon_revision
                || shared
                    .client
                    .as_ref()
                    .is_some_and(NotificationClient::has_update)
        });
        self.dirty
            || self.scene.needs_frame()
            || shared_dirty
            || self
                .client
                .as_ref()
                .is_some_and(NotificationClient::has_update)
    }
    fn frame(&mut self, size: [f32; 2], text: &mut dyn TextMeasurer) -> &DisplayList {
        if self.dirty || self.size != size {
            let newly_open = self.focus_on_open && self.is_center_mode()
                || (self.focus_on_open && self.mode == SurfaceMode::Combined);
            self.focus_on_open = false;
            self.size = size;
            let tree = self.compose();
            let panel_layout = tree.children[0].layout;
            if let Err(error) = self.scene.replace(tree) {
                self.error = Some(error.to_string());
            }
            self.scene.layout(size, text);
            if self.show_center() {
                crate::dropdown::fit(
                    &mut self.scene,
                    PANEL,
                    panel_layout,
                    ElementId(SCROLL),
                    ElementId(16),
                    size,
                    text,
                );
            }
            if newly_open {
                let _ = self.scene.set_focus(Some(ElementId(CLOSE)));
            }
            self.dirty = false;
        }
        self.display = self.scene.display_list(size, text).clone();
        self.display.clear_color = Color::rgba(0, 0, 0, 0);
        self.regions = if self.show_center() {
            self.scene.bounds(PANEL).into_iter().collect()
        } else {
            self.state
                .notifications
                .iter()
                .filter(|n| n.banner)
                .filter_map(|n| self.scene.bounds(ElementId(view::card_id(n.id))))
                .filter_map(|r| {
                    let top = if size[1] > 160.0 { 44.0 } else { 0.0 };
                    r.intersection(Rect::new(0.0, top, size[0], (size[1] - top).max(0.0)))
                })
                .collect()
        };
        self.mark_visible();
        &self.display
    }
}
fn contains(r: Rect, p: [f32; 2]) -> bool {
    p[0] >= r.x && p[0] < r.x + r.width && p[1] >= r.y && p[1] < r.y + r.height
}
fn center_surface_options() -> SurfaceOptions {
    SurfaceOptions {
        keyboard: KeyboardMode::Exclusive,
        layer: SurfaceLayer::Overlay,
        namespace: CENTER_LAYER_NAMESPACE.into(),
        ..Default::default()
    }
}
fn banner_surface_options() -> SurfaceOptions {
    SurfaceOptions {
        keyboard: KeyboardMode::None,
        layer: SurfaceLayer::Overlay,
        namespace: BANNER_LAYER_NAMESPACE.into(),
        ..Default::default()
    }
}
fn standalone_surface_options() -> SurfaceOptions {
    SurfaceOptions {
        keyboard: KeyboardMode::None,
        layer: SurfaceLayer::Overlay,
        namespace: CENTER_LAYER_NAMESPACE.into(),
        ..Default::default()
    }
}
pub(crate) fn center_surface(
    theme: Theme,
    shared: Rc<RefCell<SharedNotifications>>,
) -> HostSurface {
    HostSurface::application(
        center_surface_options(),
        Notifications::with_shared(theme, SurfaceMode::Center, shared),
    )
}
pub(crate) fn banner_surfaces(
    theme: Theme,
    shared: Rc<RefCell<SharedNotifications>>,
) -> HostSurface {
    HostSurface::per_output_application(banner_surface_options(), move || {
        Box::new(Notifications::with_shared(
            theme,
            SurfaceMode::Banner,
            Rc::clone(&shared),
        ))
    })
}
pub fn run() -> Result<(), String> {
    run_with_theme(Theme::Dark)
}
pub fn run_with_theme(theme: Theme) -> Result<(), String> {
    knave_wayland::run_application(
        standalone_surface_options(),
        Notifications::with_theme(theme),
    )
    .map_err(|e| e.to_string())
}
fn age(created: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let minutes = now.saturating_sub(created) / 60000;
    if minutes == 0 {
        "Just now".into()
    } else if minutes < 60 {
        format!("{minutes}m ago")
    } else if minutes < 1440 {
        format!("{}h ago", minutes / 60)
    } else {
        format!("{}d ago", minutes / 1440)
    }
}
