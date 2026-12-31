//! Ordered workspaces with a master-and-stack layout.
use crate::{
    dispatch::{FocusCycleStep, FocusDirection},
    focus::KeyboardFocus,
    state::Villain,
};
use knave_config::{MasterPosition, NewWindowPlacement};
use knave_desktop_api::{
    WindowId, WindowSummary as WindowInfo, WorkspaceId, WorkspaceSummary as WorkspaceInfo,
};
use smithay::{
    desktop::{Window, WindowSurfaceType},
    input::pointer::MotionEvent,
    reexports::{wayland_protocols::xdg::shell::server::xdg_toplevel, wayland_server::Resource},
    utils::{Point, Rectangle, SERIAL_COUNTER, Size},
    wayland::{seat::WaylandFocus, shell::xdg::ToplevelSurface},
    xwayland::X11Surface,
};
use std::{
    collections::BTreeMap,
    process::Command,
    sync::Mutex,
    time::{Duration, Instant},
};

struct WindowOpeningComplete(Instant);
mod drag_layout;
use drag_layout::weighted_heights;

#[derive(Default)]
pub struct Workspace {
    windows: Vec<WorkspaceWindow>,
    /// Most-recently-focused managed windows, oldest first.
    focus_history: Vec<WindowId>,
    minimized_history: Vec<Window>,
    fullscreen: Option<WindowId>,
    maximized: Option<WindowId>,
    master_ratio: Option<u16>,
    master_position: Option<MasterPosition>,
}

struct WorkspaceWindow {
    committed_size: Option<smithay::utils::Size<i32, smithay::utils::Logical>>,
    pid: Option<u32>,
    id: WindowId,
    stacking_order: u64,
    window: Window,
    minimized: bool,
    initial_focus_pending: bool,
    parent: Option<WindowId>,
    floating: Option<Rectangle<i32, smithay::utils::Logical>>,
    stack_weight: u32,
    floating_override: Option<bool>,
    stay_on_top: bool,
    center_override: Option<bool>,
    initial_rules_applied: bool,
    saved_floating: Option<Geometry>,
    compositor_titlebar: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum WindowAction {
    Close,
    Minimize,
}

fn master_stack_layout(
    output: Size<i32, smithay::utils::Logical>,
    window_count: usize,
    ratio: u16,
    position: MasterPosition,
    stack_weights: &[u32],
) -> Vec<(
    Point<i32, smithay::utils::Logical>,
    Size<i32, smithay::utils::Logical>,
)> {
    match window_count {
        0 => Vec::new(),
        1 => vec![((0, 0).into(), output)],
        _ => {
            let stack_count = window_count - 1;
            let equal_weights;
            let weights = if stack_weights.len() == stack_count {
                stack_weights
            } else {
                equal_weights = vec![10000; stack_count];
                &equal_weights
            };
            let mut result = Vec::with_capacity(window_count);
            if position.is_horizontal_split() {
                let master_w = master_size(output.w, ratio);
                let stack_w = output.w - master_w;
                let (master_x, stack_x) = match position {
                    MasterPosition::Left => (0, master_w),
                    MasterPosition::Right => (stack_w, 0),
                    _ => unreachable!(),
                };
                result.push(((master_x, 0).into(), (master_w, output.h).into()));
                let mut y = 0;
                for height in weighted_heights(output.h, weights) {
                    result.push(((stack_x, y).into(), (stack_w, height).into()));
                    y += height;
                }
            } else {
                let master_h = master_size(output.h, ratio);
                let stack_h = output.h - master_h;
                let (master_y, stack_y) = match position {
                    MasterPosition::Top => (0, master_h),
                    MasterPosition::Bottom => (stack_h, 0),
                    _ => unreachable!(),
                };
                result.push(((0, master_y).into(), (output.w, master_h).into()));
                let mut x = 0;
                for width in weighted_heights(output.w, weights) {
                    result.push(((x, stack_y).into(), (width, stack_h).into()));
                    x += width;
                }
            }
            result
        }
    }
}

pub(crate) fn master_size(extent: i32, ratio: u16) -> i32 {
    ((i64::from(extent) * i64::from(ratio.clamp(1000, 9000))) / 10000) as i32
}

pub(crate) fn master_split_boundary(area: Geometry, ratio: u16, position: MasterPosition) -> i32 {
    match position {
        MasterPosition::Left => area.loc.x + master_size(area.size.w, ratio),
        MasterPosition::Right => area.loc.x + (area.size.w - master_size(area.size.w, ratio)),
        MasterPosition::Top => area.loc.y + master_size(area.size.h, ratio),
        MasterPosition::Bottom => area.loc.y + (area.size.h - master_size(area.size.h, ratio)),
    }
}

fn insertion_index(
    workspace: &Workspace,
    policy: NewWindowPlacement,
    focused_id: Option<WindowId>,
) -> usize {
    let tiled_positions: Vec<(usize, WindowId)> = workspace
        .windows
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            !entry.minimized && !workspace.hidden_by_parent(entry) && entry.floating.is_none()
        })
        .map(|(pos, entry)| (pos, entry.id))
        .collect();
    match policy {
        NewWindowPlacement::StackEnd => workspace.windows.len(),
        NewWindowPlacement::Master => tiled_positions
            .first()
            .map_or(workspace.windows.len(), |(pos, _)| *pos),
        NewWindowPlacement::StackStart => tiled_positions
            .first()
            .map_or(workspace.windows.len(), |(pos, _)| pos + 1),
        NewWindowPlacement::BeforeFocused => focused_id
            .and_then(|id| {
                tiled_positions
                    .iter()
                    .find(|(_, candidate)| *candidate == id)
            })
            .map_or(workspace.windows.len(), |(pos, _)| *pos),
        NewWindowPlacement::AfterFocused => focused_id
            .and_then(|id| {
                tiled_positions
                    .iter()
                    .find(|(_, candidate)| *candidate == id)
            })
            .map_or(workspace.windows.len(), |(pos, _)| pos + 1),
    }
}

fn center_of(rect: &Rectangle<i32, smithay::utils::Logical>) -> (f64, f64) {
    (
        f64::from(rect.loc.x) + f64::from(rect.size.w) / 2.0,
        f64::from(rect.loc.y) + f64::from(rect.size.h) / 2.0,
    )
}

/// Pick the candidate whose center is nearest to `origin` while requiring the
/// candidate center to lie strictly in `direction`. First match wins ties, so
/// layout order breaks distance dead heats deterministically.
fn nearest_center_in_direction(
    centers: &[(f64, f64)],
    origin: (f64, f64),
    direction: FocusDirection,
) -> Option<usize> {
    let in_direction = |center: (f64, f64)| match direction {
        FocusDirection::Left => center.0 < origin.0,
        FocusDirection::Right => center.0 > origin.0,
        FocusDirection::Up => center.1 < origin.1,
        FocusDirection::Down => center.1 > origin.1,
    };
    let mut best: Option<(f64, usize)> = None;
    for (index, &center) in centers.iter().enumerate() {
        if !in_direction(center) {
            continue;
        }
        let distance = (center.0 - origin.0).powi(2) + (center.1 - origin.1).powi(2);
        if best.is_none_or(|(closest, _)| distance < closest) {
            best = Some((distance, index));
        }
    }
    best.map(|(_, index)| index)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SplitContext {
    pub workspace: usize,
    pub area: Geometry,
    pub position: MasterPosition,
    windows: Vec<WindowId>,
}

type Geometry = Rectangle<i32, smithay::utils::Logical>;
pub(crate) type WindowPlacement = (Window, Geometry, bool, bool, bool, bool);

pub(crate) struct WorkspacePreviewScene {
    pub windows: Vec<(Window, Geometry)>,
}

fn fixed_size(
    min: Size<i32, smithay::utils::Logical>,
    max: Size<i32, smithay::utils::Logical>,
) -> bool {
    min.w > 0 && min.h > 0 && min == max
}

pub(crate) fn constrain_geometry(
    mut rect: Geometry,
    output: Size<i32, smithay::utils::Logical>,
    min: Size<i32, smithay::utils::Logical>,
    max: Size<i32, smithay::utils::Logical>,
) -> Geometry {
    let limit = |size: i32, min: i32, max: i32, output: i32| {
        let upper = if max > 0 { max.min(output) } else { output }.max(1);
        size.clamp(min.max(1).min(upper), upper)
    };
    rect.size.w = limit(rect.size.w, min.w, max.w, output.w);
    rect.size.h = limit(rect.size.h, min.h, max.h, output.h);
    rect.loc.x = rect.loc.x.clamp(0, (output.w - rect.size.w).max(0));
    rect.loc.y = rect.loc.y.clamp(0, (output.h - rect.size.h).max(0));
    rect
}

pub(crate) const TITLEBAR_HEIGHT: i32 = 34;

pub(crate) type DecorationMode =
    smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;

pub(crate) struct XdgDecorationModeState(pub Mutex<DecorationMode>);

/// Whether the window uses a compositor-supplied titlebar.
pub(crate) fn has_compositor_titlebar(window: &Window, enabled: bool) -> bool {
    if !enabled {
        return false;
    }
    if let Some(toplevel) = window.toplevel() {
        return smithay::wayland::compositor::with_states(toplevel.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgDecorationModeState>()
                .and_then(|state| state.0.lock().ok().map(|mode| *mode))
                == Some(DecorationMode::ServerSide)
        });
    }
    window
        .x11_surface()
        .is_some_and(|surface| !surface.is_override_redirect() && !surface.is_decorated())
}

fn outer_frame_constraints(
    window: &Window,
    min: Size<i32, smithay::utils::Logical>,
    max: Size<i32, smithay::utils::Logical>,
    titlebar_enabled: bool,
) -> (
    Size<i32, smithay::utils::Logical>,
    Size<i32, smithay::utils::Logical>,
) {
    let height = if has_compositor_titlebar(window, titlebar_enabled) {
        TITLEBAR_HEIGHT
    } else {
        0
    };
    (
        (
            min.w,
            if min.h > 0 {
                min.h.saturating_add(height)
            } else {
                0
            },
        )
            .into(),
        (
            max.w,
            if max.h > 0 {
                max.h.saturating_add(height)
            } else {
                0
            },
        )
            .into(),
    )
}

pub(crate) fn titlebar_rect(
    window: &Window,
    client: Geometry,
    fullscreen: bool,
    enabled: bool,
) -> Option<Geometry> {
    if fullscreen || !has_compositor_titlebar(window, enabled) {
        return None;
    }
    Some(Rectangle::new(
        (client.loc.x, client.loc.y - TITLEBAR_HEIGHT).into(),
        (client.size.w, TITLEBAR_HEIGHT).into(),
    ))
}

fn reconcile_compositor_titlebar(entry: &mut WorkspaceWindow, titlebar: bool) -> bool {
    if titlebar == entry.compositor_titlebar {
        return false;
    }
    // Saved frames survive maximize/fullscreen/minimize; their client
    // size must not be derived from the temporary visible geometry.
    for frame in [&mut entry.floating, &mut entry.saved_floating]
        .into_iter()
        .flatten()
    {
        let delta = if titlebar {
            TITLEBAR_HEIGHT
        } else {
            -TITLEBAR_HEIGHT
        };
        frame.loc.y = frame.loc.y.saturating_sub(delta);
        frame.size.h = frame.size.h.saturating_add(delta).max(1);
    }
    entry.compositor_titlebar = titlebar;
    true
}

fn move_floating_geometry(
    mut saved: Geometry,
    visible: Geometry,
    output: Size<i32, smithay::utils::Logical>,
    min: Size<i32, smithay::utils::Logical>,
    max: Size<i32, smithay::utils::Logical>,
    delta: (i32, i32),
) -> Geometry {
    let mut moved = visible;
    moved.loc.x = moved.loc.x.saturating_add(delta.0);
    moved.loc.y = moved.loc.y.saturating_add(delta.1);
    let loc = constrain_geometry(moved, output, min, max).loc;
    if delta.0 != 0 {
        saved.loc.x = loc.x;
    }
    if delta.1 != 0 {
        saved.loc.y = loc.y;
    }
    saved
}

fn window_identity(window: &Window) -> Option<(String, String)> {
    if let Some(surface) = window.toplevel() {
        return Some(smithay::wayland::compositor::with_states(
            surface.wl_surface(),
            |states| {
                let attributes = states
                    .data_map
                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                    .expect("XDG toplevel data")
                    .lock()
                    .unwrap();
                (
                    attributes.app_id.clone().unwrap_or_default(),
                    attributes.title.clone().unwrap_or_default(),
                )
            },
        ));
    }
    window
        .x11_surface()
        .map(|surface| (surface.class(), surface.title()))
}

impl Workspace {
    fn id_index(&self) -> std::collections::HashMap<WindowId, usize> {
        self.windows
            .iter()
            .enumerate()
            .map(|(i, entry)| (entry.id, i))
            .collect()
    }

