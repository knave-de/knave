//! Output and workspace routing for the extended and mirrored layouts.

use std::sync::Arc;

use smithay::{
    output::Output,
    utils::{Logical, Point, Rectangle, Size},
};

use crate::state::Villain;

pub(crate) struct OutputLayout {
    outputs: Vec<Output>,
    workspaces: Arc<[usize]>,
    previous: Vec<Option<usize>>,
    mirror: bool,
    mode: knave_config::WorkspaceMode,
    assignments: Vec<Option<usize>>,
    permanent_count: usize,
    dynamic: Vec<bool>,
}

impl OutputLayout {
    #[cfg(test)]
    pub fn new(primary: Output, secondary: Output) -> Self {
        Self::from_outputs(vec![primary, secondary])
    }

    pub fn from_outputs(outputs: Vec<Output>) -> Self {
        assert!(!outputs.is_empty());
        let count = outputs.len();
        Self {
            outputs,
            workspaces: (0..count).collect(),
            previous: vec![None; count],
            mirror: false,
            mode: knave_config::WorkspaceMode::Independent,
            assignments: Vec::new(),
            permanent_count: 0,
            dynamic: Vec::new(),
        }
    }

    pub fn with_workspace_config(
        mut self,
        config: &crate::config::RuntimeConfig,
    ) -> Result<Self, std::io::Error> {
        self.mode = config.workspace.mode;
        if !self.synchronized() {
            let policies: Vec<_> = self
                .outputs
                .iter()
                .map(|output| {
                    let name = output.name();
                    config
                        .output
                        .display
                        .iter()
                        .rev()
                        .filter(|rule| crate::input_devices::matches(&rule.name, &name))
                        .find_map(|rule| rule.workspaces.clone())
                })
                .collect();
            if !self.globally_unique() && policies.iter().all(Option::is_none) {
                return Ok(self);
            }
            let policies: Vec<_> = policies
                .into_iter()
                .map(|policy| {
                    policy.unwrap_or(knave_config::MonitorWorkspaceConfig {
                        count: config.workspace.predefined,
                        dynamic: true,
                        ids: Vec::new(),
                    })
                })
                .collect();
            let total: usize = policies.iter().map(|p| p.count as usize).sum();
            if total > crate::workspace_navigation::MAX_WORKSPACES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "configured monitors exceed the workspace limit",
                ));
            }
            self.dynamic = policies.iter().map(|policy| policy.dynamic).collect();
            let capacity = total.max(
                policies
                    .iter()
                    .flat_map(|policy| policy.ids.iter().copied())
                    .max()
                    .unwrap_or(0) as usize,
            );
            self.assignments.resize(capacity, None);
            for (owner, policy) in policies.iter().enumerate() {
                for id in &policy.ids {
                    if self.assignments[*id as usize - 1].replace(owner).is_some() {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            format!("workspace ID {id} is assigned more than once"),
                        ));
                    }
                }
            }
            let free_slots = self.assignments.iter_mut().filter(|slot| slot.is_none());
            let missing: Vec<_> = policies
                .iter()
                .map(|p| p.count as usize - p.ids.len())
                .collect();
            let owners = (0..missing.iter().copied().max().unwrap_or(0)).flat_map(|slot| {
                missing
                    .iter()
                    .enumerate()
                    .filter_map(move |(owner, count)| (slot < *count).then_some(owner))
            });
            for (slot, owner) in free_slots.zip(owners) {
                *slot = Some(owner);
            }
            self.permanent_count = self.assignments.len();
            for (owner, workspace) in Arc::make_mut(&mut self.workspaces).iter_mut().enumerate() {
                *workspace = self
                    .assignments
                    .iter()
                    .position(|assignment| *assignment == Some(owner))
                    .expect("each monitor has a validated nonzero count");
            }
        }
        Ok(self)
    }

    fn globally_unique(&self) -> bool {
        self.mode == knave_config::WorkspaceMode::GloballyUnique
    }

    fn has_assignments(&self) -> bool {
        !self.assignments.is_empty()
    }

    fn owner_index(&self, workspace: usize) -> usize {
        self.assignments
            .get(workspace)
            .copied()
            .flatten()
            .unwrap_or(workspace % self.outputs.len())
    }

    pub(crate) fn reserve_workspace(&mut self, workspace: usize, focused: usize) -> bool {
        if self.mirror || !self.has_assignments() {
            return true;
        }
        if let Some(assignment) = self.assignments.get(workspace) {
            return assignment.is_some();
        }
        let owner = self.owner_index(focused);
        if workspace == self.assignments.len() && self.dynamic[owner] {
            self.assignments.push(Some(owner));
            true
        } else {
            false
        }
    }

    pub(crate) fn trim_assignments(&mut self, highest_used: Option<usize>) {
        if !self.mirror && self.has_assignments() {
            // Only retire a suffix so the IDs of other workspaces never change.
            let retained = self
                .permanent_count
                .max(highest_used.map_or(0, |index| index + 2));
            self.assignments.truncate(retained);
        }
    }

    fn restore_workspace_assignment(&mut self, workspace: usize) {
        if self.mirror || !self.has_assignments() {
            return;
        }
        if workspace >= self.assignments.len() {
            self.assignments.resize(workspace + 1, None);
        }
        let owner = self.owner_index(workspace);
        self.assignments[workspace].get_or_insert(owner);
    }

    pub fn initial_workspace(&self) -> usize {
        self.workspaces[0]
    }

    fn synchronized(&self) -> bool {
        self.mode == knave_config::WorkspaceMode::Synchronized
    }

    pub fn primary(&self) -> &Output {
        &self.outputs[0]
    }

    pub fn outputs(&self) -> &[Output] {
        &self.outputs
    }

    pub fn displayed(&self) -> impl Iterator<Item = (&Output, usize)> + Clone {
        self.outputs.iter().zip(self.workspaces.iter().copied())
    }

    pub fn is_mirrored(&self) -> bool {
        self.mirror
    }

    pub fn set_mirror(&mut self, mirror: bool, active_workspace: usize) {
        self.mirror = mirror;
        self.previous.fill(None);
        if !mirror {
            self.restore_workspace_assignment(active_workspace);
            self.select(active_workspace);
            self.previous.fill(None);
        }
    }

    fn workspace_for_output(&self, output: &Output) -> Option<usize> {
        self.displayed()
            .find_map(|(candidate, workspace)| (candidate == output).then_some(workspace))
    }

    pub fn trim_history(&mut self, retained: usize) {
        for previous in &mut self.previous {
            if previous.is_some_and(|index| index >= retained) {
                *previous = None;
            }
        }
    }

    pub fn select(&mut self, target: usize) {
        let count = self.outputs.len();
        let owner = self.owner_index(target);
        let synchronized = self.synchronized();
        let workspaces = Arc::make_mut(&mut self.workspaces);
        if synchronized {
            let first = target / count * count;
            for (offset, workspace) in workspaces.iter_mut().enumerate() {
                let index = first + offset;
                if *workspace != index {
                    self.previous[offset] = Some(*workspace);
                    *workspace = index;
                }
            }
        } else {
            let workspace = &mut workspaces[owner];
            if *workspace != target {
                self.previous[owner] = Some(*workspace);
                *workspace = target;
            }
        }
    }

    // Interleave IDs so windows keep their IDs when entering or leaving mirror mode.
    fn owner(&self, workspace: usize) -> &Output {
        &self.outputs[self.owner_index(workspace)]
    }
}

