//! Dragging one window from the active preview onto another workspace card.
use super::view::contains;
use super::*;

/// Movement below this distance stays an ordinary click on the preview.
const DRAG_THRESHOLD: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct WindowDrag {
    pub(super) window: WindowId,
    pub(super) source: WorkspaceId,
    origin: [f32; 2],
    /// Set once the pointer passes the threshold; until then the press is a click.
    pub(super) active: bool,
    /// The valid destination currently under the pointer.
    pub(super) target: Option<WorkspaceId>,
}

impl Overview {
    pub(super) fn active_drag(&self) -> Option<WindowDrag> {
        self.window_drag.filter(|drag| drag.active)
    }

    fn drag_candidate(&self, point: [f32; 2]) -> Option<WindowDrag> {
        if self.pending
            || !self.connected
            || !self.query.text().is_empty()
            || self.all_apps
            || !self.surface_visible()
        {
            return None;
        }
        // Window controls keep their click behavior.
        if self
            .hovered_preview()
            .is_some_and(|(_, toolbar)| contains(toolbar, point))
            || self
                .scene
                .hit_test(point)
                .and_then(|id| self.targets.get(&id))
                .is_some_and(|target| matches!(target, Target::WindowControl(..)))
        {
            return None;
        }
        let (pane, mut windows) = self.preview_projection()?;
        if !contains(pane, point) {
            return None;
        }
        let (window, _) = windows.find(|(_, rect)| contains(*rect, point))?;
        let drag = WindowDrag {
            window,
            source: self.workspace?,
            origin: point,
            active: false,
            target: None,
        };
        self.drag_source_valid(&drag).then_some(drag)
    }

    /// The dragged window must still be shown, unminimized, in the active preview.
    fn drag_source_valid(&self, drag: &WindowDrag) -> bool {
        self.surface_visible()
            && self.workspace == Some(drag.source)
            && self.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot.windows.iter().any(|window| {
                    window.id == drag.window && window.workspace == drag.source && !window.minimized
                }) && snapshot.overview_layout.as_ref().is_some_and(|layout| {
                    layout.workspace == drag.source
                        && layout.windows.iter().any(|window| window.id == drag.window)
                })
            })
    }

    /// A workspace card other than the source, from the strip or a side card.
    pub(super) fn drop_target_at(&self, point: [f32; 2]) -> Option<WorkspaceId> {
        let drag = self.window_drag?;
        let snapshot = self.snapshot.as_ref()?;
        let strip = self.pane_cards.iter().find_map(|(card, ws, viewport)| {
            let visible = self
                .scene
                .bounds(*card)?
                .intersection(self.scene.bounds(*viewport)?)?;
            contains(visible, point).then_some(*ws)
        });
        let side = || {
            self.panes
                .iter()
                .filter(|pane| Some(pane.workspace) != self.workspace)
                .find_map(|pane| {
                    contains(self.scene.bounds(pane.card)?, point).then_some(pane.workspace)
                })
        };
        strip.or_else(side).filter(|ws| {
            *ws != drag.source && snapshot.workspaces.iter().any(|w| w.workspace == *ws)
        })
    }

    pub(super) fn cancel_window_drag(&mut self) {
        if self.window_drag.take().is_some_and(|drag| drag.active) {
            self.dirty = true;
        }
    }

    /// Drop a drag whose window or source changed in a newer snapshot.
    pub(super) fn revalidate_window_drag(&mut self) {
        if let Some(drag) = self.window_drag
            && !self.drag_source_valid(&drag)
        {
            self.cancel_window_drag();
        }
    }

    /// Returns true when the drag consumed the event.
    pub(super) fn window_drag_input(&mut self, event: &Input) -> bool {
        match event {
            Input::PointerDown(point) => {
                // The scene still sees the press so a short click keeps its meaning.
                self.window_drag = self.drag_candidate(*point);
                false
            }
            Input::PointerMove(point) => {
                let Some(mut drag) = self.window_drag else {
                    return false;
                };
                if !drag.active {
                    let [dx, dy] = [point[0] - drag.origin[0], point[1] - drag.origin[1]];
                    if dx.hypot(dy) < DRAG_THRESHOLD {
                        return false;
                    }
                    drag.active = true;
                    self.background_pressed = false;
                    // Release the card's press so lifting the button cannot enter it.
                    self.scene.event(Input::Cancel);
                }
                let previous_point = self.pointer.replace(*point);
                drag.target = self.drop_target_at(*point);
                // A layer commit can deliver motion at the same position.
                self.dirty |= previous_point != Some(*point) || self.window_drag != Some(drag);
                self.window_drag = Some(drag);
                true
            }
            Input::PointerUp(point) => {
                let Some(drag) = self.window_drag else {
                    return false;
                };
                if !drag.active {
                    self.window_drag = None;
                    return false;
                }
                self.pointer = Some(*point);
                let destination = self.drop_target_at(*point);
                self.cancel_window_drag();
                if let Some(destination) = destination
                    && self.drag_source_valid(&drag)
                    && !self.pending
                {
                    self.dispatch(DesktopCommand::MoveOverviewWindowToWorkspace {
                        window: drag.window,
                        source: drag.source,
                        destination,
                    });
                }
                true
            }
            Input::Key {
                key: Key::Escape,
                pressed: true,
                ..
            } if self.active_drag().is_some() => {
                self.cancel_window_drag();
                true
            }
            Input::PointerLeave | Input::Cancel | Input::FocusLost => {
                self.cancel_window_drag();
                false
            }
            _ => false,
        }
    }
}