    fn stacking_path_indexed(
        &self,
        index: usize,
        id_to_index: &std::collections::HashMap<WindowId, usize>,
    ) -> Vec<(bool, u64, u64)> {
        let mut current = Some(index);
        let mut path = Vec::new();
        // Parent hints are client-controlled; bound traversal even for cycles.
        for _ in 0..self.windows.len() {
            let Some(idx) = current else {
                break;
            };
            let entry = &self.windows[idx];
            if entry.floating.is_none() {
                break;
            }
            path.push((entry.stay_on_top, entry.stacking_order, entry.id.0));
            current = entry.parent.and_then(|id| id_to_index.get(&id).copied());
        }
        path.reverse();
        path
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    fn descendant_of(&self, entry: &WorkspaceWindow, ancestor: WindowId) -> bool {
        let mut parent = entry.parent;
        for _ in 0..self.windows.len() {
            let Some(id) = parent else {
                break;
            };
            if id == ancestor {
                return true;
            }
            parent = self
                .windows
                .iter()
                .find(|candidate| candidate.id == id)
                .and_then(|candidate| candidate.parent);
        }
        false
    }

    fn descendant_of_indexed(
        &self,
        start: usize,
        ancestor: WindowId,
        id_to_index: &std::collections::HashMap<WindowId, usize>,
    ) -> bool {
        let mut parent = self.windows[start].parent;
        for _ in 0..self.windows.len() {
            let Some(id) = parent else {
                break;
            };
            if id == ancestor {
                return true;
            }
            parent = id_to_index
                .get(&id)
                .and_then(|&idx| self.windows[idx].parent);
        }
        false
    }

    /// Compute in O(W) time whether each window has any minimized ancestor.
    /// Client-controlled parent hints may form cycles; active-stack marks break them.
    pub(crate) fn hidden_mask(&self) -> (Vec<bool>, std::collections::HashMap<WindowId, usize>) {
        let len = self.windows.len();
        let id_to_index = self.id_index();
        let mut memo: Vec<Option<bool>> = vec![None; len];
        let mut visiting = vec![false; len];
        let mut chain = Vec::new();
        for start in 0..len {
            if memo[start].is_some() {
                continue;
            }
            chain.clear();
            let mut cur = self.windows[start].parent;
            let mut hidden = false;
            let mut steps = 0usize;
            while let Some(pid) = cur {
                if steps >= len {
                    break;
                }
                steps += 1;
                let Some(&pidx) = id_to_index.get(&pid) else {
                    break;
                };
                if self.windows[pidx].minimized {
                    hidden = true;
                    break;
                }
                if let Some(known) = memo[pidx] {
                    hidden = known;
                    break;
                }
                if visiting[pidx] {
                    // Cycle with no minimized ancestor seen on this branch.
                    break;
                }
                visiting[pidx] = true;
                chain.push(pidx);
                cur = self.windows[pidx].parent;
            }
            memo[start] = Some(hidden);
            for idx in chain.drain(..) {
                visiting[idx] = false;
                if hidden {
                    memo[idx] = Some(true);
                }
            }
        }
        (
            memo.into_iter().map(|v| v.unwrap_or(false)).collect(),
            id_to_index,
        )
    }

    fn hidden_by_parent(&self, entry: &WorkspaceWindow) -> bool {
        let mut parent = entry.parent;
        for _ in 0..self.windows.len() {
            let Some(id) = parent else {
                break;
            };
            let Some(ancestor) = self.windows.iter().find(|candidate| candidate.id == id) else {
                break;
            };
            if ancestor.minimized {
                return true;
            }
            parent = ancestor.parent;
        }
        false
    }
}

impl Villain {
    /// Hit testing uses the same root-surface origin as window rendering.
    fn pointer_origin(
        window: &Window,
        location: Point<i32, smithay::utils::Logical>,
    ) -> Point<i32, smithay::utils::Logical> {
        location - window.geometry().loc
    }

    pub(crate) fn capture_window(&self, id: WindowId) -> Option<Window> {
        self.workspaces
            .iter()
            .flat_map(|workspace| workspace.windows.iter())
            .find(|entry| entry.id == id)
            .map(|entry| entry.window.clone())
    }
    pub(crate) fn master_override(&self) -> Option<u16> {
        self.workspaces[self.active_workspace].master_ratio
    }
    pub(crate) fn master_ratio(&self, index: usize) -> u16 {
        self.workspaces[index]
            .master_ratio
            .unwrap_or(u16::from(self.config.layout.master_percent) * 100)
    }
    pub(crate) fn master_position(&self, index: usize) -> MasterPosition {
        self.workspaces[index]
            .master_position
            .unwrap_or(self.config.layout.master_position)
    }
    pub(crate) fn set_master_position(&mut self, position: MasterPosition) {
        let before = self.master_position(self.active_workspace);
        self.workspaces[self.active_workspace].master_position = Some(position);
        if position != before {
            self.desktop_state_dirty = true;
            self.relayout_active_workspace();
        }
    }
    pub(crate) fn promote_master(&mut self) -> Result<(), crate::dispatch::DispatchError> {
        use crate::dispatch::DispatchError;
        let focused = self
            .focused_window()
            .ok_or(DispatchError::NoFocusedWindow)?;
        let index = self.active_workspace;
        let placements = self.workspace_layout(index);
        let Some((_, _, fullscreen, maximized, tiled, visible)) =
            placements.iter().find(|entry| entry.0 == focused)
        else {
            return Err(DispatchError::NoFocusedWindow);
        };
        if !*tiled || *fullscreen || *maximized || !*visible {
            return Err(DispatchError::Interaction("focused window is not tiled"));
        }
        let tiled_windows: Vec<_> = self.workspaces[index]
            .windows
            .iter()
            .filter(|entry| {
                !entry.minimized
                    && !self.workspaces[index].hidden_by_parent(entry)
                    && entry.floating.is_none()
            })
            .map(|entry| entry.window.clone())
            .collect();
        if tiled_windows.len() < 2 {
            return Ok(());
        }
        let master = &tiled_windows[0];
        let partner = if focused == *master {
            &tiled_windows[1]
        } else {
            master
        };
        self.swap_tiles(&focused, partner);
        self.relayout_active_workspace();
        Ok(())
    }
    pub(crate) fn reset_layout(&mut self) {
        let index = self.active_workspace;
        let workspace = &mut self.workspaces[index];
        workspace.master_ratio = None;
        workspace.master_position = None;
        for entry in &mut workspace.windows {
            entry.stack_weight = 10000;
        }
        self.desktop_state_dirty = true;
        self.relayout_active_workspace();
    }

    pub(crate) fn split_context(&self) -> Option<SplitContext> {
        let area = if self.config.appearance.views.tiled.gaps {
            crate::appearance::inset(self.usable_area(), self.config.appearance.gaps.outer)
        } else {
            self.usable_area()
        };
        let position = self.master_position(self.active_workspace);
        let too_small = if position.is_horizontal_split() {
            area.size.w < 10 || area.size.h < 1
        } else {
            area.size.h < 10 || area.size.w < 1
        };
        if too_small {
            return None;
        }
        let workspace = &self.workspaces[self.active_workspace];
        if [workspace.fullscreen, workspace.maximized]
            .into_iter()
            .flatten()
            .any(|id| {
                workspace.windows.iter().any(|entry| {
                    entry.id == id && !entry.minimized && !workspace.hidden_by_parent(entry)
                })
            })
        {
            return None;
        }
        let windows: Vec<_> = self.workspaces[self.active_workspace]
            .windows
            .iter()
            .filter(|entry| {
                !entry.minimized && !workspace.hidden_by_parent(entry) && entry.floating.is_none()
            })
            .map(|entry| entry.id)
            .collect();
        (windows.len() >= 2).then_some(SplitContext {
            workspace: self.active_workspace,
            area,
            position,
            windows,
        })
    }

    pub(crate) fn split_under_pointer(&self) -> Option<SplitContext> {
        let has_top_layer = self.layer_under_pointer(true).is_some();
        let has_exclusive = self.exclusive_layer_focus().is_some();
        self.split_under_pointer_with(has_top_layer, has_exclusive)
    }

    pub(crate) fn split_under_pointer_with(
        &self,
        has_top_layer: bool,
        has_exclusive_layer: bool,
    ) -> Option<SplitContext> {
        if !self.host_focused
            || self.pointer.is_grabbed()
            || self.keyboard.is_grabbed()
            || has_exclusive_layer
            || has_top_layer
        {
            return None;
        }
        let area = if self.config.appearance.views.tiled.gaps {
            crate::appearance::inset(self.usable_area(), self.config.appearance.gaps.outer)
        } else {
            self.usable_area()
        };
        let position = self.master_position(self.active_workspace);
        let boundary =
            master_split_boundary(area, self.master_ratio(self.active_workspace), position);
        let coord = if position.is_horizontal_split() {
            self.pointer_location.x
        } else {
            self.pointer_location.y
        };
        if (coord - f64::from(boundary)).abs() > 5.0
            || !area.to_f64().contains(self.pointer_location)
        {
            return None;
        }
        let context = self.split_context()?;
        // Dialogs, popups and override-redirect windows keep their normal input.
        let Some((window, origin)) = self.space.element_under(self.pointer_location) else {
            return Some(context);
        };
        let entry = self.workspaces[self.active_workspace]
            .windows
            .iter()
            .find(|entry| &entry.window == window)?;
        if entry.floating.is_some() {
            return None;
        }
        let (surface, _) = window.surface_under(
            self.pointer_location - origin.to_f64(),
            WindowSurfaceType::ALL,
        )?;
        let root =
            std::iter::successors(Some(surface), smithay::wayland::compositor::get_parent).last();
        if root != Self::window_surface(window) {
            return None;
        }
        Some(context)
    }

    /// May run inside a pointer grab: do not re-enter pointer dispatch here.
    pub(crate) fn apply_master_ratio(&mut self, ratio: Option<u16>) {
        let before = self.master_ratio(self.active_workspace);
        self.workspaces[self.active_workspace].master_ratio =
            ratio.map(|value| value.clamp(1000, 9000));
        if self.master_ratio(self.active_workspace) != before {
            self.map_active_workspace();
            self.request_repaint();
        }
    }

    pub(crate) fn resize_master(&mut self, delta: Option<i16>) {
        if self.split_context().is_none() {
            return;
        }
        self.release_pointer_buttons();
        let ratio = delta.map(|delta| {
            (i32::from(self.master_ratio(self.active_workspace)) + i32::from(delta) * 100)
                .clamp(1000, 9000) as u16
        });
        self.apply_master_ratio(ratio);
        self.refresh_pointer_surface(0);
    }

    pub(crate) fn window_constraints(
        &self,
        window: &Window,
    ) -> (
        Size<i32, smithay::utils::Logical>,
        Size<i32, smithay::utils::Logical>,
    ) {
        let (min, max) = if let Some(surface) = window.toplevel() {
            smithay::wayland::compositor::with_states(surface.wl_surface(), |states| {
                let mut guard = states
                    .cached_state
                    .get::<smithay::wayland::shell::xdg::SurfaceCachedState>();
                let state = guard.current();
                (state.min_size, state.max_size)
            })
        } else if let Some(surface) = window.x11_surface() {
            (
                surface.min_size().unwrap_or_default(),
                surface.max_size().unwrap_or_default(),
            )
        } else {
            (Size::default(), Size::default())
        };
        outer_frame_constraints(window, min, max, self.config.titlebar.enabled)
    }

    /// Apply client hints on map and when committed hints/parent relationships change.
    pub fn refresh_window_hints(&mut self, window: &Window) {
        let parent_window = if let Some(surface) = window.toplevel() {
            surface
                .parent()
                .and_then(|surface| self.window_for_surface(&surface))
        } else {
            window
                .x11_surface()
                .and_then(|surface| surface.is_transient_for())
                .and_then(|id| self.window_for_x11_id(id))
        }
        .filter(|parent| parent != window);
        let parent = parent_window.as_ref().and_then(|parent| {
            self.workspaces
                .iter()
                .enumerate()
                .find_map(|(index, workspace)| {
                    workspace
                        .windows
                        .iter()
                        .find(|entry| entry.window == *parent)
                        .map(|entry| (index, entry.id))
                })
        });
        let Some((mut index, position)) =
            self.workspaces
                .iter()
                .enumerate()
                .find_map(|(index, workspace)| {
                    workspace
                        .windows
                        .iter()
                        .position(|entry| entry.window == *window)
                        .map(|pos| (index, pos))
                })
        else {
            return;
        };
        let mut changed = false;
        let mut moved_from = None;
        if let Some((target, _)) = parent
            && index != target
        {
            let entry = self.workspaces[index].windows.remove(position);
            self.workspaces[index]
                .minimized_history
                .retain(|candidate| candidate != window);
            if self.workspaces[index].fullscreen == Some(entry.id) {
                self.workspaces[index].fullscreen = None;
                self.workspaces[target].fullscreen = Some(entry.id);
            }
            if self.workspaces[index].maximized == Some(entry.id) {
                self.workspaces[index].maximized = None;
                self.workspaces[target].maximized = Some(entry.id);
            }
            if entry.minimized {
                self.workspaces[target]
                    .minimized_history
                    .push(window.clone());
            }
            self.workspaces[target].windows.push(entry);
            moved_from = Some(index);
            index = target;
            changed = true;
        }
        let (min, max) = self.window_constraints(window);
        let floating = parent.is_some()
            || fixed_size(min, max)
            || window.toplevel().is_some_and(crate::xdg_dialog::is_modal)
            || window.x11_surface().is_some_and(|surface| {
                surface.window_type() == Some(smithay::xwayland::xwm::WmWindowType::Dialog)
            });
        let output = self.workspace_output_geometry(index);
        let parent_rect = parent_window
            .as_ref()
            .and_then(|parent| {
                self.workspace_layout(index)
                    .into_iter()
                    .find(|(window, _, _, _, _, _)| window == parent)
                    .map(|(_, mut rect, _, _, _, _)| {
                        rect.loc -= output.loc;
                        rect
                    })
            })
            .unwrap_or_else(|| Rectangle::from_size(output.size));
        let titlebar_enabled = self.config.titlebar.enabled;
        let entry = self.workspaces[index]
            .windows
            .iter_mut()
            .find(|entry| entry.window == *window)
            .unwrap();
        let titlebar = has_compositor_titlebar(window, titlebar_enabled);
        if reconcile_compositor_titlebar(entry, titlebar) {
            changed = true;
        }
        let parent_id = parent.map(|(_, id)| id);
        changed |= entry.parent != parent_id;
        entry.parent = parent_id;
        let floating = entry.floating_override.unwrap_or(floating);
        let geometry = if floating {
            let geometry = entry.floating.unwrap_or_else(|| {
                let natural = window.geometry().size;
                let size = if fixed_size(min, max) {
                    min
                } else if natural.w > 0 && natural.h > 0 {
                    (
                        natural.w,
                        natural
                            .h
                            .saturating_add(if titlebar { TITLEBAR_HEIGHT } else { 0 }),
                    )
                        .into()
                } else {
                    (600, 400 + if titlebar { TITLEBAR_HEIGHT } else { 0 }).into()
                };
                let size =
                    constrain_geometry(Rectangle::from_size(size), output.size, min, max).size;
                let location = if entry.center_override == Some(false) {
                    parent_rect.loc
                } else {
                    (
                        parent_rect.loc.x + (parent_rect.size.w - size.w) / 2,
                        parent_rect.loc.y + (parent_rect.size.h - size.h) / 2,
                    )
                        .into()
                };
                Rectangle::new(location, size)
            });
            Some(constrain_geometry(geometry, output.size, min, max))
        } else {
            None
        };
        changed |= entry.floating != geometry;
        entry.floating = geometry;
        if moved_from.is_some() {
            self.trim_dynamic_workspaces();
        }
        if changed {
            self.desktop_state_dirty = true;
            if self
                .visible_workspaces()
                .any(|visible| index == visible || moved_from == Some(visible))
            {
                self.relayout_active_workspace();
            }
            if index != self.active_workspace {
                self.configure_workspace(index);
            }
        }
    }