/// Aspect-preserving rectangle centered inside `target` for mirroring a
/// `source`-sized output without stretching or cropping.
pub(crate) fn mirror_fit(
    source: Size<i32, Logical>,
    target: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    if source.w <= 0 || source.h <= 0 || target.size.w <= 0 || target.size.h <= 0 {
        return target;
    }
    let target_wider = i64::from(target.size.w) * i64::from(source.h)
        > i64::from(target.size.h) * i64::from(source.w);
    let (w, h) = if target_wider {
        let w =
            (i64::from(target.size.h) * i64::from(source.w) / i64::from(source.h)).max(1) as i32;
        (w, target.size.h)
    } else {
        let h =
            (i64::from(target.size.w) * i64::from(source.h) / i64::from(source.w)).max(1) as i32;
        (target.size.w, h)
    };
    Rectangle::new(
        (
            target.loc.x + (target.size.w - w) / 2,
            target.loc.y + (target.size.h - h) / 2,
        )
            .into(),
        (w, h).into(),
    )
}

impl Villain {
    pub(crate) fn workspace_owner(&self, workspace: usize) -> Option<&Output> {
        self.output_layout
            .as_ref()
            .filter(|outputs| !outputs.is_mirrored())
            .map(|outputs| outputs.owner(workspace))
    }

