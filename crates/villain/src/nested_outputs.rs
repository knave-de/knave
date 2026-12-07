//! Output and workspace routing for the private two-output Winit test mode.

use smithay::{
    output::Output,
    utils::{Logical, Point, Rectangle},
};

use crate::state::Villain;

pub(crate) struct NestedOutputs {
    pub primary: Output,
    pub secondary: Output,
    workspaces: [usize; 2],
}

impl NestedOutputs {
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
    pub(crate) fn visible_workspaces(&self) -> impl Iterator<Item = usize> + use<> {
        let (first, second) = match &self.nested_outputs {
            Some(outputs) => (outputs.workspaces[0], Some(outputs.workspaces[1])),
            None => (self.active_workspace, None),
        };
        std::iter::once(first).chain(second)
    }

    pub(crate) fn workspace_on_output(&self, output: &Output) -> usize {
        self.nested_outputs
            .as_ref()
            .and_then(|outputs| outputs.workspace_for_output(output))
            .unwrap_or(self.active_workspace)
    }

    pub(crate) fn output_for_workspace(&self, workspace: usize) -> Option<&Output> {
        if let Some(outputs) = &self.nested_outputs {
            // Hidden workspaces use primary geometry for their previews.
            return Some(if workspace == outputs.workspaces[1] {
                &outputs.secondary
            } else {
                &outputs.primary
            });
        }
        self.space.outputs().next()
    }

    pub(crate) fn workspace_output_geometry(&self, workspace: usize) -> Rectangle<i32, Logical> {
        if self.nested_outputs.is_some()
            && let Some(geometry) = self
                .output_for_workspace(workspace)
                .and_then(|output| self.space.output_geometry(output))
        {
            return geometry;
        }
        Rectangle::from_size(self.output_size)
    }

    pub(crate) fn workspace_at(&self, location: Point<f64, Logical>) -> Option<usize> {
        let outputs = self.nested_outputs.as_ref()?;
        [&outputs.primary, &outputs.secondary]
            .into_iter()
            .find(|output| {
                self.space
                    .output_geometry(output)
                    .is_some_and(|geometry| geometry.to_f64().contains(location))
            })
            .and_then(|output| outputs.workspace_for_output(output))
    }

    pub(crate) fn focus_output_at_pointer(&mut self) {
        if self.nested_outputs.is_none()
            || !self.host_focused
            || self.pointer.is_grabbed()
            || self.keyboard.is_grabbed()
            || self.exclusive_layer_focus().is_some()
        {
            return;
        }
        if let Some(workspace) = self.workspace_at(self.pointer_location)
            && workspace != self.active_workspace
        {
            self.switch_workspace_immediate(workspace);
        }
    }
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
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn snapshot_names_the_output_displaying_each_workspace() {
        let mut event_loop = EventLoop::try_new().unwrap();
        let mut state = Villain::new(
            &mut event_loop,
            Display::new().unwrap(),
            crate::config::RuntimeConfig::load().unwrap(),
        );
        state.nested_outputs = Some(NestedOutputs::new(output("left"), output("right")));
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