    pub(crate) fn workspace_has_fullscreen(&self, index: usize) -> bool {
        self.fullscreen_window_on_workspace(index).is_some()
    }

    pub(crate) fn fullscreen_window_on_workspace(&self, index: usize) -> Option<&Window> {
        let workspace = self.workspaces.get(index)?;
        let id = workspace.fullscreen?;
        workspace
            .windows
            .iter()
            .find(|entry| entry.id == id && !entry.minimized && !workspace.hidden_by_parent(entry))
            .map(|entry| &entry.window)
    }

    pub(crate) fn workspace_visible_windows(&self, index: usize) -> Vec<Window> {
        let Some(workspace) = self.workspaces.get(index) else {
            return Vec::new();
        };
        workspace
            .windows
            .iter()
            .filter(|entry| !entry.minimized && !workspace.hidden_by_parent(entry))
            .map(|entry| entry.window.clone())
            .collect()
    }

    pub(crate) fn workspace_all_windows(&self, index: usize) -> Vec<(Window, bool)> {
        let Some(workspace) = self.workspaces.get(index) else {
            return Vec::new();
        };
        workspace
            .windows
            .iter()
            .map(|entry| {
                (
                    entry.window.clone(),
                    !entry.minimized && !workspace.hidden_by_parent(entry),
                )
            })
            .collect()
    }

    pub(crate) fn workspace_layout(&self, index: usize) -> Vec<WindowPlacement> {
        let workspace = &self.workspaces[index];
        let (hidden, id_to_index) = workspace.hidden_mask();
        let fullscreen = workspace.fullscreen.filter(|id| {
            id_to_index
                .get(id)
                .is_some_and(|&i| !workspace.windows[i].minimized && !hidden[i])
        });
        let maximized = workspace.maximized.filter(|id| {
            id_to_index
                .get(id)
                .is_some_and(|&i| !workspace.windows[i].minimized && !hidden[i])
        });
        let exclusive = fullscreen.or(maximized);
        let count = workspace
            .windows
            .iter()
            .enumerate()
            .filter(|(i, entry)| !entry.minimized && !hidden[*i] && entry.floating.is_none())
            .count();
        let output = self.workspace_output_geometry(index);
        let usable = self.workspace_usable_area(index);
        let area = if self.config.appearance.views.tiled.gaps {
            crate::appearance::inset(usable, self.config.appearance.gaps.outer)
        } else {
            usable
        };
        let weights: Vec<_> = workspace
            .windows
            .iter()
            .enumerate()
            .filter(|(i, entry)| !entry.minimized && !hidden[*i] && entry.floating.is_none())
            .skip(1)
            .map(|(_, entry)| entry.stack_weight)
            .collect();
        let layout = master_stack_layout(
            area.size,
            count,
            self.master_ratio(index),
            self.master_position(index),
            &weights,
        );
        let mut tiles = layout.into_iter();
        let mut result = Vec::with_capacity(workspace.windows.len());
        let mut keyed = Vec::with_capacity(workspace.windows.len());
        for (i, entry) in workspace.windows.iter().enumerate() {
            let is_fullscreen = workspace.fullscreen == Some(entry.id);
            let is_maximized = workspace.maximized == Some(entry.id);
            let base = if let Some(rect) = entry.floating {
                let (min, max) = self.window_constraints(&entry.window);
                constrain_geometry(rect, output.size, min, max)
            } else if !entry.minimized && !hidden[i] {
                let (loc, size) = tiles.next().unwrap();
                Rectangle::new(loc + area.loc, size)
            } else {
                Rectangle::from_size(output.size)
            };
            let rect = if is_fullscreen {
                Rectangle::from_size(output.size)
            } else if is_maximized {
                let view = self.config.appearance.views.maximized;
                let rect = if view.gaps {
                    crate::appearance::inset(usable, self.config.appearance.gaps.outer)
                } else {
                    usable
                };
                crate::appearance::client_rect(rect, &self.config.appearance, view, false)
            } else {
                let view = if entry.floating.is_some() {
                    self.config.appearance.views.floating
                } else {
                    self.config.appearance.views.tiled
                };
                if entry.floating.is_some() {
                    // Floating rectangles are saved client geometry; effects never shrink them on every relayout.
                    self.floating_placement_in(base, usable)
                } else {
                    crate::appearance::client_rect(base, &self.config.appearance, view, true)
                }
            };
            let mut rect = rect;
            rect.loc += output.loc;
            if !is_fullscreen
                && has_compositor_titlebar(&entry.window, self.config.titlebar.enabled)
            {
                let height = TITLEBAR_HEIGHT.min(rect.size.h.saturating_sub(1).max(0));
                rect.loc.y += height;
                rect.size.h -= height;
            }
            let visible = !entry.minimized
                && !hidden[i]
                && exclusive.is_none_or(|owner| {
                    owner == entry.id
                        || (entry.floating.is_some()
                            && workspace.descendant_of_indexed(i, owner, &id_to_index))
                });
            let is_tiled = entry.floating.is_none();
            let layer = if is_fullscreen || is_maximized {
                1u8
            } else if is_tiled {
                0u8
            } else {
                2u8
            };
            let path = if layer == 2 {
                workspace.stacking_path_indexed(i, &id_to_index)
            } else {
                Vec::new()
            };
            keyed.push((
                (layer, path),
                (
                    entry.window.clone(),
                    rect,
                    is_fullscreen,
                    is_maximized,
                    is_tiled,
                    visible,
                ),
            ));
        }
        // Map tiles first, then the expanded window, then its floating dialogs.
        keyed.sort_by(|a, b| a.0.cmp(&b.0));
        result.extend(keyed.into_iter().map(|(_, placement)| placement));
        result
    }

    pub(crate) fn workspace_preview_scene(&self, index: usize) -> Option<WorkspacePreviewScene> {
        let origin = self.workspace_output_geometry(index).loc;
        (index < self.workspaces.len()).then(|| WorkspacePreviewScene {
            windows: self
                .workspace_layout(index)
                .into_iter()
                .filter_map(|(window, mut geometry, _, _, _, visible)| {
                    geometry.loc -= origin;
                    visible.then_some((window, geometry))
                })
                .collect(),
        })
    }

    pub(crate) fn overview_layout(&self) -> knave_desktop_api::OverviewLayout {
        let index = self.overview_workspace();
        let output = self.overview_geometry();
        let windows = self
            .workspace_layout(index)
            .into_iter()
            .rev()
            .filter(|entry| entry.5)
            .filter_map(|(window, rect, fullscreen, ..)| {
                let id = self.workspaces[index]
                    .windows
                    .iter()
                    .find(|entry| entry.window == window)?
                    .id;
                let frame = crate::appearance::frame_rect(
                    rect,
                    titlebar_rect(&window, rect, fullscreen, self.config.titlebar.enabled),
                );
                Some(knave_desktop_api::OverviewWindow {
                    id,
                    x: frame.loc.x - output.loc.x,
                    y: frame.loc.y - output.loc.y,
                    width: frame.size.w,
                    height: frame.size.h,
                })
            })
            .collect();
        knave_desktop_api::OverviewLayout {
            workspace: WorkspaceId((index + 1) as u32),
            width: output.size.w,
            height: output.size.h,
            windows,
        }
    }

    fn configure_workspace(&self, index: usize) {
        for (window, rect, fullscreen, maximized, tiled, _) in self.workspace_layout(index) {
            Self::configure_window(&window, rect.loc, rect.size, fullscreen, maximized, tiled);
        }
    }

    /// Apply decoration-driven client geometry to one window without remapping
    /// its siblings or disturbing the active workspace's focus and pointer state.
    pub(crate) fn update_window_decoration(&mut self, window: &Window) -> bool {
        let Some(index) = self.workspace_for_window(window) else {
            return false;
        };
        let titlebar_enabled = self.config.titlebar.enabled;
        if let Some(entry) = self.workspaces[index]
            .windows
            .iter_mut()
            .find(|entry| &entry.window == window)
        {
            let titlebar = has_compositor_titlebar(window, titlebar_enabled);
            reconcile_compositor_titlebar(entry, titlebar);
        }
        let Some((_, rect, fullscreen, maximized, tiled, visible)) = self
            .workspace_layout(index)
            .into_iter()
            .find(|(candidate, ..)| candidate == window)
        else {
            return false;
        };
        self.desktop_state_dirty = true;
        Self::configure_window(window, rect.loc, rect.size, fullscreen, maximized, tiled);
        if self.visible_workspaces().any(|visible| visible == index) {
            if visible {
                self.space.map_element(window.clone(), rect.loc, false);
            }
            self.request_repaint();
        }
        true
    }

    pub(crate) fn sync_titlebar_policy(&mut self) {
        let enabled = self.config.titlebar.enabled;
        let mut changed_workspaces = Vec::new();
        let mut removed_titlebars = Vec::new();
        for (index, workspace) in self.workspaces.iter_mut().enumerate() {
            let mut workspace_changed = false;
            for entry in &mut workspace.windows {
                let titlebar = has_compositor_titlebar(&entry.window, enabled);
                if !titlebar {
                    removed_titlebars.push(entry.id);
                }
                if reconcile_compositor_titlebar(entry, titlebar) {
                    workspace_changed = true;
                }
            }
            if workspace_changed {
                changed_workspaces.push(index);
            }
        }
        for id in removed_titlebars {
            self.appearance_renderer.remove_titlebar(id);
        }
        self.desktop_state_dirty = true;
        let visible: Vec<_> = self.visible_workspaces().collect();
        for index in changed_workspaces {
            if !visible.contains(&index) {
                self.configure_workspace(index);
            }
        }
        self.relayout_active_workspace();
    }

    pub fn set_window_fullscreen(&mut self, window: &Window, fullscreen: bool) {
        self.desktop_state_dirty = true;
        let Some(index) = self.workspace_for_window(window) else {
            return;
        };
        let Some(entry) = self.workspaces[index]
            .windows
            .iter()
            .find(|entry| entry.window == *window)
        else {
            return;
        };
        let id = entry.id;
        if fullscreen == (self.workspaces[index].fullscreen == Some(id)) {
            // xdg-shell requires a configure response even to a repeated request.
            if let Some(surface) = window.toplevel() {
                surface.send_configure();
            }
            return;
        }
        tracing::info!(
            window = id.0,
            workspace = index + 1,
            active_workspace = self.active_workspace + 1,
            fullscreen,
            "window fullscreen state changed"
        );
        if self.visible_workspaces().any(|visible| visible == index) {
            self.release_pointer_buttons();
        }
        if fullscreen {
            self.workspaces[index].fullscreen = Some(id);
        } else if self.workspaces[index].fullscreen == Some(id) {
            self.workspaces[index].fullscreen = None;
        }
        if self.visible_workspaces().any(|visible| visible == index) {
            self.release_pointer_buttons();
            self.relayout_active_workspace();
        } else {
            self.configure_workspace(index);
        }
    }

    pub(crate) fn window_opening_complete(window: &Window) -> bool {
        window
            .user_data()
            .get::<WindowOpeningComplete>()
            .is_some_and(|opened| opened.0.elapsed() >= Duration::from_secs(1))
    }

    pub(crate) fn send_window_frame(
        window: &Window,
        output: &smithay::output::Output,
        now: Duration,
    ) {
        // Some toolkits commit a placeholder buffer before requesting their
        // startup state. Start a short settling period at the first content
        // frame callback; XWayland can draw before application setup finishes.
        if window.user_data().get::<WindowOpeningComplete>().is_none()
            && let Some(surface) = window.wl_surface()
            && smithay::backend::renderer::utils::with_renderer_surface_state(&surface, |state| {
                state.buffer().is_some()
            })
            .unwrap_or(false)
            && smithay::wayland::compositor::with_states(&surface, |states| {
                !states
                    .cached_state
                    .get::<smithay::wayland::compositor::SurfaceAttributes>()
                    .current()
                    .frame_callbacks
                    .is_empty()
            })
        {
            window
                .user_data()
                .insert_if_missing(|| WindowOpeningComplete(Instant::now()));
        }
        window.send_frame(output, now, None, |_, _| Some(output.clone()));
    }

    /// Maximization overlays the layout; tiled order and floating geometry stay intact.
    pub fn set_window_maximized(&mut self, window: &Window, maximized: bool) {
        self.desktop_state_dirty = true;
        let Some(index) = self.workspace_for_window(window) else {
            return;
        };
        let Some(id) = self.window_id(window) else {
            return;
        };
        if maximized == (self.workspaces[index].maximized == Some(id)) {
            if let Some(surface) = window.toplevel() {
                surface.send_configure();
            }
            return;
        }
        if self.visible_workspaces().any(|visible| visible == index) {
            self.release_pointer_buttons();
        }
        if maximized {
            self.workspaces[index].maximized = Some(id);
        } else {
            self.workspaces[index].maximized = None;
        }
        if self.visible_workspaces().any(|visible| visible == index) {
            self.release_pointer_buttons();
            self.relayout_active_workspace();
        } else {
            self.configure_workspace(index);
        }
    }

    pub fn maximize_focused_window(&mut self, maximized: Option<bool>) -> bool {
        let Some(window) = self.focused_window() else {
            return false;
        };
        let workspace = &self.workspaces[self.active_workspace];
        let maximized = maximized.unwrap_or_else(|| workspace.maximized != self.window_id(&window));
        self.set_window_maximized(&window, maximized);
        true
    }

    pub(crate) fn floating_placement(&self, mut rect: Geometry) -> Geometry {
        let output = self.workspace_output_geometry(self.active_workspace);
        rect.loc -= output.loc;
        let mut rect =
            self.floating_placement_in(rect, self.workspace_usable_area(self.active_workspace));
        rect.loc += output.loc;
        rect
    }

    fn floating_placement_in(&self, rect: Geometry, usable: Geometry) -> Geometry {
        let appearance = &self.config.appearance;
        let view = appearance.views.floating;
        if (!view.gaps || appearance.gaps.outer == Default::default())
            && (!view.borders || appearance.border.width == Default::default())
        {
            return rect;
        }
        let bounds = if view.gaps {
            crate::appearance::inset(usable, appearance.gaps.outer)
        } else {
            usable
        };
        crate::appearance::constrain_floating(rect, bounds, appearance, view)
    }