    pub(crate) fn last_workspace_on_focused_output(&self) -> Option<usize> {
        if let Some(outputs) = self
            .output_layout
            .as_ref()
            .filter(|outputs| !outputs.is_mirrored())
        {
            outputs.previous[outputs.owner_index(self.active_workspace)]
                .filter(|index| *index < self.workspaces.len())
        } else {
            self.last_workspace
        }
    }

    pub(crate) fn outputs_mirrored(&self) -> bool {
        self.output_layout
            .as_ref()
            .is_some_and(OutputLayout::is_mirrored)
    }

    pub(crate) fn outputs_extended(&self) -> bool {
        self.output_layout
            .as_ref()
            .is_some_and(|outputs| !outputs.is_mirrored())
    }

    pub(crate) fn apply_output_mirror(&mut self, mirror: bool) {
        let Some(outputs) = self.output_layout.as_mut() else {
            return;
        };
        if outputs.is_mirrored() == mirror {
            return;
        }
        let primary = outputs.primary().clone();
        let active = self.active_workspace;
        if self.overview_visible {
            self.set_overview_visible(false);
        }
        self.last_workspace = None;
        let used = self.used_workspaces();
        if let Some(outputs) = self.output_layout.as_mut() {
            outputs.set_mirror(mirror, active);
            for index in used {
                outputs.restore_workspace_assignment(index);
            }
        }
        if mirror {
            if self
                .overview_output()
                .is_some_and(|output| *output != primary)
            {
                self.place_overview_on_output(primary.clone());
            }
            if let Some(geometry) = self.space.output_geometry(&primary) {
                self.pointer_location = clamp_into(self.pointer_location, geometry);
            }
        }
        if let Some(winit) = self.winit.as_mut() {
            winit.clear_mirror_cache();
        }
        if let Some(tty) = self.tty.as_mut() {
            tty.clear_mirror_cache();
        }
        self.trim_dynamic_workspaces();
        self.relayout_active_workspace();
        self.request_repaint();
    }

    /// Names of the outputs Shell draws on, primary first.
    pub(crate) fn desktop_outputs(&self) -> Vec<String> {
        match &self.output_layout {
            Some(layout) if layout.mirror => vec![layout.primary().name()],
            Some(layout) => layout.outputs().iter().map(Output::name).collect(),
            None => self.space.outputs().map(Output::name).collect(),
        }
    }

    fn used_workspaces(&self) -> Vec<usize> {
        self.workspaces
            .iter()
            .enumerate()
            .filter_map(|(index, workspace)| (!workspace.is_empty()).then_some(index))
            .chain(self.children.iter().map(|(index, _)| *index))
            .chain(
                self.unmanaged_x11_windows
                    .iter()
                    .map(|window| window.workspace),
            )
            .collect()
    }

