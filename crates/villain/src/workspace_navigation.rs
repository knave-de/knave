//! Shared, bounded target selection for shortcuts and live workspace previews.
use crate::{state::Villain, workspaces::Workspace};

pub(crate) const MAX_WORKSPACES: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Direction {
    Next,
    Previous,
}
impl Direction {
    pub fn incoming_offset(self, width: i32) -> i32 {
        match self {
            Self::Next => width,
            Self::Previous => -width,
        }
    }
}

fn target(
    occupied: &[bool],
    source: usize,
    direction: Direction,
    skip_empty: bool,
) -> Option<usize> {
    let count = occupied.len();
    if source >= count {
        return None;
    }
    match direction {
        Direction::Next => {
            let candidates = source + 1..count;
            candidates
                .clone()
                .find(|index| !skip_empty || occupied[*index])
                // With no occupied workspace ahead, visit the next eligible
                // blank slot before growing the tail.
                .or_else(|| candidates.into_iter().next())
                .or(Some(count))
        }
        Direction::Previous => (0..source)
            .rev()
            .find(|index| !skip_empty || occupied[*index]),
    }
}

impl Villain {
    pub(crate) fn workspace_target(&self, source: usize, direction: Direction) -> Option<usize> {
        if self.configured_output_layout().is_some() {
            return self.configured_workspace_target(source, direction);
        }
        let stride = self.workspace_stride();
        let offset = source % stride;
        let occupied: Vec<_> = if self.synchronized_workspaces() {
            self.workspaces
                .chunks(stride)
                .map(|group| group.iter().any(|workspace| !workspace.is_empty()))
                .collect()
        } else {
            self.workspaces
                .iter()
                .skip(offset)
                .step_by(stride)
                .map(|workspace| !workspace.is_empty())
                .collect()
        };
        target(
            &occupied,
            source / stride,
            direction,
            self.config.workspace.skip_empty,
        )
        .map(|index| index * stride + offset)
        .filter(|index| self.last_workspace_in_group(*index) < MAX_WORKSPACES)
    }
    pub(crate) fn workspace_occupied(&self, index: usize) -> bool {
        self.workspaces
            .get(index)
            .is_some_and(|workspace| !workspace.is_empty())
    }

    pub(crate) fn ensure_workspace_exists(&mut self, index: usize) -> bool {
        if index >= MAX_WORKSPACES {
            return false;
        }
        let Some(count) = self.last_workspace_in_group(index).checked_add(1) else {
            return false;
        };
        if count > MAX_WORKSPACES {
            return false;
        }
        if self
            .workspaces
            .try_reserve(count.saturating_sub(self.workspaces.len()))
            .is_err()
        {
            return false;
        }
        if let Some(layout) = self.output_layout.as_mut()
            && !layout.reserve_workspace(index, self.active_workspace)
        {
            return false;
        }
        if count > self.workspaces.len() {
            self.workspaces.resize_with(count, Workspace::default);
        }
        true
    }

    /// Dynamic slots are a contiguous tail. Keep every fixed slot, every slot
    /// through the highest used one, and space for one more on each output.
    pub(crate) fn trim_dynamic_workspaces(&mut self) {
        let stride = self.workspace_stride();
        let fixed_count = self.config.workspace.predefined as usize * stride;
        let highest_used = self
            .workspaces
            .iter()
            .enumerate()
            .filter(|(_, workspace)| !workspace.is_empty())
            .map(|(index, _)| index)
            .chain(
                self.unmanaged_x11_windows
                    .iter()
                    .map(|window| window.workspace),
            )
            .chain(self.children.iter().map(|(index, _)| *index))
            .chain(self.visible_workspaces())
            .chain(self.workspace_motion.highest_workspace())
            .chain(
                self.gestures
                    .transition
                    .as_ref()
                    .map(|transition| transition.source.max(transition.target)),
            )
            .max();
        if let Some(layout) = self.output_layout.as_mut() {
            layout.trim_assignments(highest_used);
        }
        let retained = self.configured_workspace_count().unwrap_or_else(|| {
            fixed_count
                .saturating_add(stride)
                .max(2)
                .max(self.active_workspace.saturating_add(stride + 1))
                .max(highest_used.map_or(0, |index| index.saturating_add(stride + 1)))
                .min(MAX_WORKSPACES)
        });
        if retained != self.workspaces.len() {
            self.desktop_state_dirty = true;
        }
        if retained < self.workspaces.len() {
            self.workspaces.truncate(retained);
            if !self.outputs_mirrored()
                && let Some(outputs) = self.output_layout.as_mut()
            {
                outputs.trim_history(retained);
            }
            if self.last_workspace.is_some_and(|index| index >= retained) {
                self.last_workspace = None;
            }
        } else if retained > self.workspaces.len() {
            self.workspaces.resize_with(retained, Workspace::default);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sparse_slots_skip_without_wrapping_and_keep_a_dynamic_tail() {
        let occupied = [
            true, false, false, true, false, false, true, false, false, false,
        ];
        for (source, next, previous) in [(0, 3, None), (3, 6, Some(0)), (6, 7, Some(3))] {
            assert_eq!(target(&occupied, source, Direction::Next, true), Some(next));
            assert_eq!(
                target(&occupied, source, Direction::Previous, true),
                previous
            );
        }
        assert_eq!(target(&occupied, 1, Direction::Next, true), Some(3));
        assert_eq!(target(&occupied, 1, Direction::Previous, true), Some(0));
        assert_eq!(target(&occupied, 9, Direction::Next, true), Some(10));
    }
    #[test]
    fn disabled_policy_visits_empty_slots_and_grows_at_the_end() {
        assert_eq!(target(&[false; 10], 0, Direction::Next, false), Some(1));
        assert_eq!(target(&[false; 10], 0, Direction::Previous, false), None);
        assert_eq!(target(&[true; 10], 9, Direction::Next, true), Some(10));
    }
    #[test]
    fn nowhere_else_to_go_is_a_no_op() {
        for direction in [Direction::Next, Direction::Previous] {
            assert_eq!(
                target(&[false; 10], 0, direction, true),
                if direction == Direction::Next {
                    Some(1)
                } else {
                    None
                }
            );
            assert_eq!(
                target(&[true, false, false], 0, direction, true),
                if direction == Direction::Next {
                    Some(1)
                } else {
                    None
                }
            );
            assert_eq!(
                target(&[true, false, false], 2, direction, true),
                if direction == Direction::Next {
                    Some(3)
                } else {
                    Some(0)
                }
            );
            assert_eq!(
                target(&[true], 0, direction, false),
                if direction == Direction::Next {
                    Some(1)
                } else {
                    None
                }
            );
            assert_eq!(target(&[], 0, direction, true), None);
            assert_eq!(target(&[true], 9, direction, true), None);
        }
    }
    #[test]
    fn slide_side_depends_on_travel_not_workspace_number() {
        assert_eq!(Direction::Next.incoming_offset(1280), 1280);
        assert_eq!(Direction::Previous.incoming_offset(1280), -1280);
    }
}