    pub(crate) fn floating_geometry(&self, window: &Window) -> Option<Geometry> {
        let index = self.workspace_for_window(window)?;
        let workspace = &self.workspaces[index];
        workspace
            .windows
            .iter()
            .find(|entry| {
                entry.window == *window
                    && !entry.minimized
                    && workspace.fullscreen != Some(entry.id)
                    && workspace.maximized != Some(entry.id)
            })
            .and_then(|entry| entry.floating)
            .map(|rect| {
                let mut rect = self.floating_placement_in(rect, self.workspace_usable_area(index));
                rect.loc += self.workspace_output_geometry(index).loc;
                rect
            })
    }

    /// Configure/map a floating window without re-entering pointer dispatch.
    pub(crate) fn set_floating_geometry(&mut self, window: &Window, geometry: Geometry) {
        if self.floating_geometry(window).is_none() {
            return;
        }
        let (min, max) = self.window_constraints(window);
        let index = self.workspace_for_window(window).unwrap();
        let output = self.workspace_output_geometry(index);
        let mut geometry = geometry;
        geometry.loc -= output.loc;
        let geometry = constrain_geometry(geometry, output.size, min, max);
        let titlebar_enabled = self.config.titlebar.enabled;
        let entry = self.workspaces[index]
            .windows
            .iter_mut()
            .find(|entry| entry.window == *window)
            .unwrap();
        entry.floating = Some(geometry);
        let mut client_geometry =
            self.floating_placement_in(geometry, self.workspace_usable_area(index));
        client_geometry.loc += output.loc;
        if has_compositor_titlebar(window, titlebar_enabled) {
            let height = TITLEBAR_HEIGHT.min(client_geometry.size.h.saturating_sub(1).max(0));
            client_geometry.loc.y += height;
            client_geometry.size.h -= height;
        }
        Self::configure_window(
            window,
            client_geometry.loc,
            client_geometry.size,
            false,
            false,
            false,
        );
        if self.space.element_location(window).is_some() {
            self.space
                .map_element(window.clone(), client_geometry.loc, false);
            self.sync_x11_stacking();
            self.request_repaint();
        }
    }