    /// Follow displays being plugged in or removed. `outputs` is the new
    /// layout order and is never empty. Workspaces keep their IDs, so windows
    /// return to a monitor that comes back.
    pub(crate) fn replace_outputs(
        &mut self,
        outputs: &[Output],
        added: &[Output],
        removed: &[Output],
    ) {
        let Some(primary) = outputs.first() else {
            return;
        };
        let had_external = self.has_external_output();
        self.cancel_swipe(0);
        self.cancel_workspace_motion();
        self.cancel_touch();
        self.cancel_tablet_tools();
        self.release_pointer_buttons();
        crate::screenshot::cancel(self, false);
        if self.overview_visible {
            self.set_overview_visible(false);
        }
        self.overview_motion.clear();
        self.overview_panes.clear();
        self.pending_overview_panes = None;

        self.evacuate_layers(removed, primary);
        for output in removed {
            output.leave_all();
            self.space.unmap_output(output);
        }
        let placed = self.tty.as_mut().and_then(|tty| {
            tty.set_layout(
                self.config.output_scale,
                &self.config.output,
                &mut self.space,
            )
        });
        if placed.is_none() && outputs.len() == 1 {
            // Only a disconnected placeholder is left, or there is no DRM device.
            primary.change_current_state(None, None, None, Some((0, 0).into()));
            self.space.map_output(primary, (0, 0));
        }
        if let Some(size) = placed.or_else(|| {
            self.space
                .output_geometry(primary)
                .map(|geometry| geometry.size)
        }) {
            self.output_size = size;
        }

        self.output_layout = (outputs.len() > 1).then(|| self.rebuilt_output_layout(outputs));
        self.last_workspace = None;
        self.session_lock.outputs_changed(added, removed);
        self.ipc_server.poll_lock_waiters();
        self.lid_outputs_changed(had_external);
        self.pointer_location = self.clamp_to_outputs(self.pointer_location);
        self.trim_dynamic_workspaces();
        self.relayout_active_workspace();
        self.fit_lock_surfaces();
        self.publish_output_scale();
        crate::output_management::notify_changed(self);
        self.request_repaint();
    }

    fn rebuilt_output_layout(&self, outputs: &[Output]) -> OutputLayout {
        let mut layout = OutputLayout::from_outputs(outputs.to_vec())
            .with_workspace_config(&self.config)
            .unwrap_or_else(|error| {
                // Startup rejects this, but a running session must keep going.
                tracing::warn!(%error, "ignoring workspace rules for the connected displays");
                OutputLayout::from_outputs(outputs.to_vec())
            });
        for index in self.used_workspaces() {
            layout.restore_workspace_assignment(index);
        }
        if let Some(previous) = self.output_layout.as_ref().filter(|old| !old.mirror) {
            for (output, workspace) in previous.displayed() {
                if layout.owner(workspace) == output {
                    layout.select(workspace);
                }
            }
        }
        layout.set_mirror(self.config.output.mirror, self.active_workspace);
        layout
    }

    pub(crate) fn synchronized_workspaces(&self) -> bool {
        self.output_layout
            .as_ref()
            .is_some_and(|layout| !layout.is_mirrored() && layout.synchronized())
    }

    pub(crate) fn last_workspace_in_group(&self, workspace: usize) -> usize {
        let stride = self.workspace_stride();
        if self.synchronized_workspaces() {
            workspace / stride * stride + stride - 1
        } else {
            workspace
        }
    }

    pub(crate) fn configured_output_layout(&self) -> Option<&OutputLayout> {
        self.output_layout
            .as_ref()
            .filter(|layout| !layout.mirror && layout.has_assignments())
    }

    pub(crate) fn workspace_number(&self, index: usize) -> u32 {
        if let Some(layout) = self.configured_output_layout() {
            if layout.globally_unique() {
                return (index + 1) as u32;
            }
            let owner = Some(layout.owner_index(index));
            return layout.assignments[..=index]
                .iter()
                .filter(|assignment| **assignment == owner)
                .count() as u32;
        }
        (index / self.workspace_stride() + 1) as u32
    }

    pub(crate) fn numbered_workspace_id(&self, number: usize) -> Option<usize> {
        let slot = number.checked_sub(1)?;
        if let Some(layout) = self.configured_output_layout() {
            if layout.globally_unique() {
                return Some(number);
            }
            let owner = Some(layout.owner_index(self.active_workspace));
            return layout
                .assignments
                .iter()
                .enumerate()
                .filter_map(|(index, assignment)| (*assignment == owner).then_some(index + 1))
                .nth(slot);
        }
        let stride = self.workspace_stride();
        slot.checked_mul(stride)?
            .checked_add(self.active_workspace % stride + 1)
    }

    pub(crate) fn workspace_is_assigned(&self, index: usize) -> bool {
        self.configured_output_layout()
            .is_none_or(|layout| layout.assignments.get(index).is_some_and(Option::is_some))
    }

    pub(crate) fn configured_workspace_count(&self) -> Option<usize> {
        self.configured_output_layout()
            .map(|layout| layout.assignments.len())
    }

