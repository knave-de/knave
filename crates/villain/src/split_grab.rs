//! Hit testing for compositor-owned master and stack dividers.
use crate::{state::Villain, window_grab::Operation, workspaces::master_split_boundary};
use smithay::backend::input::ButtonState;

impl Villain {
    pub(crate) fn stack_divider_under_pointer(&self) -> Option<Operation> {
        let has_top_layer = self.layer_under_pointer(true).is_some();
        let layout = self.workspace_layout(self.active_workspace);
        let hit =
            self.input_window_at_with_layout(self.pointer_location, self.active_workspace, &layout);
        self.stack_divider_under_pointer_with(has_top_layer, hit.as_ref(), &layout)
    }

    pub(crate) fn stack_divider_under_pointer_with(
        &self,
        has_top_layer: bool,
        hit: Option<&(
            smithay::desktop::Window,
            smithay::utils::Point<i32, smithay::utils::Logical>,
        )>,
        layout: &[crate::workspaces::WindowPlacement],
    ) -> Option<Operation> {
        if !self.can_start_interaction() || has_top_layer {
            return None;
        }
        if let Some((window, origin)) = hit {
            if self.floating_geometry(window).is_some() {
                return None;
            }
            if let Some((surface, _)) = window.surface_under(
                self.pointer_location - origin.to_f64(),
                smithay::desktop::WindowSurfaceType::ALL,
            ) {
                let root =
                    std::iter::successors(Some(surface), smithay::wayland::compositor::get_parent)
                        .last();
                if root != Self::window_surface(window) {
                    return None;
                }
            }
        }
        let context = self.split_context()?;
        let slots = self.tiled_slots_with_layout(layout);
        if slots.len() < 3 {
            return None;
        }
        let weights = self.stack_weights();
        let vertical_stack = context.position.is_horizontal_split();
        for (pair, neighbors) in slots[1..].windows(2).enumerate() {
            let first = neighbors[0].1;
            let second = neighbors[1].1;
            let hit = if vertical_stack {
                let boundary = (first.loc.y + first.size.h + second.loc.y) / 2;
                self.pointer_location.x >= f64::from(first.loc.x)
                    && self.pointer_location.x < f64::from(first.loc.x + first.size.w)
                    && (self.pointer_location.y - f64::from(boundary)).abs() <= 5.0
            } else {
                let boundary = (first.loc.x + first.size.w + second.loc.x) / 2;
                self.pointer_location.y >= f64::from(first.loc.y)
                    && self.pointer_location.y < f64::from(first.loc.y + first.size.h)
                    && (self.pointer_location.x - f64::from(boundary)).abs() <= 5.0
            };
            if hit {
                // Raw slot extents include decorations and gaps.
                let sizes = crate::workspaces::stack_slot_sizes(self, &weights);
                if sizes[pair] + sizes[pair + 1] < 2 {
                    return None;
                }
                return Some(Operation::Stack {
                    context,
                    weights,
                    pair,
                    upper: sizes[pair],
                    lower: sizes[pair + 1],
                });
            }
        }
        None
    }
    pub(crate) fn try_start_split_drag(
        &mut self,
        button: u32,
        state: ButtonState,
        _time: u32,
    ) -> bool {
        if button != 0x110
            || state != ButtonState::Pressed
            || self.pressed_buttons.len() != 1
            || !self.can_start_interaction()
        {
            return false;
        }
        let operation = if let Some(operation) = self.stack_divider_under_pointer() {
            operation
        } else if let Some(context) = self.split_under_pointer() {
            let boundary = master_split_boundary(
                context.area,
                self.master_ratio(self.active_workspace),
                context.position,
            );
            let coord = if context.position.is_horizontal_split() {
                self.pointer_location.x
            } else {
                self.pointer_location.y
            };
            Operation::Master {
                initial: self.master_override(),
                offset: coord - f64::from(boundary),
                context,
            }
        } else {
            return false;
        };
        self.start_compositor_interaction(operation, Some(button));
        true
    }
}
