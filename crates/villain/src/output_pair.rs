//! Output and workspace routing for two side-by-side outputs: the private
//! two-output Winit test mode and the first two connected DRM connectors.

use smithay::{
    output::Output,
    utils::{Logical, Point, Rectangle, Size},
};

use crate::state::Villain;

pub(crate) struct OutputPair {
    pub primary: Output,
    pub secondary: Output,
    workspaces: [usize; 2],
}

impl OutputPair {
    pub fn new(primary: Output, secondary: Output) -> Self {
        Self {
            primary,
            secondary,
            workspaces: [0, 1],
        }
    }

    pub fn workspaces(&self) -> [usize; 2] {
        self.workspaces
    }

    fn workspace_for_output(&self, output: &Output) -> Option<usize> {
        if *output == self.primary {
            Some(self.workspaces[0])
        } else if *output == self.secondary {
            Some(self.workspaces[1])
        } else {
            None
        }
    }

    pub fn select(&mut self, source: usize, target: usize) {
        if !self.workspaces.contains(&target)
            && let Some(workspace) = self.workspaces.iter_mut().find(|slot| **slot == source)
        {
            *workspace = target;
        }
    }
}

impl Villain {
    pub(crate) fn visible_workspaces(&self) -> impl Iterator<Item = usize> + Clone + use<> {
        let (first, second) = match &self.output_pair {
            Some(outputs) => (outputs.workspaces[0], Some(outputs.workspaces[1])),
            None => (self.active_workspace, None),
        };
        std::iter::once(first).chain(second)
    }

    pub(crate) fn workspace_on_output(&self, output: &Output) -> usize {
        self.output_pair
            .as_ref()
            .and_then(|outputs| outputs.workspace_for_output(output))
            .unwrap_or(self.active_workspace)
    }

    /// Workspace displayed on the next or previous enabled output relative to
    /// the active output, wrapping across outputs.
    pub(crate) fn adjacent_monitor_workspace(&self, next: bool) -> Option<usize> {
        let outputs = self.output_pair.as_ref()?;
        let enabled: Vec<_> = [
            (&outputs.primary, outputs.workspaces[0]),
            (&outputs.secondary, outputs.workspaces[1]),
        ]
        .into_iter()
        .filter(|(output, _)| !self.is_output_disabled_by_lid(output))
        .map(|(_, workspace)| workspace)
        .collect();
        if enabled.len() < 2 {
            return None;
        }
        let current = enabled
            .iter()
            .position(|workspace| *workspace == self.active_workspace)?;
        let step = if next { 1 } else { enabled.len() - 1 };
        Some(enabled[(current + step) % enabled.len()])
    }

    fn transition_output_for_workspace(&self, workspace: usize) -> Option<&Output> {
        if let Some(transition) = self.gestures.transition.as_ref()
            && (transition.source == workspace || transition.target == workspace)
        {
            return transition.output.as_ref();
        }
        if self.workspace_motion.visible(workspace) {
            return self.workspace_motion.output();
        }
        None
    }

    pub(crate) fn output_for_workspace(&self, workspace: usize) -> Option<&Output> {
        if let Some(outputs) = &self.output_pair {
            if workspace == outputs.workspaces[0] {
                return Some(&outputs.primary);
            }
            if workspace == outputs.workspaces[1] {
                return Some(&outputs.secondary);
            }
            if let Some(output) = self.transition_output_for_workspace(workspace) {
                return Some(output);
            }
            // Hidden workspaces use primary geometry for their previews.
            return Some(&outputs.primary);
        }
        self.space.outputs().next()
    }

    pub(crate) fn output_animating(&self, output: &Output) -> bool {
        self.workspace_motion.matches_output(output)
            || self.gestures.transition.as_ref().is_some_and(|transition| {
                transition.settling() && transition.matches_output(output)
            })
    }

    pub(crate) fn workspace_output_geometry(&self, workspace: usize) -> Rectangle<i32, Logical> {
        if self.output_pair.is_some()
            && let Some(geometry) = self
                .output_for_workspace(workspace)
                .and_then(|output| self.space.output_geometry(output))
        {
            return geometry;
        }
        Rectangle::from_size(self.output_size)
    }

    pub(crate) fn workspace_at(&self, location: Point<f64, Logical>) -> Option<usize> {
        let outputs = self.output_pair.as_ref()?;
        [&outputs.primary, &outputs.secondary]
            .into_iter()
            .find(|output| {
                self.space
                    .output_geometry(output)
                    .is_some_and(|geometry| geometry.to_f64().contains(location))
            })
            .and_then(|output| outputs.workspace_for_output(output))
    }