    pub(crate) fn configured_workspace_target(
        &self,
        source: usize,
        direction: crate::workspace_navigation::Direction,
    ) -> Option<usize> {
        use crate::workspace_navigation::{Direction, MAX_WORKSPACES};
        let layout = self.configured_output_layout()?;
        let owner = layout.owner_index(source);
        let candidates = layout
            .assignments
            .iter()
            .enumerate()
            .filter_map(|(index, assignment)| (*assignment == Some(owner)).then_some(index));
        let preferred = |index| !self.config.workspace.skip_empty || self.workspace_occupied(index);
        match direction {
            Direction::Next => {
                let mut forward = candidates.filter(|index| *index > source);
                forward
                    .clone()
                    .find(|index| preferred(*index))
                    .or_else(|| forward.next())
                    .or_else(|| {
                        (layout.dynamic[owner] && layout.assignments.len() < MAX_WORKSPACES)
                            .then_some(layout.assignments.len())
                    })
            }
            Direction::Previous => candidates
                .rev()
                .find(|index| *index < source && preferred(*index)),
        }
    }

    pub(crate) fn workspace_stride(&self) -> usize {
        self.output_layout
            .as_ref()
            .filter(|layout| !layout.is_mirrored())
            .map_or(1, |layout| layout.outputs.len())
    }

    pub(crate) fn visible_workspaces(&self) -> impl Iterator<Item = usize> + Clone + use<> {
        let extended = self
            .output_layout
            .as_ref()
            .filter(|layout| !layout.is_mirrored());
        let workspaces = extended.map(|layout| Arc::clone(&layout.workspaces));
        let active = self.active_workspace;
        (0..workspaces.as_ref().map_or(1, |workspaces| workspaces.len())).map(move |position| {
            workspaces
                .as_ref()
                .map_or(active, |workspaces| workspaces[position])
        })
    }

    pub(crate) fn workspace_on_output(&self, output: &Output) -> usize {
        self.output_layout
            .as_ref()
            .filter(|outputs| !outputs.is_mirrored())
            .and_then(|outputs| outputs.workspace_for_output(output))
            .unwrap_or(self.active_workspace)
    }

