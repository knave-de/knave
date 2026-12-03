use crate::state::Villain;
use smithay::{
    backend::input::InputTime,
    input::pointer::{PointerHandle, RelativeMotionEvent},
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{Logical, Point},
    wayland::{
        compositor::CompositorHandler,
        pointer_constraints::{
            ConstraintRemove, PointerConstraint, PointerConstraintsHandler, with_pointer_constraint,
        },
    },
};

pub(crate) type SurfaceFocus = (WlSurface, Point<f64, Logical>);

impl Villain {
    pub(crate) fn activate_pointer_constraint(&self, focus: Option<&SurfaceFocus>) {
        let Some((surface, origin)) = focus else {
            return;
        };
        if self.pointer.current_focus().as_ref() != Some(surface)
            || self.screenshot.intercepting_pointer()
        {
            return;
        }
        with_pointer_constraint(surface, &self.pointer, |constraint| {
            if let Some(constraint) = constraint
                && !constraint.is_active()
                && constraint.region().is_none_or(|region| {
                    region.contains((self.pointer_location - *origin).to_i32_floor())
                })
            {
                constraint.activate();
            }
        });
    }

    pub(crate) fn pointer_locked_at(&self, focus: Option<&SurfaceFocus>) -> bool {
        let Some((surface, origin)) = focus else {
            return false;
        };
        if self.pointer.current_focus().as_ref() != Some(surface)
            || self.screenshot.intercepting_pointer()
        {
            return false;
        }
        with_pointer_constraint(surface, &self.pointer, |constraint| {
            let Some(constraint) = constraint.filter(|constraint| constraint.is_active()) else {
                return false;
            };
            if constraint.region().is_some_and(|region| {
                !region.contains((self.pointer_location - *origin).to_i32_floor())
            }) {
                constraint.deactivate();
                return false;
            }
            matches!(*constraint, PointerConstraint::Locked(_))
        })
    }

    pub(crate) fn handle_relative_pointer_motion(&mut self, event: RelativeMotionEvent) {
        let pointer = self.pointer.clone();
        if self.host_focused && !self.screenshot.intercepting_pointer() {
            // Smithay also uses this target to restore focus when a grab ends.
            // A locked pointer skips the absolute update that normally sets it.
            let focus = self.pointer_focus_at(self.pointer_location);
            pointer.relative_motion(self, focus, &event);
        }
        let scale = self.config.output_scale;
        let location =
            self.pointer_location + Point::new(event.delta.x / scale, event.delta.y / scale);
        let location = (
            location.x.clamp(0.0, f64::from(self.output_size.w - 1)),
            location.y.clamp(0.0, f64::from(self.output_size.h - 1)),
        )
            .into();
        if !self.update_pointer_position(location, event.time)
            && !self.screenshot.intercepting_pointer()
        {
            pointer.frame(self);
        }
    }

    pub(crate) fn handle_absolute_pointer_motion(
        &mut self,
        location: Point<f64, Logical>,
        time: InputTime,
    ) {
        self.update_pointer_position(location, time);
    }

    fn update_pointer_position(&mut self, location: Point<f64, Logical>, time: InputTime) -> bool {
        if self.host_focused
            && !self.screenshot.intercepting_pointer()
            && let Some(surface) = self.pointer.current_focus()
        {
            let active = with_pointer_constraint(&surface, &self.pointer, |constraint| {
                constraint.is_some_and(|constraint| constraint.is_active())
            });
            let blocked = active && self.constraint_blocks_position(&surface, location);
            if blocked {
                return false;
            }
        }
        self.pointer_location = location;
        if crate::screenshot::pointer_motion(self) {
            return false;
        }
        self.refresh_pointer_motion(time.millis());
        true
    }
    fn constraint_blocks_position(
        &self,
        surface: &WlSurface,
        location: Point<f64, Logical>,
    ) -> bool {
        let Some((target, origin)) = self.pointer_focus_at(self.pointer_location) else {
            return false;
        };
        if &target != surface {
            return false;
        }
        if self.pointer_locked_at(Some(&(target, origin))) {
            return true;
        }

        // Hit testing reads Smithay's surface state, which the constraint
        // callback holds locked for the constrained surface.
        let candidate = self.pointer_focus_at(location);
        with_pointer_constraint(surface, &self.pointer, |constraint| {
            constraint.is_some_and(|constraint| {
                constraint.is_active()
                    && !candidate.is_some_and(|(target, origin)| {
                        &target == surface
                            && constraint.region().is_none_or(|region| {
                                region.contains((location - origin).to_i32_floor())
                            })
                    })
            })
        })
    }
}

impl PointerConstraintsHandler for Villain {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        if pointer.current_focus().as_ref() == Some(surface) {
            let focus = self.pointer_focus_at(self.pointer_location);
            self.activate_pointer_constraint(focus.as_ref());
        }
    }

    fn remove_constraint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        reason: ConstraintRemove,
    ) {
        // Smithay invokes the leave callback while dispatching pointer focus.
        // Only explicit destruction can reposition the still-focused pointer.
        let ConstraintRemove::Destroyed(constraint @ PointerConstraint::Locked(_)) = reason else {
            return;
        };
        if !constraint.is_active() || self.screenshot.intercepting_pointer() {
            return;
        }
        let PointerConstraint::Locked(lock) = constraint else {
            unreachable!();
        };
        let Some(hint) = lock.cursor_position_hint() else {
            return;
        };
        let Some(client) = surface.client() else {
            return;
        };
        let Some((target, origin)) = self.pointer_focus_at(self.pointer_location) else {
            return;
        };
        if &target != surface || pointer.current_focus().as_ref() != Some(surface) {
            return;
        }
        let scale = self.client_compositor_state(&client).client_scale();
        let local = Point::new(hint.x / scale, hint.y / scale);
        let position = origin + local;
        if self
            .pointer_focus_at(position)
            .is_some_and(|(target, _)| target == *surface)
        {
            self.pointer_location = position;
            self.refresh_pointer(0);
        }
    }
}