    /// Bounding box of the output layout, used to map absolute pointer devices.
    pub(crate) fn pointer_layout_size(&self) -> Size<i32, Logical> {
        let Some(outputs) = &self.output_pair else {
            return self.output_size;
        };
        [&outputs.primary, &outputs.secondary]
            .into_iter()
            .filter_map(|output| self.space.output_geometry(output))
            .reduce(|bounds, geometry| bounds.merge(geometry))
            .map_or(self.output_size, |bounds| bounds.size)
    }

    pub(crate) fn virtual_pointer_position(
        &self,
        output: Option<&Output>,
        x: f64,
        y: f64,
    ) -> Point<f64, Logical> {
        if let Some(area) = output.and_then(|o| self.space.output_geometry(o)) {
            return map_absolute(area, x, y);
        }
        let layout = Rectangle::from_size(self.pointer_layout_size());
        self.clamp_to_outputs(map_absolute(layout, x, y))
    }

    /// Keep the pointer on an output; outputs of different heights leave
    /// uncovered layout space that must not trap the cursor.
    pub(crate) fn clamp_to_outputs(&self, location: Point<f64, Logical>) -> Point<f64, Logical> {
        let single = Rectangle::from_size(self.output_size);
        let clamped = match &self.output_pair {
            Some(outputs) => clamp_to_nearest(
                location,
                [&outputs.primary, &outputs.secondary]
                    .into_iter()
                    .filter(|output| !self.is_output_disabled_by_lid(output))
                    .filter_map(|output| self.space.output_geometry(output)),
            ),
            None => None,
        };
        clamped.unwrap_or_else(|| clamp_into(location, single))
    }

    pub(crate) fn focus_output_at(&mut self, location: Point<f64, Logical>) {
        if self.output_pair.is_none()
            || !self.host_focused
            || self.keyboard.is_grabbed()
            || self.exclusive_layer_focus().is_some()
        {
            return;
        }
        if let Some(workspace) = self.workspace_at(location)
            && workspace != self.active_workspace
        {
            self.switch_workspace_immediate(workspace);
        }
    }

    pub(crate) fn focus_output_at_pointer(&mut self) {
        if self.pointer.is_grabbed() {
            return;
        }
        self.focus_output_at(self.pointer_location);
    }

    pub(crate) fn focus_monitor(&mut self, next: bool) {
        let Some(target) = self.adjacent_monitor_workspace(next) else {
            return;
        };
        self.switch_workspace_immediate(target);
        if let Some(location) = self.monitor_cursor_target(target) {
            self.pointer_location = self.clamp_to_outputs(location);
            self.refresh_pointer_surface(0);
            self.request_repaint();
        }
    }

    /// Cursor destination after focusing `workspace` on another output:
    /// the focused window's center if visible, otherwise the output's center.
    fn monitor_cursor_target(&self, workspace: usize) -> Option<Point<f64, Logical>> {
        let output = self.output_for_workspace(workspace)?;
        let area = self.space.output_geometry(output)?;
        if area.size.w <= 0 || area.size.h <= 0 {
            return None;
        }
        let target = self
            .focused_window()
            .and_then(|focused| {
                self.workspace_layout(workspace)
                    .into_iter()
                    .find(|(window, _, _, _, _, visible)| *visible && *window == focused)
                    .map(|(_, rect, ..)| {
                        Point::from((
                            f64::from(rect.loc.x) + f64::from(rect.size.w) / 2.0,
                            f64::from(rect.loc.y) + f64::from(rect.size.h) / 2.0,
                        ))
                    })
            })
            .unwrap_or_else(|| {
                Point::from((
                    f64::from(area.loc.x) + f64::from(area.size.w) / 2.0,
                    f64::from(area.loc.y) + f64::from(area.size.h) / 2.0,
                ))
            });
        Some(clamp_into(target, area))
    }
}

fn map_absolute(area: Rectangle<i32, Logical>, x: f64, y: f64) -> Point<f64, Logical> {
    // The inclusive protocol endpoint must not spill onto the adjacent output.
    let location =
        area.loc.to_f64() + Point::new(x * f64::from(area.size.w), y * f64::from(area.size.h));
    clamp_into(location, area)
}

fn clamp_into(location: Point<f64, Logical>, area: Rectangle<i32, Logical>) -> Point<f64, Logical> {
    let max = area.loc + area.size;
    (
        location.x.clamp(
            f64::from(area.loc.x),
            f64::from(max.x - 1).max(f64::from(area.loc.x)),
        ),
        location.y.clamp(
            f64::from(area.loc.y),
            f64::from(max.y - 1).max(f64::from(area.loc.y)),
        ),
    )
        .into()
}