    /// Workspace displayed on the next or previous enabled output relative to
    /// the active output, wrapping across outputs.
    pub(crate) fn adjacent_monitor_workspace(&self, next: bool) -> Option<usize> {
        let outputs = self.output_layout.as_ref().filter(|p| !p.is_mirrored())?;
        let enabled: Vec<_> = outputs
            .displayed()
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
        if let Some(outputs) = &self.output_layout {
            if outputs.is_mirrored() {
                return Some(outputs.primary());
            }
            if let Some(output) = self.transition_output_for_workspace(workspace) {
                return Some(output);
            }
            return Some(outputs.owner(workspace));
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
        if self.output_layout.is_some()
            && let Some(geometry) = self
                .output_for_workspace(workspace)
                .and_then(|output| self.space.output_geometry(output))
        {
            return geometry;
        }
        Rectangle::from_size(self.output_size)
    }

    pub(crate) fn workspace_at(&self, location: Point<f64, Logical>) -> Option<usize> {
        let outputs = self.output_layout.as_ref()?;
        if outputs.is_mirrored() {
            return self
                .space
                .output_geometry(outputs.primary())
                .is_some_and(|geometry| geometry.to_f64().contains(location))
                .then_some(self.active_workspace);
        }
        outputs
            .outputs()
            .iter()
            .find(|output| {
                self.space
                    .output_geometry(output)
                    .is_some_and(|geometry| geometry.to_f64().contains(location))
            })
            .and_then(|output| outputs.workspace_for_output(output))
    }

    /// Bounding box of the output layout, used to map absolute pointer devices.
    pub(crate) fn pointer_layout_size(&self) -> Size<i32, Logical> {
        let Some(outputs) = &self.output_layout else {
            return self.output_size;
        };
        if outputs.is_mirrored() {
            return self
                .space
                .output_geometry(outputs.primary())
                .map_or(self.output_size, |geometry| geometry.size);
        }
        outputs
            .outputs()
            .iter()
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
        if self.outputs_mirrored() {
            let area = self
                .output_layout
                .as_ref()
                .and_then(|outputs| self.space.output_geometry(outputs.primary()))
                .unwrap_or_else(|| Rectangle::from_size(self.output_size));
            return map_absolute(area, x, y);
        }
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
        let clamped = match &self.output_layout {
            Some(outputs) if outputs.is_mirrored() => self
                .space
                .output_geometry(outputs.primary())
                .map(|geometry| clamp_into(location, geometry)),
            Some(outputs) => clamp_to_nearest(
                location,
                outputs
                    .outputs()
                    .iter()
                    .filter(|output| !self.is_output_disabled_by_lid(output))
                    .filter_map(|output| self.space.output_geometry(output)),
            ),
            None => None,
        };
        clamped.unwrap_or_else(|| clamp_into(location, single))
    }

    pub(crate) fn focus_output_at(&mut self, location: Point<f64, Logical>) {
        if !self.outputs_extended()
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
        state.output_layout = Some(OutputLayout::new(output("left"), output("right")));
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

    #[test]
    fn mirror_fit_preserves_aspect_ratio_and_centers() {
        // Exact aspect match (16:10 -> 16:10): fills target completely.
        assert_eq!(
            mirror_fit(
                (1280, 800).into(),
                Rectangle::new((1280, 0).into(), (960, 600).into())
            ),
            Rectangle::new((1280, 0).into(), (960, 600).into())
        );
        // Wider target (16:10 source in 1920x1080): pillarboxed horizontally.
        assert_eq!(
            mirror_fit(
                (1280, 800).into(),
                Rectangle::new((0, 0).into(), (1920, 1080).into())
            ),
            Rectangle::new((96, 0).into(), (1728, 1080).into())
        );
        // Taller target (16:9 source in 1280x1024): letterboxed vertically.
        assert_eq!(
            mirror_fit(
                (1920, 1080).into(),
                Rectangle::new((0, 0).into(), (1280, 1024).into())
            ),
            Rectangle::new((0, 152).into(), (1280, 720).into())
        );
    }

    #[test]
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn mirror_mode_routes_single_active_workspace_and_toggles_cleanly() {
        let mut event_loop = EventLoop::try_new().unwrap();
        let mut state = Villain::new(
            &mut event_loop,
            Display::new().unwrap(),
            crate::config::RuntimeConfig::load().unwrap(),
        );
        let left = output("left");
        let right = output("right");
        state.space.map_output(&left, (0, 0));
        state.space.map_output(&right, (1280, 0));
        left.change_current_state(
            Some(smithay::output::Mode {
                size: (1280, 800).into(),
                refresh: 60_000,
            }),
            None,
            None,
            Some((0, 0).into()),
        );
        right.change_current_state(
            Some(smithay::output::Mode {
                size: (960, 600).into(),
                refresh: 60_000,
            }),
            None,
            None,
            Some((1280, 0).into()),
        );
        state.output_layout = Some(OutputLayout::new(left.clone(), right.clone()));

        state.apply_output_mirror(true);
        assert!(state.outputs_mirrored());
        assert!(!state.outputs_extended());
        assert_eq!(displayed(&state), vec![(1, "left".into())]);
        assert_eq!(state.workspace_on_output(&left), 0);
        assert_eq!(state.workspace_on_output(&right), 0);
        assert_eq!(state.adjacent_monitor_workspace(true), None);
        assert_eq!(state.pointer_layout_size(), (1280, 800).into());
        assert_eq!(
            state.clamp_to_outputs((2000., 300.).into()),
            (1279., 300.).into()
        );
        assert_eq!(
            state.virtual_pointer_position(Some(&right), 0.5, 0.5),
            (640., 400.).into()
        );

        // Switching to workspace 2 moves both outputs together without skipping.
        assert_eq!(
            state.workspace_target(0, crate::workspace_navigation::Direction::Next),
            Some(1)
        );
        state.switch_workspace_immediate(1);
        assert_eq!(displayed(&state), vec![(2, "left".into())]);
        assert_eq!(state.workspace_on_output(&left), 1);
        assert_eq!(state.workspace_on_output(&right), 1);

        // Disabling mirror restores extended routing with distinct workspaces.
        state.apply_output_mirror(false);
        assert!(state.outputs_extended());
        assert_eq!(
            displayed(&state),
            vec![(1, "left".into()), (2, "right".into())]
        );
        assert_eq!(state.pointer_layout_size(), (2240, 800).into());
    }

    fn mode(output: &Output, size: (i32, i32)) {
        output.change_current_state(
            Some(smithay::output::Mode {
                size: size.into(),
                refresh: 60_000,
            }),
            None,
            None,
            None,
        );
    }

    #[test]
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn workspaces_follow_displays_being_unplugged_and_replugged() {
        let mut event_loop = EventLoop::try_new().unwrap();
        let mut state = Villain::new(
            &mut event_loop,
            Display::new().unwrap(),
            crate::config::RuntimeConfig::load().unwrap(),
        );
        let left = output("left");
        let right = output("right");
        let third = output("third");
        for (output, x) in [(&left, 0), (&right, 1280), (&third, 2560)] {
            mode(output, (1280, 800));
            state.space.map_output(output, (x, 0));
        }
        state.space.unmap_output(&right);
        state.space.unmap_output(&third);
        assert_eq!(state.desktop_outputs(), ["left"]);

        // Plugging in a second display gives it its own workspace.
        let plug = |state: &mut Villain, outputs: &[Output], added: &Output, x| {
            state.space.map_output(added, (x, 0));
            state.replace_outputs(outputs, std::slice::from_ref(added), &[]);
        };
        let both = [left.clone(), right.clone()];
        plug(&mut state, &both, &right, 1280);
        assert!(state.outputs_extended());
        assert_eq!(state.desktop_outputs(), ["left", "right"]);
        assert_eq!(
            displayed(&state),
            [(1, "left".to_owned()), (2, "right".to_owned())]
        );

        // Unplugging the focused display keeps its workspace focused elsewhere.
        state.switch_workspace_immediate(1);
        state.pointer_location = (1900., 300.).into();
        state.replace_outputs(
            std::slice::from_ref(&left),
            &[],
            std::slice::from_ref(&right),
        );
        assert!(state.output_layout.is_none());
        assert_eq!(state.active_workspace, 1);
        assert_eq!(displayed(&state), [(2, "left".to_owned())]);
        assert!(state.pointer_location.x < 1280.);
        assert!(state.space.output_geometry(&right).is_none());

        // Replugging restores the original arrangement.
        plug(&mut state, &both, &right, 1280);
        assert_eq!(state.active_workspace, 1);
        assert_eq!(
            displayed(&state),
            [(1, "left".to_owned()), (2, "right".to_owned())]
        );

        // A surviving display keeps showing its workspace when others change.
        let all = [left.clone(), right.clone(), third.clone()];
        plug(&mut state, &all, &third, 2560);
        assert_eq!(state.desktop_outputs(), ["left", "right", "third"]);
        state.replace_outputs(
            &[left.clone(), third.clone()],
            &[],
            std::slice::from_ref(&right),
        );
        assert_eq!(state.desktop_outputs(), ["left", "third"]);
        assert_eq!(displayed(&state).len(), 2);

        // A mirrored session stays mirrored, with one desktop.
        state.config.output.mirror = true;
        plug(&mut state, &all, &right, 1280);
        assert!(state.outputs_mirrored());
        assert_eq!(state.desktop_outputs(), ["left"]);
    }

    #[test]
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn the_last_display_stays_as_a_placeholder() {
        let mut event_loop = EventLoop::try_new().unwrap();
        let mut state = Villain::new(
            &mut event_loop,
            Display::new().unwrap(),
            crate::config::RuntimeConfig::load().unwrap(),
        );
        let left = output("left");
        let right = output("right");
        for (output, x) in [(&left, 0), (&right, 1280)] {
            mode(output, (1280, 800));
            state.space.map_output(output, (x, 0));
        }
        state.output_layout = Some(OutputLayout::new(left.clone(), right.clone()));

        // Both displays disconnected and the second one is the placeholder.
        state.replace_outputs(
            std::slice::from_ref(&right),
            &[],
            std::slice::from_ref(&left),
        );
        assert_eq!(state.desktop_outputs(), ["right"]);
        assert_eq!(
            state.space.output_geometry(&right),
            Some(Rectangle::from_size((1280, 800).into()))
        );
        assert_eq!(state.output_size, (1280, 800).into());
    }
}