    pub fn spawn(&mut self, argv: Vec<String>) -> std::io::Result<()> {
        let Some((program, arguments)) = argv.split_first() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "command is empty",
            ));
        };
        self.reap_children();
        let workspace = self.active_workspace;
        let mut command = Command::new(program);
        crate::unrestrict_application_egl(&mut command);
        command
            .args(arguments)
            // Use Villain's display connections in place of the host's.
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .envs(self.application_environment());
        let child = command.spawn()?;
        tracing::info!(
            pid = child.id(),
            workspace = workspace + 1,
            ?argv,
            "application launched"
        );
        self.children.push((workspace, child));
        Ok(())
    }
    /// Environment inherited by applications Villain launches into its session.
    pub(crate) fn application_environment(&self) -> BTreeMap<String, String> {
        let mut environment = self.config.environment.clone();
        environment.remove("WAYLAND_SOCKET");
        environment.insert(
            "WAYLAND_DISPLAY".into(),
            self.socket_name.to_string_lossy().into_owned(),
        );
        if let Some(display) = self.xwayland_display {
            environment.insert("DISPLAY".into(), format!(":{display}"));
        } else {
            environment.remove("DISPLAY");
        }
        environment
    }

    pub fn reap_children(&mut self) {
        if !crate::shutdown::take_child_exited() {
            return;
        }
        let mut lock_exited = false;
        self.children
            .retain_mut(|(_, child)| match child.try_wait() {
                Ok(Some(status)) => {
                    if self.session_lock.pid == Some(child.id()) {
                        self.session_lock.pid = None;
                        self.session_lock.locker_exited();
                        lock_exited = true;
                        self.repaint_needed = true;
                        if self.session_lock.active {tracing::warn!(%status,"locker exited while locked; press a key to restart it");}
                    }
                    tracing::info!(pid = child.id(), %status, "launched app exited");
                    false
                }
                Ok(None) => true,
                Err(error) => {
                    tracing::warn!(%error, "could not reap app");
                    true
                }
            });
        if lock_exited {
            self.ipc_server.poll_lock_waiters();
        }
    }
    fn configure_window(
        window: &Window,
        location: Point<i32, smithay::utils::Logical>,
        size: Size<i32, smithay::utils::Logical>,
        fullscreen: bool,
        maximized: bool,
        tiled: bool,
    ) {
        if let Some(surface) = window.toplevel() {
            surface.with_pending_state(|pending| {
                pending.size = Some(size);
                for state in [
                    xdg_toplevel::State::TiledLeft,
                    xdg_toplevel::State::TiledRight,
                    xdg_toplevel::State::TiledTop,
                    xdg_toplevel::State::TiledBottom,
                ] {
                    if tiled && !fullscreen && !maximized {
                        pending.states.set(state);
                    } else {
                        pending.states.unset(state);
                    }
                }
                if maximized {
                    pending.states.set(xdg_toplevel::State::Maximized);
                } else {
                    pending.states.unset(xdg_toplevel::State::Maximized);
                }
                if fullscreen {
                    pending.states.set(xdg_toplevel::State::Fullscreen);
                } else {
                    pending.states.unset(xdg_toplevel::State::Fullscreen);
                    pending.fullscreen_output = None;
                }
            });
            surface.send_pending_configure();
        } else if let Some(surface) = window.x11_surface() {
            if surface.is_fullscreen() != fullscreen
                && let Err(error) = surface.set_fullscreen(fullscreen)
            {
                tracing::warn!(%error, "could not update X11 fullscreen state");
            }
            if surface.is_maximized() != maximized
                && let Err(error) = surface.set_maximized(maximized)
            {
                tracing::warn!(%error, "could not update X11 maximized state");
            }
            // Layout rects are visible client geometry; CSD toolkits draw
            // `_GTK_FRAME_EXTENTS` shadows outside it inside the X window.
            let geometry = Rectangle::new(location, size) + surface.frame_extents();
            if surface.last_configure() != geometry
                && let Err(error) = surface.configure(geometry)
            {
                tracing::warn!(%error, window = surface.window_id(), "could not configure X11 window");
            }
        }
    }

    fn send_pending_configure(window: &Window) {
        if let Some(surface) = window.toplevel() {
            surface.send_pending_configure();
        }
    }

    /// Update a window's activation state and notify the client only when the
    /// state actually changed. Sending an activation configure for every
    /// window during every relayout creates a burst of competing configure
    /// serials while the workspace is being switched.
    pub(crate) fn set_activated(window: &Window, activated: bool) {
        if window.set_activated(activated) {
            Self::send_pending_configure(window);
        }
    }

    pub(crate) fn window_surface(
        window: &Window,
    ) -> Option<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface> {
        window.wl_surface().map(|surface| surface.into_owned())
    }

    fn workspace_for_pid(&self, pid: Option<u32>) -> usize {
        self.children
            .iter()
            .find(|(_, child)| Some(child.id()) == pid)
            .map(|(index, _)| *index)
            .unwrap_or(self.active_workspace)
    }

    fn add_workspace_window(&mut self, index: usize, window: Window, pid: Option<u32>) {
        self.desktop_state_dirty = true;
        let id = WindowId(self.next_window_id);
        self.next_window_id += 1;
        let focused_id = if index == self.active_workspace {
            self.focused_window().and_then(|focused| {
                self.workspaces[index]
                    .windows
                    .iter()
                    .find(|entry| entry.window == focused)
                    .map(|entry| entry.id)
            })
        } else {
            self.workspaces[index].focus_history.last().copied()
        };
        let insert_at = insertion_index(
            &self.workspaces[index],
            self.config.layout.new_window,
            focused_id,
        );
        self.workspaces[index].windows.insert(
            insert_at,
            WorkspaceWindow {
                committed_size: None,
                pid,
                id,
                stacking_order: id.0,
                window: window.clone(),
                minimized: false,
                initial_focus_pending: true,
                parent: None,
                floating: None,
                stack_weight: 10000,
                floating_override: None,
                stay_on_top: false,
                center_override: None,
                initial_rules_applied: false,
                saved_floating: None,
                compositor_titlebar: has_compositor_titlebar(&window, self.config.titlebar.enabled),
            },
        );
        self.trim_dynamic_workspaces();
        self.refresh_window_hints(&window);
        tracing::info!(window = id.0, workspace = index + 1, "window opened");
        let index = self.workspace_for_window(&window).unwrap_or(index);
        self.remember_focused_window(&window);
        if self.visible_workspaces().any(|visible| visible == index) {
            self.relayout_active_workspace();
            if window.toplevel().is_some() {
                self.focus_managed_window(&window);
            }
        }
        if window.x11_surface().is_some() {
            self.finish_new_window_focus(&window);
        }
    }

    fn apply_window_rules_on_open(&mut self, window: &Window) {
        let Some(index) = self.workspace_for_window(window) else {
            return;
        };
        let Some((app_id, title)) = window_identity(window) else {
            return;
        };
        let Some(position) = self.workspaces[index]
            .windows
            .iter()
            .position(|entry| entry.window == *window)
        else {
            return;
        };
        if self.workspaces[index].windows[position].initial_rules_applied {
            return;
        }
        self.workspaces[index].windows[position].initial_rules_applied = true;

        let actions = self.config.window_rules.for_window(&app_id, &title);
        {
            let entry = &mut self.workspaces[index].windows[position];
            if let Some(placement) = actions.placement {
                entry.floating_override =
                    Some(placement == knave_config::WindowPlacement::Floating);
            }
            if let Some(center) = actions.center {
                entry.center_override = Some(center);
                entry.floating = None;
                if center {
                    entry.floating_override = Some(true);
                }
            }
            if let Some(stay_on_top) = actions.stay_on_top {
                entry.stay_on_top = stay_on_top;
            }
        }

        let target = actions
            .workspace
            .map(|workspace| usize::from(workspace - 1))
            .unwrap_or(index);
        if target != index {
            let Some(successor) = target.checked_add(1) else {
                return;
            };
            let required = if self.configured_output_layout().is_some() {
                target
            } else {
                successor
            };
            if !self.ensure_workspace_exists(required) {
                tracing::warn!(
                    app_id,
                    title,
                    workspace = target + 1,
                    "window rule target workspace could not be materialized"
                );
                return;
            }
            let entry = self.workspaces[index].windows.remove(position);
            let window_id = entry.id;
            let moved_window = entry.window.clone();
            let focus_history = self.workspaces[index]
                .focus_history
                .extract_if(.., |id| *id == window_id)
                .collect::<Vec<_>>();
            let minimized_history = self.workspaces[index]
                .minimized_history
                .extract_if(.., |candidate| candidate == &moved_window)
                .collect::<Vec<_>>();
            let fullscreen = self.workspaces[index]
                .fullscreen
                .filter(|owner| *owner == window_id);
            let maximized = self.workspaces[index]
                .maximized
                .filter(|owner| *owner == window_id);
            if fullscreen.is_some() {
                self.workspaces[index].fullscreen = None;
            }
            if maximized.is_some() {
                self.workspaces[index].maximized = None;
            }
            Self::set_activated(&moved_window, false);
            for unmanaged in &mut self.unmanaged_x11_windows {
                if unmanaged
                    .parent
                    .as_ref()
                    .is_some_and(|parent| *parent == moved_window)
                {
                    unmanaged.workspace = target;
                }
            }
            let destination = &mut self.workspaces[target];
            destination.windows.push(entry);
            destination.focus_history.extend(focus_history);
            destination.minimized_history.extend(minimized_history);
            if fullscreen.is_some() {
                destination.fullscreen = fullscreen;
            }
            if maximized.is_some() {
                destination.maximized = maximized;
            }
            self.trim_dynamic_workspaces();
            self.configure_workspace(target);
            if self
                .visible_workspaces()
                .any(|visible| index == visible || target == visible)
            {
                self.relayout_active_workspace();
            }
            tracing::info!(
                app_id,
                title,
                workspace = target + 1,
                "window rule selected workspace"
            );
        }
        self.refresh_window_hints(window);
    }

    /// Native parent hints are only complete at the first commit; X11 supplies
    /// them at map time. Later redraws must never repeat this activation policy.
    pub fn finish_new_window_focus(&mut self, window: &Window) {
        self.apply_window_rules_on_open(window);
        let Some(index) = self.workspace_for_window(window) else {
            return;
        };
        let Some(position) = self.workspaces[index]
            .windows
            .iter()
            .position(|entry| entry.window == *window)
        else {
            return;
        };
        if !self.workspaces[index].windows[position].initial_focus_pending {
            return;
        }
        if index != self.active_workspace {
            if !self.config.switch_to_new_window_workspace {
                self.workspaces[index].windows[position].initial_focus_pending = false;
                return;
            }
            self.switch_workspace(index);
        }
        self.workspaces[index].windows[position].initial_focus_pending = false;
        let workspace = &self.workspaces[index];
        let entry = workspace
            .windows
            .iter()
            .find(|entry| entry.window == *window)
            .unwrap();
        let reveal = !self.workspace_has_fullscreen(index)
            && !entry.minimized
            && !workspace.hidden_by_parent(entry)
            && !self.window_is_visible(index, entry.id)
            && workspace
                .maximized
                .is_some_and(|owner| owner != entry.id && !workspace.descendant_of(entry, owner));
        if reveal {
            self.workspaces[index].maximized = None;
            self.relayout_active_workspace();
            self.request_repaint();
        }
        self.focus_managed_window(window);
    }

    pub fn add_window(&mut self, surface: ToplevelSurface) {
        // Associate a direct child with its launch workspace even after switching.
        let pid = surface
            .wl_surface()
            .client()
            .and_then(|client| client.get_credentials(&self.display_handle).ok())
            .and_then(|credentials| u32::try_from(credentials.pid).ok())
            .filter(|pid| *pid != 0);
        let index = self.workspace_for_pid(pid);
        self.add_workspace_window(index, Window::new_wayland_window(surface), pid);
    }

    pub fn add_x11_window(&mut self, surface: X11Surface) {
        if self.window_for_x11_surface(&surface).is_some() {
            return;
        }
        let pid = surface.get_client_pid().ok().filter(|pid| *pid != 0);
        let index = self.workspace_for_pid(pid);
        self.add_workspace_window(index, Window::new_x11_window(surface), pid);
    }
    pub(crate) fn move_focused_to_workspace(&mut self, target: usize) -> bool {
        let Some(focused) = self.focused_window() else {
            return false;
        };
        let Some(id) = self.window_id(&focused) else {
            return false;
        };
        self.move_active_window_to_workspace(id, target)
    }

    pub(crate) fn move_focused_to_monitor(
        &mut self,
        next: bool,
    ) -> Result<(), crate::dispatch::DispatchError> {
        let Some(focused) = self.focused_window() else {
            return Err(crate::dispatch::DispatchError::NoFocusedWindow);
        };
        let Some(id) = self.window_id(&focused) else {
            return Err(crate::dispatch::DispatchError::NoFocusedWindow);
        };
        let Some(target) = self.adjacent_monitor_workspace(next) else {
            return Ok(());
        };
        self.move_active_window_to_workspace_inner(id, target, true)
            .then_some(())
            .ok_or(crate::dispatch::DispatchError::Interaction(
                "window could not be moved",
            ))
    }

    /// Move an active-workspace window and its transient family together so
    /// parent hints cannot pull dialogs back. Shared by keyboard and Overview.
    pub(crate) fn move_active_window_to_workspace(
        &mut self,
        window: WindowId,
        target: usize,
    ) -> bool {
        self.move_active_window_to_workspace_inner(window, target, false)
    }

    fn move_active_window_to_workspace_inner(
        &mut self,
        window: WindowId,
        target: usize,
        follow: bool,
    ) -> bool {
        let source = self.active_workspace;
        if !self.workspaces[source]
            .windows
            .iter()
            .any(|entry| entry.id == window)
        {
            return false;
        }
        if source == target {
            return true;
        }
        self.cancel_swipe(0);
        self.cancel_workspace_motion();
        if !self.ensure_workspace_exists(target) {
            return false;
        }
        self.release_pointer_buttons();
        let workspace = &self.workspaces[source];
        let mut root = window;
        for _ in 0..workspace.windows.len() {
            let Some(parent) = workspace
                .windows
                .iter()
                .find(|entry| entry.id == root)
                .and_then(|entry| entry.parent)
                .filter(|parent| workspace.windows.iter().any(|entry| entry.id == *parent))
            else {
                break;
            };
            root = parent;
        }
        let ids: Vec<_> = workspace
            .windows
            .iter()
            .filter(|entry| entry.id == root || workspace.descendant_of(entry, root))
            .map(|entry| entry.id)
            .collect();
        let workspace = &mut self.workspaces[source];
        let moved: Vec<_> = workspace
            .windows
            .extract_if(.., |entry| ids.contains(&entry.id))
            .collect();
        let history: Vec<_> = workspace
            .focus_history
            .extract_if(.., |id| ids.contains(id))
            .collect();
        let minimized: Vec<_> = workspace
            .minimized_history
            .extract_if(.., |window| {
                moved.iter().any(|entry| entry.window == *window)
            })
            .collect();
        let fullscreen = workspace.fullscreen.filter(|id| ids.contains(id));
        let maximized = workspace.maximized.filter(|id| ids.contains(id));
        if fullscreen.is_some() {
            workspace.fullscreen = None;
        }
        if maximized.is_some() {
            workspace.maximized = None;
        }
        for entry in &moved {
            Self::set_activated(&entry.window, false);
        }
        for entry in &mut self.unmanaged_x11_windows {
            if entry
                .parent
                .as_ref()
                .is_some_and(|parent| moved.iter().any(|entry| entry.window == *parent))
            {
                entry.workspace = target;
            }
        }
        let destination = &mut self.workspaces[target];
        destination.windows.extend(moved);
        destination.focus_history.extend(history);
        destination.minimized_history.extend(minimized);
        if fullscreen.is_some() {
            destination.fullscreen = fullscreen;
        }
        if maximized.is_some() {
            destination.maximized = maximized;
        }
        if follow {
            if self.overview_visible {
                self.set_overview_visible(false);
            }
            for entry in &self.workspaces[source].windows {
                Self::set_activated(&entry.window, false);
            }
            self.active_workspace = target;
            // Clear an existing overlay on the destination output if it hides the moved window.
            if !self.window_is_visible(target, window) {
                if self.workspaces[target].fullscreen != Some(window) {
                    self.workspaces[target].fullscreen = None;
                }
                if !self.window_is_visible(target, window)
                    && self.workspaces[target].maximized != Some(window)
                {
                    self.workspaces[target].maximized = None;
                }
            }
        }
        self.trim_dynamic_workspaces();
        self.configure_workspace(target);
        self.relayout_active_workspace();
        if follow
            && let Some(moved_window) = self.workspaces[target]
                .windows
                .iter()
                .find(|entry| entry.id == window)
                .map(|entry| entry.window.clone())
        {
            self.focus_managed_window(&moved_window);
        }
        true
    }

    pub fn switch_workspace(&mut self, index: usize) {
        let direction = if index > self.active_workspace {
            crate::workspace_navigation::Direction::Next
        } else {
            crate::workspace_navigation::Direction::Previous
        };
        self.switch_workspace_direction(index, direction);
    }

    pub(crate) fn switch_workspace_direction(
        &mut self,
        index: usize,
        direction: crate::workspace_navigation::Direction,
    ) {
        if !self.ensure_workspace_exists(index) {
            return;
        }
        self.switch_workspace_with_motion(index, Some(direction));
        self.trim_dynamic_workspaces();
    }

    pub(crate) fn switch_workspace_immediate(&mut self, index: usize) {
        self.switch_workspace_with_motion(index, None);
    }

    fn switch_workspace_with_motion(
        &mut self,
        index: usize,
        direction: Option<crate::workspace_navigation::Direction>,
    ) {
        self.cancel_swipe(0);
        if !self.ensure_workspace_exists(self.last_workspace_in_group(index)) {
            return;
        }
        self.remember_current_window_focus();
        if !self
            .pointer
            .grab_start_data()
            .and_then(|start| start.focus)
            .is_some_and(|(surface, _)| self.layer_surface_visible(&surface))
        {
            self.release_pointer_buttons();
        }
        let source = self.active_workspace;
        let switching_output = self.workspace_owner(source) != self.workspace_owner(index);
        if switching_output && source != index && self.overview_visible {
            self.set_overview_visible(false);
        }
        if let Some(outputs) = self
            .output_layout
            .as_mut()
            .filter(|outputs| !outputs.is_mirrored())
        {
            outputs.select(index);
            if source != index {
                for entry in &self.workspaces[source].windows {
                    Self::set_activated(&entry.window, false);
                }
            }
        } else {
            let old: Vec<_> = self
                .workspaces
                .iter()
                .flat_map(|workspace| workspace.windows.iter().map(|entry| entry.window.clone()))
                .collect();
            for window in old {
                self.space.unmap_elem(&window);
                Self::set_activated(&window, false);
            }
        }
        if index != source && !self.outputs_extended() {
            self.last_workspace = Some(source);
        }
        self.active_workspace = index;
        debug_assert!(
            self.visible_workspaces()
                .any(|workspace| workspace == index)
        );
        // Start the transition before relayout so pointer focus is selected
        // once with the destination workspace's input policy.
        if source != index
            && !switching_output
            && let Some(direction) = direction
        {
            self.start_workspace_motion(source, index, direction);
        }
        self.relayout_active_workspace();
    }

    pub fn relayout_active_workspace(&mut self) {
        if self.interaction.is_some() {
            self.release_pointer_buttons();
        }
        self.desktop_state_dirty = true;
        // Empty workspaces have no client commits to wake the output after
        // a switch or the last window's destruction.
        self.request_repaint();
        self.map_active_workspace();
        // An implicit button grab must not survive minimizing its window.
        if self
            .pointer
            .current_focus()
            .or_else(|| {
                self.pointer
                    .grab_start_data()
                    .and_then(|start| start.focus.map(|(surface, _)| surface))
            })
            .is_some_and(|surface| {
                let root =
                    std::iter::successors(Some(surface), smithay::wayland::compositor::get_parent)
                        .last()
                        .unwrap();
                !self.layer_surface_visible(&root)
                    && !self
                        .window_for_surface(&root)
                        .is_some_and(|window| self.space.element_location(&window).is_some())
            })
        {
            self.release_pointer_buttons();
        }
        self.refresh_pointer_surface(0);
        self.restore_active_workspace_focus();
    }

    pub(crate) fn map_active_workspace(&mut self) {
        self.normalize_stack_weights();
        self.arrange_layers();
        if !self.outputs_extended() {
            for entry in self
                .workspaces
                .iter()
                .flat_map(|workspace| &workspace.windows)
            {
                self.space.unmap_elem(&entry.window);
            }
        } else {
            for (index, workspace) in self.workspaces.iter().enumerate() {
                if !self.visible_workspaces().any(|visible| visible == index) {
                    for entry in &workspace.windows {
                        self.space.unmap_elem(&entry.window);
                    }
                }
            }
        }

        for index in self.visible_workspaces() {
            for (window, geometry, fullscreen, maximized, tiled, visible) in
                self.workspace_layout(index)
            {
                Self::configure_window(
                    &window,
                    geometry.loc,
                    geometry.size,
                    fullscreen,
                    maximized,
                    tiled,
                );
                if visible {
                    self.space.map_element(window, geometry.loc, false);
                } else {
                    self.space.unmap_elem(&window);
                    Self::set_activated(&window, false);
                }
            }
        }
        self.refresh_unmanaged_x11_windows();
        self.sync_x11_stacking();
    }

    pub fn close_focused_window(&mut self) -> bool {
        if let Some(window) = self.focused_window() {
            self.apply_window_action(&window, WindowAction::Close);
            true
        } else {
            false
        }
    }

    pub fn minimize_focused_window(&mut self) -> bool {
        if let Some(window) = self.focused_window() {
            self.apply_window_action(&window, WindowAction::Minimize);
            true
        } else {
            false
        }
    }

    pub(crate) fn apply_window_action(&mut self, window: &Window, action: WindowAction) {
        self.desktop_state_dirty = true;
        match action {
            WindowAction::Close => {
                if let Some(surface) = window.toplevel() {
                    surface.send_close();
                } else if let Some(surface) = window.x11_surface()
                    && let Err(error) = surface.close()
                {
                    tracing::warn!(%error, window = surface.window_id(), "could not close X11 window");
                }
            }
            WindowAction::Minimize => {
                if self.workspace_for_window(window) == Some(self.active_workspace) {
                    self.release_pointer_buttons();
                }
                let mut changed_active_workspace = false;
                for (index, workspace) in self.workspaces.iter_mut().enumerate() {
                    let Some(entry) = workspace
                        .windows
                        .iter_mut()
                        .find(|entry| entry.window == *window && !entry.minimized)
                    else {
                        continue;
                    };
                    entry.minimized = true;
                    Self::set_activated(&entry.window, false);
                    let window = entry.window.clone();
                    workspace
                        .minimized_history
                        .retain(|candidate| candidate != &window);
                    workspace.minimized_history.push(window);
                    changed_active_workspace =
                        self.visible_workspaces().any(|visible| visible == index);
                    break;
                }
                if changed_active_workspace {
                    self.relayout_active_workspace();
                }
            }
        }
    }

    pub fn restore_last_minimized_window(&mut self) -> bool {
        let workspace = &mut self.workspaces[self.active_workspace];
        while let Some(window) = workspace.minimized_history.pop() {
            if let Some(entry) = workspace
                .windows
                .iter_mut()
                .find(|entry| entry.window == window && entry.minimized)
            {
                entry.minimized = false;
                self.relayout_active_workspace();
                return true;
            }
        }
        false
    }

    /// Returns `None` for an unknown ID and `Some(false)` for a minimized one.
    pub fn focus_window(&mut self, id: WindowId) -> Option<bool> {
        let (workspace, minimized, surface) =
            self.workspaces
                .iter()
                .enumerate()
                .find_map(|(workspace, state)| {
                    state
                        .windows
                        .iter()
                        .find(|entry| entry.id == id)
                        .map(|entry| {
                            (
                                workspace,
                                entry.minimized || state.hidden_by_parent(entry),
                                KeyboardFocus::for_window(&entry.window),
                            )
                        })
                })?;
        if minimized {
            return Some(false);
        }
        if workspace != self.active_workspace {
            self.switch_workspace(workspace);
        }
        if !self
            .workspace_layout(workspace)
            .iter()
            .any(|(window, _, _, _, _, visible)| {
                *visible && KeyboardFocus::for_window(window) == surface
            })
        {
            self.workspaces[workspace].fullscreen = None;
            self.workspaces[workspace].maximized = None;
            self.relayout_active_workspace();
        }
        let Some(surface) = surface else {
            return Some(false);
        };
        let window = self.workspaces[self.active_workspace]
            .windows
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.window.clone());
        if let Some(window) = window {
            debug_assert_eq!(KeyboardFocus::for_window(&window), Some(surface));
            self.focus_managed_window(&window);
        }
        Some(true)
    }

    /// Cycle keyboard focus across the active workspace's windows.
    ///
    /// Targets are unminimized windows that are not hidden behind a minimized
    /// ancestor. The walk order follows the configured focus cycle order and
    /// wraps around; symmetric reverse steps keep the cycle symmetric.
    pub fn cycle_focus(&mut self, step: FocusCycleStep) {
        let index = self.active_workspace;
        let mut candidates = self.focus_cycle_candidates(index);
        if candidates.is_empty() {
            return;
        }
        let current = self
            .focused_window()
            .and_then(|focused| candidates.iter().position(|(_, window)| *window == focused));
        let sequence = self.focus_cycle_sequence(index, &candidates);
        let Some(target) = Self::next_focus_target(&sequence, current, step) else {
            return;
        };
        let target_window = candidates.remove(target).1;
        // A cycle step must not rewrite the recency order: the walk recomputes
        // from the current focus each press, so repeated presses keep moving
        // through the whole recency list instead of oscillating.
        self.reveal_and_focus(index, target_window, false);
    }

    /// Windows a focus switch may target on workspace `index`, in layout
    /// insertion order.
    fn focus_cycle_candidates(&self, index: usize) -> Vec<(WindowId, Window)> {
        let workspace = &self.workspaces[index];
        workspace
            .windows
            .iter()
            .filter(|entry| !entry.minimized && !workspace.hidden_by_parent(entry))
            .map(|entry| (entry.id, entry.window.clone()))
            .collect()
    }

    /// Cycle walk order over candidate positions for workspace `index` per
    /// the configured order: the visible layout order, or most recently
    /// focused windows first with never-focused windows trailing.
    fn focus_cycle_sequence(&self, index: usize, candidates: &[(WindowId, Window)]) -> Vec<usize> {
        match self.config.focus_cycle_order {
            knave_config::FocusCycleOrder::Layout => return (0..candidates.len()).collect(),
            knave_config::FocusCycleOrder::Mru => {}
        }
        let mut sequence: Vec<usize> = self.workspaces[index]
            .focus_history
            .iter()
            .rev()
            .filter_map(|id| candidates.iter().position(|(candidate, _)| candidate == id))
            .collect();
        // Windows never focused still appear in the cycle, in layout order.
        for position in 0..candidates.len() {
            if !sequence.contains(&position) {
                sequence.push(position);
            }
        }
        sequence
    }

    /// The candidate position a cycle step moves focus to, wrapping at both
    /// ends. Without a focused candidate the first sequence entry receives
    /// focus; a single-candidate cycle stays a no-op.
    fn next_focus_target(
        sequence: &[usize],
        current: Option<usize>,
        step: FocusCycleStep,
    ) -> Option<usize> {
        if sequence.is_empty() {
            return None;
        }
        let Some(sequence_position) =
            current.and_then(|focused| sequence.iter().position(|entry| *entry == focused))
        else {
            return Some(sequence[0]);
        };
        let offset = match step {
            FocusCycleStep::Next => 1,
            FocusCycleStep::Previous => sequence.len() - 1,
        };
        Some(sequence[(sequence_position + offset) % sequence.len()])
    }

    /// Focus the nearest window spatially in a direction across the active
    /// workspace. A missing neighbor leaves focus unchanged; overshoot is
    /// not wrapped in geometry terms.
    pub fn focus_directional(&mut self, direction: FocusDirection) {
        let index = self.active_workspace;
        let Some(current) = self.focused_window() else {
            return;
        };
        let placements = self.workspace_layout(index);
        let placement_of = |window: &Window| {
            placements
                .iter()
                .find(|(candidate, ..)| candidate == window)
                .map(|(_, rect, ..)| rect)
        };
        let Some(current_rect) = placement_of(&current).cloned() else {
            return;
        };
        let workspace = &self.workspaces[index];
        let candidates: Vec<(Window, (f64, f64))> = workspace
            .windows
            .iter()
            .filter(|entry| {
                !entry.minimized && !workspace.hidden_by_parent(entry) && entry.window != current
            })
            .filter_map(|entry| {
                placement_of(&entry.window).map(|rect| (entry.window.clone(), center_of(rect)))
            })
            .collect();
        let centers: Vec<(f64, f64)> = candidates.iter().map(|(_, center)| *center).collect();
        let Some(target) =
            nearest_center_in_direction(&centers, center_of(&current_rect), direction)
                .and_then(|best| candidates.into_iter().nth(best))
        else {
            return;
        };
        self.reveal_and_focus(index, target.0, true);
    }

    /// Move a floating window by a fixed step or swap a tile with its nearest neighbor.
    pub fn move_focused_directional(&mut self, direction: FocusDirection) {
        let Some(current) = self.focused_window() else {
            return;
        };
        let index = self.active_workspace;
        let placements = self.workspace_layout(index);
        let Some((_, rect, fullscreen, maximized, tiled, visible)) =
            placements.iter().find(|entry| entry.0 == current)
        else {
            return;
        };
        if *fullscreen || *maximized || !*visible {
            return;
        }
        if !*tiled {
            let (dx, dy) = match direction {
                FocusDirection::Left => (-32, 0),
                FocusDirection::Right => (32, 0),
                FocusDirection::Up => (0, -32),
                FocusDirection::Down => (0, 32),
            };
            let (min, max) = self.window_constraints(&current);
            let output = self.workspace_output_geometry(index);
            let mut outer = *rect;
            if let Some(bar) = titlebar_rect(&current, *rect, false, self.config.titlebar.enabled) {
                outer.loc = bar.loc;
                outer.size.h = outer.size.h.saturating_add(bar.size.h);
            }
            outer.loc -= output.loc;
            if let Some(entry) = self.workspaces[index]
                .windows
                .iter_mut()
                .find(|entry| entry.window == current)
                && let Some(mut saved) = entry.floating
            {
                saved = move_floating_geometry(saved, outer, output.size, min, max, (dx, dy));
                entry.floating = Some(saved);
                self.desktop_state_dirty = true;
                self.relayout_active_workspace();
            }
            return;
        }
        let candidates: Vec<_> = self
            .tiled_slots()
            .into_iter()
            .filter(|(window, _)| *window != current)
            .collect();
        let centers: Vec<_> = candidates.iter().map(|(_, rect)| center_of(rect)).collect();
        if let Some(target) = nearest_center_in_direction(&centers, center_of(rect), direction) {
            self.swap_tiles(&current, &candidates[target].0);
            self.relayout_active_workspace();
        }
    }

    /// Focus a window on workspace `index`, leaving fullscreen and maximize
    /// when the target is currently obscured by one of those overlays.
    /// `remember` controls whether the target moves to the front of the
    /// workspace's recency order.
    fn reveal_and_focus(&mut self, index: usize, target: Window, remember: bool) {
        if index != self.active_workspace {
            return;
        }
        let Some(id) = self.window_id(&target) else {
            return;
        };
        if !self.window_is_visible(index, id) {
            self.workspaces[index].fullscreen = None;
            self.workspaces[index].maximized = None;
            self.relayout_active_workspace();
        }
        self.apply_managed_focus(&target, remember);
    }

    pub fn restore_window(&mut self, id: WindowId) -> bool {
        self.desktop_state_dirty = true;
        for (workspace_index, workspace) in self.workspaces.iter_mut().enumerate() {
            let Some(entry) = workspace.windows.iter_mut().find(|entry| entry.id == id) else {
                continue;
            };
            if entry.minimized {
                entry.minimized = false;
                let window = entry.window.clone();
                workspace
                    .minimized_history
                    .retain(|candidate| candidate != &window);
                if self
                    .visible_workspaces()
                    .any(|visible| visible == workspace_index)
                {
                    self.relayout_active_workspace();
                }
            }
            return true;
        }
        false
    }

    pub(crate) fn track_committed_size(&mut self, window: &Window) {
        // Clients can acknowledge a new layout before committing the resized buffer.
        if let Some(entry) = self
            .workspaces
            .iter_mut()
            .flat_map(|ws| &mut ws.windows)
            .find(|entry| &entry.window == window)
        {
            let size = window.geometry().size;
            if entry.committed_size.replace(size) != Some(size) {
                self.desktop_state_dirty = true;
            }
        }
    }

    pub fn window_info(&self) -> Vec<WindowInfo> {
        let focused = self
            .keyboard
            .current_focus()
            .and_then(|focus| focus.wl_surface().map(|surface| surface.into_owned()));
        self.workspaces
            .iter()
            .enumerate()
            .flat_map(|(workspace, state)| {
                let focused = focused.clone();
                state.windows.iter().map(move |entry| {
                    let (title, app_id, wl_surface) = if let Some(surface) = entry.window.toplevel()
                    {
                        let (title, app_id) = smithay::wayland::compositor::with_states(
                            surface.wl_surface(),
                            |states| {
                                let attributes = states
                                    .data_map
                                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                                    .expect("XDG toplevel data")
                                    .lock()
                                    .unwrap();
                                (
                                    attributes.title.clone().unwrap_or_default(),
                                    attributes.app_id.clone().unwrap_or_default(),
                                )
                            },
                        );
                        (title, app_id, Some(surface.wl_surface().clone()))
                    } else if let Some(surface) = entry.window.x11_surface() {
                        (surface.title(), surface.class(), surface.wl_surface())
                    } else {
                        (String::new(), String::new(), None)
                    };
                    WindowInfo {
                        id: entry.id,
                        pid: entry.pid,
                        geometry: self
                            .space
                            .element_geometry(&entry.window)
                            .filter(|g| g.size.w > 0 && g.size.h > 0)
                            .map(|g| knave_desktop_api::WindowGeometry {
                                x: g.loc.x,
                                y: g.loc.y,
                                width: g.size.w,
                                height: g.size.h,
                            }),
                        title,
                        app_id,
                        workspace: WorkspaceId((workspace + 1) as u32),
                        minimized: entry.minimized,
                        floating: entry.floating.is_some(),
                        fullscreen: state.fullscreen == Some(entry.id),
                        maximized: state.maximized == Some(entry.id),
                        focused: focused
                            .as_ref()
                            .is_some_and(|focused| wl_surface.as_ref() == Some(focused)),
                    }
                })
            })
            .collect()
    }

    pub fn workspace_info(&self) -> Vec<WorkspaceInfo> {
        let visible: Vec<_> = self.visible_workspaces().collect();
        self.workspaces
            .iter()
            .enumerate()
            .filter(|(index, _)| self.workspace_is_assigned(*index))
            .map(|(index, workspace)| WorkspaceInfo {
                workspace: WorkspaceId((index + 1) as u32),
                number: self.workspace_number(index),
                owner: self
                    .workspace_owner(index)
                    .map(smithay::output::Output::name),
                active: index == self.active_workspace,
                output: self
                    .output_for_workspace(index)
                    .filter(|_| visible.contains(&index))
                    .map(smithay::output::Output::name),
                window_count: workspace.windows.len() as u32,
                visible_window_count: self
                    .workspace_layout(index)
                    .iter()
                    .filter(|(_, _, _, _, _, visible)| *visible)
                    .count() as u32,
            })
            .collect()
    }

    pub fn active_window_info(&self) -> Option<WindowInfo> {
        self.window_info().into_iter().find(|window| window.focused)
    }

    pub(crate) fn focused_window(&self) -> Option<Window> {
        let focused = self.keyboard.current_focus()?;
        self.workspaces[self.active_workspace]
            .windows
            .iter()
            .find(|entry| KeyboardFocus::for_window(&entry.window).as_ref() == Some(&focused))
            .map(|entry| entry.window.clone())
    }

    fn remember_focused_window(&mut self, window: &Window) {
        for workspace in &mut self.workspaces {
            let Some(id) = workspace
                .windows
                .iter()
                .find(|entry| entry.window == *window)
                .map(|entry| entry.id)
            else {
                continue;
            };
            workspace.focus_history.retain(|candidate| *candidate != id);
            workspace.focus_history.push(id);
            return;
        }
    }

    fn remember_current_window_focus(&mut self) {
        let Some(focus) = self.keyboard.current_focus() else {
            return;
        };
        let window = self
            .workspaces
            .iter()
            .flat_map(|workspace| workspace.windows.iter())
            .find(|entry| KeyboardFocus::for_window(&entry.window).as_ref() == Some(&focus))
            .map(|entry| entry.window.clone());
        if let Some(window) = window {
            self.remember_focused_window(&window);
        }
    }

    pub(crate) fn window_id(&self, window: &Window) -> Option<WindowId> {
        self.workspaces
            .iter()
            .flat_map(|workspace| workspace.windows.iter())
            .find(|entry| entry.window == *window)
            .map(|entry| entry.id)
    }

    fn window_is_visible(&self, index: usize, id: WindowId) -> bool {
        let Some(entry) = self.workspaces[index]
            .windows
            .iter()
            .find(|entry| entry.id == id)
        else {
            return false;
        };
        self.workspace_layout(index)
            .into_iter()
            .any(|(window, _, _, _, _, visible)| visible && window == entry.window)
    }

    fn last_visible_window(&self, index: usize) -> Option<Window> {
        let layout = self.workspace_layout(index);
        let windows = &self.workspaces[index].windows;
        for id in self.workspaces[index].focus_history.iter().rev().copied() {
            if let Some(entry) = windows.iter().find(|entry| entry.id == id)
                && layout
                    .iter()
                    .any(|(window, _, _, _, _, visible)| *visible && *window == entry.window)
            {
                return Some(entry.window.clone());
            }
        }
        windows
            .iter()
            .rev()
            .find(|entry| {
                layout
                    .iter()
                    .any(|(window, _, _, _, _, visible)| *visible && *window == entry.window)
            })
            .map(|entry| entry.window.clone())
    }

    fn active_focus_is_valid(&self) -> bool {
        let Some(focus) = self.keyboard.current_focus() else {
            return false;
        };
        if self
            .exclusive_layer_focus()
            .as_ref()
            .is_some_and(|layer| layer == &focus)
        {
            return true;
        }
        let layout = self.workspace_layout(self.active_workspace);
        layout.iter().any(|(window, _, _, _, _, visible)| {
            *visible && KeyboardFocus::for_window(window).as_ref() == Some(&focus)
        })
    }

    pub(crate) fn focus_managed_window(&mut self, window: &Window) -> bool {
        self.apply_managed_focus(window, true)
    }

    fn raise_floating_window(&mut self, window: &Window) {
        let workspace = &self.workspaces[self.active_workspace];
        let Some(entry) = workspace
            .windows
            .iter()
            .find(|entry| entry.window == *window && entry.floating.is_some())
        else {
            return;
        };
        let target = entry.id;
        let mut root = target;
        for _ in 0..workspace.windows.len() {
            let Some(parent) = workspace
                .windows
                .iter()
                .find(|entry| entry.id == root)
                .and_then(|entry| entry.parent)
                .and_then(|id| workspace.windows.iter().find(|entry| entry.id == id))
                .filter(|entry| entry.floating.is_some())
            else {
                break;
            };
            root = parent.id;
        }
        // Keep floating families together, with descendants above their parents.
        // This order is independent of tiling and MRU keyboard-cycle order.
        let mut order: Vec<_> = self
            .workspace_layout(self.active_workspace)
            .into_iter()
            .map(|(window, ..)| window)
            .collect();
        order.sort_by_key(|window| {
            let entry = workspace
                .windows
                .iter()
                .find(|entry| entry.window == *window)
                .unwrap();
            (
                entry.id == root || workspace.descendant_of(entry, root),
                entry.id == target || workspace.descendant_of(entry, target),
            )
        });
        let changed = order.iter().enumerate().any(|(rank, window)| {
            workspace
                .windows
                .iter()
                .any(|entry| entry.window == *window && entry.stacking_order != rank as u64)
        });
        if !changed {
            return;
        }
        for (rank, window) in order.iter().enumerate() {
            let entry = self.workspaces[self.active_workspace]
                .windows
                .iter_mut()
                .find(|entry| entry.window == *window)
                .unwrap();
            entry.stacking_order = rank as u64;
        }
        self.desktop_state_dirty = true;
        // Reuse layout order for rendering, hit testing, previews and XWayland.
        for (window, _, _, _, tiled, visible) in self.workspace_layout(self.active_workspace) {
            if !tiled && visible {
                self.space.raise_element(&window, false);
            }
        }
        self.refresh_unmanaged_x11_windows();
        self.sync_x11_stacking();
        self.request_repaint();
    }

    fn apply_managed_focus(&mut self, window: &Window, remember: bool) -> bool {
        let Some(index) = self.workspace_for_window(window) else {
            return false;
        };
        let Some(id) = self.window_id(window) else {
            return false;
        };
        if !self.host_focused
            || index != self.active_workspace
            || !self.window_is_visible(index, id)
        {
            return false;
        }
        let Some(surface) = KeyboardFocus::for_window(window) else {
            return false;
        };
        if remember {
            self.remember_focused_window(window);
        }
        // Wine may confine or recenter the cursor immediately on X11 FocusIn.
        // During a workspace slide the destination has no pointer target yet.
        if self.workspace_motion.active()
            && matches!(surface, KeyboardFocus::X11(_))
            && self.workspaces[index].fullscreen == Some(id)
            && self.exclusive_layer_focus().is_none()
        {
            if self.keyboard.current_focus().is_some() {
                self.keyboard
                    .clone()
                    .set_focus(self, None, SERIAL_COUNTER.next_serial());
            }
            return true;
        }
        for entry in &self.workspaces[self.active_workspace].windows {
            Self::set_activated(&entry.window, entry.window == *window);
        }
        let surface = self.exclusive_layer_focus().unwrap_or(surface);
        if KeyboardFocus::for_window(window).as_ref() == Some(&surface) {
            self.raise_floating_window(window);
        }
        if self.keyboard.current_focus().as_ref() != Some(&surface) {
            self.keyboard
                .clone()
                .set_focus(self, Some(surface), SERIAL_COUNTER.next_serial());
        }
        true
    }

    pub fn restore_active_workspace_focus(&mut self) {
        self.restore_active_workspace_focus_inner(false);
    }

    fn restore_active_workspace_focus_inner(&mut self, force: bool) {
        if !self.host_focused
            || self.keyboard.is_grabbed()
            || (!force && self.active_focus_is_valid())
        {
            return;
        }
        if let Some(window) = self.last_visible_window(self.active_workspace) {
            self.focus_managed_window(&window);
        } else if self.keyboard.current_focus().is_some() {
            self.keyboard
                .clone()
                .set_focus(self, None, SERIAL_COUNTER.next_serial());
        }
    }

    fn window_for_toplevel(&self, surface: &ToplevelSurface) -> Option<Window> {
        self.workspaces
            .iter()
            .flat_map(|workspace| &workspace.windows)
            .find(|entry| entry.window.toplevel() == Some(surface))
            .map(|entry| entry.window.clone())
    }

    pub fn window_for_surface(
        &self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) -> Option<Window> {
        self.workspaces
            .iter()
            .flat_map(|workspace| &workspace.windows)
            .find(|entry| Self::window_surface(&entry.window).as_ref() == Some(surface))
            .map(|entry| entry.window.clone())
            .or_else(|| {
                self.unmanaged_x11_windows
                    .iter()
                    .find(|entry| Self::window_surface(&entry.window).as_ref() == Some(surface))
                    .map(|entry| entry.window.clone())
            })
    }

    pub fn workspace_for_window(&self, window: &Window) -> Option<usize> {
        self.workspaces
            .iter()
            .position(|workspace| {
                workspace
                    .windows
                    .iter()
                    .any(|entry| entry.window == *window)
            })
            .or_else(|| {
                self.unmanaged_x11_windows
                    .iter()
                    .find(|entry| entry.window == *window)
                    .map(|entry| entry.workspace)
            })
    }

    pub fn window_for_x11_surface(&self, surface: &X11Surface) -> Option<Window> {
        self.workspaces
            .iter()
            .flat_map(|workspace| &workspace.windows)
            .map(|entry| &entry.window)
            .chain(self.unmanaged_x11_windows.iter().map(|entry| &entry.window))
            .find(|window| window.x11_surface() == Some(surface))
            .cloned()
    }

    pub fn window_for_x11_id(&self, id: u32) -> Option<Window> {
        self.workspaces
            .iter()
            .flat_map(|workspace| &workspace.windows)
            .map(|entry| &entry.window)
            .chain(self.unmanaged_x11_windows.iter().map(|entry| &entry.window))
            .find(|window| {
                window
                    .x11_surface()
                    .is_some_and(|surface| surface.window_id() == id)
            })
            .cloned()
    }

    pub(crate) fn input_shape(
        &self,
        window: &Window,
        rect: Geometry,
    ) -> (Geometry, [f32; 4], Geometry, [f32; 4]) {
        let (fullscreen, view) = self
            .workspaces
            .iter()
            .find_map(|workspace| {
                let entry = workspace
                    .windows
                    .iter()
                    .find(|entry| entry.window == *window)?;
                let appearance = &self.config.appearance;
                let fullscreen = workspace.fullscreen == Some(entry.id);
                let view = if fullscreen {
                    knave_config::appearance::ViewEffects::NONE
                } else if workspace.maximized == Some(entry.id) {
                    appearance.views.maximized
                } else if entry.floating.is_some() {
                    appearance.views.floating
                } else {
                    appearance.views.tiled
                };
                Some((fullscreen, view))
            })
            .unwrap_or((false, knave_config::appearance::ViewEffects::NONE));
        let width = if view.borders {
            self.config.appearance.border.width
        } else {
            Default::default()
        };
        let titlebar = titlebar_rect(window, rect, fullscreen, self.config.titlebar.enabled);
        let frame = crate::appearance::frame_rect(rect, titlebar);
        let outer = crate::appearance::outer_rect(rect, titlebar, width);
        let radii = crate::appearance::render::normalized_radii(
            if view.radius {
                self.config.appearance.border.radius
            } else {
                Default::default()
            },
            outer.size,
        );
        let inner = [
            (radii[0] - f32::from(width.top.max(width.left))).max(0.0),
            (radii[1] - f32::from(width.top.max(width.right))).max(0.0),
            (radii[2] - f32::from(width.bottom.max(width.right))).max(0.0),
            (radii[3] - f32::from(width.bottom.max(width.left))).max(0.0),
        ];
        (outer, radii, frame, inner)
    }

    pub(crate) fn input_window_at_pointer(
        &self,
    ) -> Option<(Window, Point<i32, smithay::utils::Logical>)> {
        self.input_window_at(self.pointer_location)
    }

    fn pointer_workspace_layout(
        &self,
        location: Point<f64, smithay::utils::Logical>,
    ) -> Option<(usize, Vec<WindowPlacement>)> {
        let workspace = if self.outputs_extended() {
            self.workspace_at(location)?
        } else {
            self.active_workspace
        };
        Some((workspace, self.workspace_layout(workspace)))
    }

    pub(crate) fn input_window_at_with_layout(
        &self,
        pointer_location: Point<f64, smithay::utils::Logical>,
        workspace: usize,
        layout: &[WindowPlacement],
    ) -> Option<(Window, Point<i32, smithay::utils::Logical>)> {
        let animating = if self.outputs_extended() {
            self.output_for_workspace(workspace)
                .is_some_and(|output| self.output_animating(output))
        } else {
            self.timed_workspace_motion()
        };
        let fullscreen = self.workspaces[workspace].fullscreen;
        if animating && (!self.workspace_motion.active() || fullscreen.is_none()) {
            return None;
        }
        for window in self.space.elements().rev() {
            // Let XWayland process pointer enter during the slide, before
            // giving the fullscreen client X11 keyboard focus on completion.
            if animating && (window.x11_surface().is_none() || self.window_id(window) != fullscreen)
            {
                continue;
            }
            if self.outputs_extended() && self.workspace_for_window(window) != Some(workspace) {
                continue;
            }
            let location = self.space.element_location(window)?;
            let origin = Self::pointer_origin(window, location);
            let Some((surface, _)) =
                window.surface_under(pointer_location - origin.to_f64(), WindowSurfaceType::ALL)
            else {
                continue;
            };
            let rect = layout
                .iter()
                .find(|entry| entry.0 == *window && (entry.2 || entry.3 || entry.4))
                .map(|entry| entry.1)
                .unwrap_or_else(|| Geometry::new(location, window.geometry().size));
            let root =
                std::iter::successors(Some(surface), smithay::wayland::compositor::get_parent)
                    .last();
            if root == Self::window_surface(window) {
                let (_, _, frame, radii) = self.input_shape(window, rect);
                if !crate::appearance::rounded_contains(frame, radii, pointer_location) {
                    continue;
                }
            }
            return Some((window.clone(), origin));
        }
        None
    }

    fn input_window_at(
        &self,
        location: Point<f64, smithay::utils::Logical>,
    ) -> Option<(Window, Point<i32, smithay::utils::Logical>)> {
        // Match rendered bounds while a client retains an old or oversized buffer.
        let (workspace, layout) = self.pointer_workspace_layout(location)?;
        self.input_window_at_with_layout(location, workspace, &layout)
    }

    fn border_window_at_with_layout(
        &self,
        location: Point<f64, smithay::utils::Logical>,
        workspace: usize,
        layout: &[WindowPlacement],
    ) -> Option<(Window, Point<i32, smithay::utils::Logical>)> {
        let animating = if self.outputs_extended() {
            self.output_for_workspace(workspace)
                .is_some_and(|output| self.output_animating(output))
        } else {
            self.timed_workspace_motion()
        };
        if animating {
            return None;
        }
        for window in self.space.elements().rev() {
            if self.outputs_extended() && self.workspace_for_window(window) != Some(workspace) {
                continue;
            }
            let win_location = self.space.element_location(window)?;
            let rect = layout
                .iter()
                .find(|entry| entry.0 == *window && (entry.2 || entry.3 || entry.4))
                .map(|entry| entry.1)
                .unwrap_or_else(|| Geometry::new(win_location, window.geometry().size));
            let (outer, radii, _, _) = self.input_shape(window, rect);
            if !rect.to_f64().contains(location)
                && crate::appearance::rounded_contains(outer, radii, location)
            {
                return Some((window.clone(), win_location - window.geometry().loc));
            }
        }
        None
    }

    fn focus_layer_at(&mut self, location: Point<f64, smithay::utils::Logical>) -> bool {
        let top_layer = self
            .host_focused
            .then(|| self.layer_at(location, true))
            .flatten();
        let ws_layout = self.pointer_workspace_layout(location);
        let input_hit = ws_layout
            .as_ref()
            .and_then(|(ws, layout)| self.input_window_at_with_layout(location, *ws, layout));
        let border_hit = if input_hit.is_none() {
            ws_layout
                .as_ref()
                .and_then(|(ws, layout)| self.border_window_at_with_layout(location, *ws, layout))
        } else {
            None
        };
        self.focus_layer_at_with(
            location,
            top_layer.as_ref().and_then(|(_, _, f)| f.as_ref()),
            input_hit.is_some() || border_hit.is_some(),
        )
    }

    fn focus_layer_at_with(
        &mut self,
        location: Point<f64, smithay::utils::Logical>,
        top_focus: Option<&KeyboardFocus>,
        has_window_hit: bool,
    ) -> bool {
        if let Some(focus) = self.exclusive_layer_focus() {
            self.focus_layer(focus);
            return true;
        }
        if self.host_focused
            && let Some(focus) = top_focus
        {
            self.focus_layer(focus.clone());
            return true;
        }
        if self.host_focused
            && !has_window_hit
            && let Some((_, _, Some(focus))) = self.layer_at(location, false)
        {
            self.focus_layer(focus);
            return true;
        }
        false
    }

    fn focus_layer_at_pointer(&mut self) -> bool {
        self.focus_layer_at(self.pointer_location)
    }

    pub(crate) fn focus_window_at(&mut self, location: Point<f64, smithay::utils::Logical>) {
        self.focus_output_at(location);
        let top_layer = self
            .host_focused
            .then(|| self.layer_at(location, true))
            .flatten();
        let ws_layout = self.pointer_workspace_layout(location);
        let input_hit = ws_layout
            .as_ref()
            .and_then(|(ws, layout)| self.input_window_at_with_layout(location, *ws, layout));
        let border_hit = if input_hit.is_none() {
            ws_layout
                .as_ref()
                .and_then(|(ws, layout)| self.border_window_at_with_layout(location, *ws, layout))
        } else {
            None
        };
        let hit = input_hit.or(border_hit);
        if self.focus_layer_at_with(
            location,
            top_layer.as_ref().and_then(|(_, _, f)| f.as_ref()),
            hit.is_some(),
        ) {
            return;
        }
        if self.host_focused && matches!(top_layer, Some((_, _, None))) {
            // A noninteractive panel receives the click, not the obscured window.
            self.restore_active_workspace_focus();
            return;
        }
        let keyboard_surface =
            hit.as_ref()
                .filter(|_| self.host_focused)
                .and_then(|(window, _)| {
                    if window
                        .x11_surface()
                        .is_some_and(|surface| surface.is_override_redirect())
                    {
                        self.unmanaged_x11_windows
                            .iter()
                            .find(|entry| entry.window == *window)
                            .and_then(|entry| entry.parent.as_ref())
                            .and_then(KeyboardFocus::for_window)
                            .or_else(|| {
                                self.keyboard.current_focus().filter(|focus| {
                                    self.space.elements().any(|window| {
                                        KeyboardFocus::for_window(window).as_ref() == Some(focus)
                                    })
                                })
                            })
                    } else {
                        KeyboardFocus::for_window(window)
                    }
                });
        if keyboard_surface.is_none() && self.host_focused {
            // Empty space must not deactivate a visible workspace window.
            self.restore_active_workspace_focus();
            return;
        }
        let focused_window = keyboard_surface.as_ref().and_then(|focus| {
            self.workspaces
                .iter()
                .flat_map(|workspace| workspace.windows.iter())
                .find(|entry| KeyboardFocus::for_window(&entry.window).as_ref() == Some(focus))
                .map(|entry| entry.window.clone())
        });
        if let Some(window) = focused_window.as_ref() {
            self.remember_focused_window(window);
            self.raise_floating_window(window);
        }
        if self.keyboard.current_focus() != keyboard_surface {
            for entry in &self.workspaces[self.active_workspace].windows {
                let activated = keyboard_surface.as_ref().is_some_and(|surface| {
                    KeyboardFocus::for_window(&entry.window).as_ref() == Some(surface)
                });
                Self::set_activated(&entry.window, activated);
            }
            let keyboard = self.keyboard.clone();
            keyboard.set_focus(self, keyboard_surface, SERIAL_COUNTER.next_serial());
        }
    }

    pub fn focus_window_at_pointer(&mut self) {
        self.focus_window_at(self.pointer_location);
    }
    /// End any drag before focus moves away from its application.
    pub fn release_pointer_buttons(&mut self) {
        self.cancel_window_interaction();
        let pointer = self.pointer.clone();
        for button in std::mem::take(&mut self.pressed_buttons) {
            pointer.button(
                self,
                &smithay::input::pointer::ButtonEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: smithay::backend::input::InputTime::now(),
                    button,
                    state: smithay::backend::input::ButtonState::Released,
                },
            );
        }
        if pointer.is_grabbed() {
            pointer.unset_grab(
                self,
                SERIAL_COUNTER.next_serial(),
                smithay::backend::input::InputTime::now(),
            );
        }
        pointer.frame(self);
    }
    pub fn refresh_pointer(&mut self, time: u32) {
        self.request_repaint();
        self.refresh_pointer_surface(time);
        if !self.host_focused {
            if self.keyboard.current_focus().is_some() {
                self.keyboard
                    .clone()
                    .set_focus(self, None, SERIAL_COUNTER.next_serial());
            }
        } else if !self.pointer.is_grabbed() {
            self.focus_layer_at_pointer();
        }
    }

    pub fn refresh_pointer_and_focus(&mut self, time: u32) {
        self.request_repaint();
        let focus = self.pointer_focus_at(self.pointer_location);
        self.send_pointer_motion(focus.clone(), time);
        if !self.pointer.is_grabbed() {
            self.focus_window_at_pointer();
            // Raising a floating family can expose a dialog under the cursor.
            let raised_focus = self.pointer_focus_at(self.pointer_location);
            if raised_focus != focus {
                self.send_pointer_motion(raised_focus, time);
            }
        }
    }

    /// Backend motion entry point: refresh cursor and hit-test visuals, and
    /// move keyboard focus to the window under the pointer when focus follow
    /// is enabled (hover-to-focus; otherwise focus switches on click only).
    pub fn refresh_pointer_motion(&mut self, time: u32) {
        if self.config.input.focus_follows_mouse {
            self.refresh_pointer_and_focus(time);
        } else {
            self.refresh_pointer(time);
        }
    }

    pub(crate) fn pointer_focus_at(
        &self,
        location: Point<f64, smithay::utils::Logical>,
    ) -> Option<crate::pointer_capture::SurfaceFocus> {
        if self.host_focused {
            self.layer_at(location, true)
                .map(|(surface, origin, _)| (surface, origin))
                .or_else(|| {
                    self.input_window_at(location).and_then(|(window, origin)| {
                        window
                            .surface_under(location - origin.to_f64(), WindowSurfaceType::ALL)
                            .map(|(surface, location)| {
                                (surface, location.to_f64() + origin.to_f64())
                            })
                    })
                })
                .or_else(|| {
                    self.layer_at(location, false)
                        .map(|(surface, origin, _)| (surface, origin))
                })
        } else {
            None
        }
    }

    pub fn refresh_pointer_surface(&mut self, time: u32) {
        let focus = self.pointer_focus_at(self.pointer_location);
        self.send_pointer_motion(focus, time);
    }

    fn send_pointer_motion(
        &mut self,
        focus: Option<crate::pointer_capture::SurfaceFocus>,
        time: u32,
    ) {
        let pointer = self.pointer.clone();
        if self.pointer_locked_at(focus.as_ref()) {
            return;
        }
        let grabbed = pointer.is_grabbed();
        let focused_surface = focus.as_ref().map(|(surface, _)| surface);
        // A commit may refresh hit testing without moving the pointer.
        // Repeating absolute motion can undo an X11 client's cursor warp.
        if grabbed
            || self.last_pointer_motion_focus != focus
            || pointer.current_location() != self.pointer_location
            || pointer.current_focus().as_ref() != focused_surface
        {
            pointer.motion(
                self,
                focus.clone(),
                &MotionEvent {
                    location: self.pointer_location,
                    serial: SERIAL_COUNTER.next_serial(),
                    time: smithay::backend::input::InputTime::from_millis(time),
                },
            );
        }
        self.last_pointer_motion_focus = if grabbed { None } else { focus.clone() };
        self.activate_pointer_constraint(focus.as_ref());
        pointer.frame(self);
        if std::mem::take(&mut self.interaction_cleanup_pending) {
            self.release_pointer_buttons();
        }
        let has_top_layer = self.layer_under_pointer(true).is_some();
        let has_exclusive_layer = self.exclusive_layer_focus().is_some();
        let layout = self.workspace_layout(self.active_workspace);
        let hit =
            self.input_window_at_with_layout(self.pointer_location, self.active_workspace, &layout);
        let split_hit = self.split_drag_active
            || self
                .split_under_pointer_with(has_top_layer, has_exclusive_layer)
                .is_some();
        let split_cursor = split_hit.then(|| {
            if self
                .master_position(self.active_workspace)
                .is_horizontal_split()
            {
                smithay::input::pointer::CursorIcon::ColResize
            } else {
                smithay::input::pointer::CursorIcon::RowResize
            }
        });
        self.cursor.set_split_override(split_cursor);
        self.update_interaction_cursor_with(
            has_top_layer,
            has_exclusive_layer,
            hit.as_ref(),
            &layout,
            split_hit,
        );
    }

    pub fn remove_window(&mut self, surface: &ToplevelSurface) {
        self.desktop_state_dirty = true;
        if let Some(window) = self.window_for_toplevel(surface) {
            self.remove_managed_window(&window);
        }
    }

    pub(crate) fn remove_x11_windows(&mut self) {
        // Dead X11 surfaces no longer compare equal, even to themselves.
        let stale: Vec<_> = self
            .workspaces
            .iter()
            .flat_map(|w| &w.windows)
            .map(|e| &e.window)
            .chain(self.unmanaged_x11_windows.iter().map(|e| &e.window))
            .filter(|window| window.x11_surface().is_some())
            .cloned()
            .collect();
        for window in stale {
            self.forget_x11_window(window);
        }
    }

    pub fn remove_x11_window(&mut self, surface: &X11Surface) {
        if let Some(window) = self.window_for_x11_surface(surface) {
            self.forget_x11_window(window);
        }
    }

    fn forget_x11_window(&mut self, window: Window) {
        self.desktop_state_dirty = true;
        if window
            .x11_surface()
            .is_some_and(X11Surface::is_override_redirect)
        {
            if self.pointer.current_focus() == Self::window_surface(&window) {
                self.release_pointer_buttons();
            }
            self.space.unmap_elem(&window);
            self.unmanaged_x11_windows
                .retain(|entry| entry.window != window);
            self.trim_dynamic_workspaces();
            self.refresh_unmanaged_x11_windows();
            self.sync_x11_stacking();
            self.refresh_pointer(0);
        } else {
            self.remove_managed_window(&window);
        }
    }

    fn remove_managed_window(&mut self, target: &Window) {
        if let Some(id) = self.window_id(target) {
            self.appearance_renderer.remove_titlebar(id);
        }
        self.appearance_renderer.clear();
        for workspace in &mut self.workspaces {
            let removed: Vec<_> = workspace
                .windows
                .extract_if(.., |entry| &entry.window == target)
                .map(|entry| (entry.id, entry.window))
                .collect();
            if !workspace
                .windows
                .iter()
                .any(|entry| Some(entry.id) == workspace.fullscreen)
            {
                workspace.fullscreen = None;
            }
            for (id, window) in removed {
                if workspace.maximized == Some(id) {
                    workspace.maximized = None;
                }
                self.space.unmap_elem(&window);
                workspace.focus_history.retain(|candidate| *candidate != id);
                workspace
                    .minimized_history
                    .retain(|candidate| candidate != &window);
            }
        }
        self.trim_dynamic_workspaces();
        self.relayout_active_workspace();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn master_stack_layouts_zero_to_three_windows() {
        let output = (800, 600).into();
        assert!(master_stack_layout(output, 0, 5000, MasterPosition::Left, &[]).is_empty());
        assert_eq!(
            master_stack_layout(output, 1, 5000, MasterPosition::Left, &[]),
            vec![((0, 0).into(), (800, 600).into())]
        );
        assert_eq!(
            master_stack_layout(output, 2, 5000, MasterPosition::Left, &[]),
            vec![
                ((0, 0).into(), (400, 600).into()),
                ((400, 0).into(), (400, 600).into()),
            ]
        );
        assert_eq!(
            master_stack_layout(output, 3, 5000, MasterPosition::Left, &[]),
            vec![
                ((0, 0).into(), (400, 600).into()),
                ((400, 0).into(), (400, 300).into()),
                ((400, 300).into(), (400, 300).into()),
            ]
        );
    }

    #[test]
    fn master_stack_layouts_support_all_four_positions() {
        let output = (800, 600).into();
        assert_eq!(
            master_stack_layout(output, 3, 5000, MasterPosition::Right, &[]),
            vec![
                ((400, 0).into(), (400, 600).into()),
                ((0, 0).into(), (400, 300).into()),
                ((0, 300).into(), (400, 300).into()),
            ]
        );
        assert_eq!(
            master_stack_layout(output, 3, 5000, MasterPosition::Top, &[]),
            vec![
                ((0, 0).into(), (800, 300).into()),
                ((0, 300).into(), (400, 300).into()),
                ((400, 300).into(), (400, 300).into()),
            ]
        );
        assert_eq!(
            master_stack_layout(output, 3, 5000, MasterPosition::Bottom, &[]),
            vec![
                ((0, 300).into(), (800, 300).into()),
                ((0, 0).into(), (400, 300).into()),
                ((400, 0).into(), (400, 300).into()),
            ]
        );
    }

    #[test]
    fn ratios_preserve_coverage_and_single_window_ignores_split() {
        for width in [10, 801, 1920] {
            for ratio in [1000, 3333, 6000, 9000] {
                for position in [
                    MasterPosition::Left,
                    MasterPosition::Right,
                    MasterPosition::Top,
                    MasterPosition::Bottom,
                ] {
                    let layout = master_stack_layout((width, 601).into(), 4, ratio, position, &[]);
                    if position.is_horizontal_split() {
                        assert_eq!(layout[0].1.w + layout[1].1.w, width);
                        assert_eq!(layout[1..].iter().map(|(_, size)| size.h).sum::<i32>(), 601);
                    } else {
                        assert_eq!(layout[0].1.h + layout[1].1.h, 601);
                        assert_eq!(
                            layout[1..].iter().map(|(_, size)| size.w).sum::<i32>(),
                            width
                        );
                    }
                    assert_eq!(
                        master_stack_layout((width, 601).into(), 1, ratio, position, &[])[0]
                            .1
                            .w,
                        width
                    );
                }
            }
        }
    }

    #[test]
    fn stack_absorbs_integer_remainders() {
        let layout = master_stack_layout((801, 601).into(), 4, 5000, MasterPosition::Left, &[]);
        assert_eq!(layout[0], ((0, 0).into(), (400, 601).into()));
        assert_eq!(layout[3], ((400, 400).into(), (401, 201).into()));
    }

    #[test]
    fn cycle_target_walks_wraps_and_restarts_without_focus() {
        use crate::dispatch::FocusCycleStep;
        let sequence = [3, 1, 0, 2];
        assert_eq!(
            Villain::next_focus_target(&sequence, Some(0), FocusCycleStep::Next),
            Some(2)
        );
        assert_eq!(
            Villain::next_focus_target(&sequence, Some(2), FocusCycleStep::Next),
            Some(3)
        );
        assert_eq!(
            Villain::next_focus_target(&sequence, Some(3), FocusCycleStep::Previous),
            Some(2)
        );
        assert_eq!(
            Villain::next_focus_target(&sequence, Some(0), FocusCycleStep::Previous),
            Some(1)
        );
        // Unfocused or non-candidate focus starts at the sequence head.
        assert_eq!(
            Villain::next_focus_target(&sequence, None, FocusCycleStep::Next),
            Some(3)
        );
        assert_eq!(
            Villain::next_focus_target(&sequence, Some(7), FocusCycleStep::Next),
            Some(3)
        );
        // A single candidate cycle is a no-op in every direction.
        assert_eq!(
            Villain::next_focus_target(&[0], Some(0), FocusCycleStep::Next),
            Some(0)
        );
        assert_eq!(
            Villain::next_focus_target(&[0], Some(0), FocusCycleStep::Previous),
            Some(0)
        );
        assert_eq!(
            Villain::next_focus_target(&[], None, FocusCycleStep::Next),
            None
        );
    }

    #[test]
    fn directional_focus_prefers_nearest_strictly_in_direction() {
        use crate::dispatch::FocusDirection;
        // Three horizontal centers with the origin between the first two.
        let centers = [(100.0, 150.0), (400.0, 150.0), (700.0, 150.0)];
        let origin = (250.0, 150.0);
        assert_eq!(
            nearest_center_in_direction(&centers, origin, FocusDirection::Left),
            Some(0)
        );
        assert_eq!(
            nearest_center_in_direction(&centers, origin, FocusDirection::Right),
            Some(1)
        );
        assert_eq!(
            nearest_center_in_direction(&centers, origin, FocusDirection::Up),
            None
        );
        assert_eq!(
            nearest_center_in_direction(&centers, origin, FocusDirection::Down),
            None
        );
        // Vertical stacking: down without wrap, and distance beats iteration
        // order when two candidates share the origin column.
        let stack = [(200.0, 100.0), (200.0, 500.0), (200.0, 300.0)];
        assert_eq!(
            nearest_center_in_direction(&stack, (200.0, 200.0), FocusDirection::Down),
            Some(2)
        );
        assert_eq!(
            nearest_center_in_direction(&stack, (200.0, 600.0), FocusDirection::Down),
            None,
            "no wrap-off-screen candidates"
        );
        // Same-distance candidates keep the iteration order.
        let tie = [(100.0, 200.0), (500.0, 200.0)];
        assert_eq!(
            nearest_center_in_direction(&tie, (300.0, 200.0), FocusDirection::Right),
            Some(1)
        );
        assert_eq!(
            nearest_center_in_direction(&tie, (0.0, 200.0), FocusDirection::Right),
            Some(0)
        );
    }
}

#[cfg(test)]
#[path = "window_tests.rs"]
mod request_tests;

pub(crate) fn stack_slot_sizes(state: &Villain, weights: &[(WindowId, u32)]) -> Vec<i32> {
    let extent = state
        .split_context()
        .map(|c| {
            if c.position.is_horizontal_split() {
                c.area.size.h
            } else {
                c.area.size.w
            }
        })
        .unwrap_or(1);
    weighted_heights(extent, &weights.iter().map(|(_, w)| *w).collect::<Vec<_>>())
}