/// The closest point to `location` inside any non-empty area.
fn clamp_to_nearest(
    location: Point<f64, Logical>,
    areas: impl Iterator<Item = Rectangle<i32, Logical>>,
) -> Option<Point<f64, Logical>> {
    let distance = |point: &Point<f64, Logical>| {
        (point.x - location.x).powi(2) + (point.y - location.y).powi(2)
    };
    areas
        .filter(|area| area.size.w > 0 && area.size.h > 0)
        .map(|area| clamp_into(location, area))
        .min_by(|a, b| distance(a).total_cmp(&distance(b)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::{
        output::{PhysicalProperties, Subpixel},
        reexports::{calloop::EventLoop, wayland_server::Display},
    };

    fn output(name: &str) -> Output {
        Output::new(
            name.into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "test".into(),
                model: "test".into(),
                serial_number: String::new(),
            },
        )
    }

    fn displayed(state: &Villain) -> Vec<(u32, String)> {
        state
            .workspace_info()
            .into_iter()
            .filter_map(|info| Some((info.workspace.0, info.output?)))
            .collect()
    }

    #[test]
    fn virtual_pointer_respects_output_origins_and_inclusive_edges() {
        let left = Rectangle::from_size((1280, 800).into());
        let right = Rectangle::new((1280, 0).into(), (960, 600).into());
        assert_eq!(map_absolute(left, 1., 1.), (1279., 799.).into());
        assert_eq!(map_absolute(right, 0., 0.), (1280., 0.).into());
        assert_eq!(map_absolute(right, 0.5, 0.5), (1760., 300.).into());
        assert_eq!(map_absolute(right, 1., 1.), (2239., 599.).into());
        assert_eq!(
            map_absolute(left.merge(right), 0.75, 0.5),
            (1680., 400.).into()
        );
    }

    #[test]
    fn pointer_clamps_to_nearest_output() {
        // A 1920x1080 left output beside a shorter 1280x720 right output.
        let areas = || {
            [
                Rectangle::<i32, Logical>::new((0, 0).into(), (1920, 1080).into()),
                Rectangle::new((1920, 0).into(), (1280, 720).into()),
            ]
            .into_iter()
        };
        let clamp = |x: f64, y: f64| {
            let point = clamp_to_nearest((x, y).into(), areas()).unwrap();
            (point.x, point.y)
        };
        assert_eq!(clamp(2500.0, 300.0), (2500.0, 300.0));
        // Crossing right into the uncovered area under the shorter output.
        assert_eq!(clamp(2000.0, 900.0), (1919.0, 900.0));
        assert_eq!(clamp(2600.0, 1000.0), (2600.0, 719.0));
        assert_eq!(clamp(-5.0, -5.0), (0.0, 0.0));
        assert_eq!(clamp(4000.0, 100.0), (3199.0, 100.0));
        assert!(clamp_to_nearest((0.0, 0.0).into(), std::iter::empty()).is_none());
    }

    #[test]
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn snapshot_names_the_output_displaying_each_workspace() {
        let mut event_loop = EventLoop::try_new().unwrap();
        let mut state = Villain::new(
            &mut event_loop,
            Display::new().unwrap(),
            crate::config::RuntimeConfig::load().unwrap(),
        );
        state.output_pair = Some(OutputPair::new(output("left"), output("right")));
        let expected = |pairs: &[(u32, &str)]| -> Vec<(u32, String)> {
            pairs
                .iter()
                .map(|(id, name)| (*id, (*name).into()))
                .collect()
        };
        assert_eq!(displayed(&state), expected(&[(1, "left"), (2, "right")]));

        // Focus moves between outputs without changing what each displays.
        state.switch_workspace_immediate(1);
        assert_eq!(displayed(&state), expected(&[(1, "left"), (2, "right")]));
        state.switch_workspace_immediate(0);
        state
            .dispatch(crate::dispatch::Dispatch::SetOverviewVisible(true))
            .unwrap();
        let info = state.workspace_info();
        assert!(info[0].active && !info[1].active);
        assert_eq!(displayed(&state), expected(&[(1, "left"), (2, "right")]));
        state
            .dispatch(crate::dispatch::Dispatch::SetOverviewVisible(false))
            .unwrap();

        // Selecting a hidden workspace replaces only the focused output's workspace.
        state.switch_workspace_immediate(2);
        assert_eq!(displayed(&state), expected(&[(2, "right"), (3, "left")]));
        assert!(state.workspace_info()[2].active);
    }
}
