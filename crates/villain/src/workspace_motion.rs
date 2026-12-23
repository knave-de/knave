//! Workspace presentation independent of logical activation, focus and layout.
use crate::{motion::Tween, state::Villain, workspace_navigation::Direction};
use smithay::reexports::calloop::{
    RegistrationToken,
    timer::{TimeoutAction, Timer},
};
use std::time::{Duration, Instant};

pub(crate) const SETTLE: Duration = Duration::from_millis(160);

struct Track {
    workspace: usize,
    offset: Tween,
}
#[derive(Default)]
pub(crate) struct WorkspaceMotion {
    tracks: Vec<Track>,
    output: Option<smithay::output::Output>,
    pub(crate) timer: Option<RegistrationToken>,
}
impl WorkspaceMotion {
    pub fn active(&self) -> bool {
        !self.tracks.is_empty()
    }
    pub(crate) fn clear(&mut self) {
        self.tracks.clear();
        self.output = None;
    }
    pub(crate) fn output(&self) -> Option<&smithay::output::Output> {
        self.output.as_ref()
    }
    pub(crate) fn matches_output(&self, output: &smithay::output::Output) -> bool {
        self.active() && self.output.as_ref().is_none_or(|target| target == output)
    }
    pub fn visible(&self, workspace: usize) -> bool {
        self.tracks.iter().any(|track| track.workspace == workspace)
    }
    pub(crate) fn highest_workspace(&self) -> Option<usize> {
        self.tracks.iter().map(|track| track.workspace).max()
    }
    pub fn scenes(&self, now: Instant) -> Vec<(usize, f64)> {
        self.tracks
            .iter()
            .map(|track| (track.workspace, track.offset.sample(now).value))
            .collect()
    }
    fn start(
        &mut self,
        source: usize,
        target: usize,
        direction: Direction,
        width: i32,
        now: Instant,
    ) {
        let distance = f64::from(direction.incoming_offset(width));
        let source_offset = self
            .tracks
            .iter()
            .find(|track| track.workspace == source)
            .map_or(0.0, |track| track.offset.sample(now).value);
        if !self.visible(source) {
            self.tracks.push(Track {
                workspace: source,
                offset: Tween::new(0.0, -distance, now, SETTLE),
            });
        }
        for track in &mut self.tracks {
            if track.workspace == source {
                track.offset.retarget(-distance, now);
            }
        }
        if let Some(index) = self
            .tracks
            .iter()
            .position(|track| track.workspace == target)
        {
            let mut track = self.tracks.remove(index);
            track.offset.retarget(0.0, now);
            self.tracks.insert(0, track);
        } else {
            // Adjacent to the departing scene even when an earlier switch is mid-flight.
            self.tracks.insert(
                0,
                Track {
                    workspace: target,
                    offset: Tween::new(source_offset + distance, 0.0, now, SETTLE),
                },
            );
        }
    }
    fn advance(&mut self, active: usize, now: Instant) -> bool {
        let changed = self.active();
        self.tracks
            .retain(|track| track.workspace == active || !track.offset.sample(now).finished);
        if self
            .tracks
            .iter()
            .all(|track| track.offset.sample(now).finished)
        {
            self.clear();
        }
        changed
    }
}

impl Villain {
    pub(crate) fn workspace_scene_visible(&self, workspace: usize) -> bool {
        self.gestures.visible(workspace) || self.workspace_motion.visible(workspace)
    }
    pub(crate) fn workspace_motion_blocked(&self) -> bool {
        self.config.reduced_motion
            || self.screenshot.intercepting_pointer()
            || self.pointer_grab_blocks_motion()
            || self.overview_visible
            || self.overview_mapped()
            || !self.host_focused
            || self.tty.as_ref().is_some_and(|tty| !tty.is_active())
    }
    /// Drags and popup grabs keep scenes still. A plain click on a shell
    /// surface, such as a bar workspace button acting on press, does not.
    fn pointer_grab_blocks_motion(&self) -> bool {
        self.pointer.is_grabbed()
            && (self.interaction.is_some()
                || !self
                    .pointer
                    .grab_start_data()
                    .and_then(|start| start.focus)
                    .is_some_and(|(surface, _)| self.layer_surface_visible(&surface)))
    }
    pub(crate) fn timed_workspace_motion(&self) -> bool {
        self.workspace_motion.active() || self.gestures.settling() || self.overview_motion.timed()
    }
    pub(crate) fn cancel_workspace_motion(&mut self) {
        if self.workspace_motion.active() {
            self.workspace_motion.clear();
            self.request_repaint();
            self.refresh_pointer_surface(0);
            self.restore_active_workspace_focus();
        }
        if self.overview_motion.active() {
            self.overview_motion.clear();
            self.request_repaint();
        }
        self.retire_motion_timer();
        self.trim_dynamic_workspaces();
    }
    pub(crate) fn finish_workspace_motion(&mut self) {
        // Includes a carousel held for Shell's layout after a swipe.
        if self.timed_workspace_motion() || self.overview_motion.active() {
            self.cancel_workspace_motion();
            self.stop_swipe_visual();
            self.refresh_pointer_surface(0);
        }
    }
    pub(crate) fn retire_motion_timer(&mut self) {
        if !self.timed_workspace_motion()
            && let Some(timer) = self.workspace_motion.timer.take()
        {
            self.loop_handle.remove(timer);
        }
    }
    pub(crate) fn start_workspace_motion(
        &mut self,
        source: usize,
        target: usize,
        direction: Direction,
    ) {
        if self.winit.is_none() && self.tty.is_none() {
            return;
        }
        self.begin_workspace_motion(source, target, direction);
    }
    pub(crate) fn begin_workspace_motion(
        &mut self,
        source: usize,
        target: usize,
        direction: Direction,
    ) {
        let output = self.output_for_workspace(target).cloned();
        let width = output
            .as_ref()
            .and_then(|output| self.space.output_geometry(output))
            .map_or(self.output_size.w, |geometry| geometry.size.w);
        if self.workspace_motion_blocked() || width <= 0 {
            return;
        }
        // A closing Overview zoom would cover the slide on the same output.
        if self.overview_motion.active() {
            self.overview_motion.clear();
        }
        if self.workspace_motion.active() && self.workspace_motion.output != output {
            self.workspace_motion.clear();
        }
        self.workspace_motion.output = output;
        self.workspace_motion
            .start(source, target, direction, width, Instant::now());
        debug_assert!(self.workspace_motion.tracks.len() <= self.workspaces.len());
        self.refresh_pointer_surface(0);
        self.request_repaint();
        self.schedule_motion_tick();
    }
    /// One refresh-paced timer for all timed workspace motion; no timer during finger tracking or idle.
    pub(crate) fn schedule_motion_tick(&mut self) {
        if self.workspace_motion.timer.is_some() || !self.timed_workspace_motion() {
            return;
        }
        let refresh = self
            .workspace_motion
            .output()
            .or_else(|| self.overview_motion.output())
            .or_else(|| {
                self.gestures
                    .transition
                    .as_ref()
                    .and_then(|transition| transition.output.as_ref())
            })
            .or_else(|| self.space.outputs().next())
            .and_then(|output| output.current_mode())
            .map(|mode| mode.refresh)
            .filter(|refresh| *refresh > 0)
            .unwrap_or(60_000) as u64;
        let interval = Duration::from_nanos(1_000_000_000_000 / refresh);
        match self
            .loop_handle
            .insert_source(Timer::from_duration(interval), move |_, _, state| {
                let now = Instant::now();
                let active = state
                    .workspace_motion
                    .output()
                    .map_or(state.active_workspace, |output| {
                        state.workspace_on_output(output)
                    });
                let changed = state.workspace_motion.advance(active, now);
                let swipe_changed = state.advance_swipe_settle(now);
                let overview_changed = state.overview_motion.advance(now);
                if changed || swipe_changed || overview_changed {
                    state.request_repaint();
                }
                if state.timed_workspace_motion() {
                    TimeoutAction::ToDuration(interval)
                } else {
                    state.workspace_motion.timer = None;
                    state.trim_dynamic_workspaces();
                    state.refresh_pointer_surface(0);
                    state.restore_active_workspace_focus();
                    TimeoutAction::Drop
                }
            }) {
            Ok(timer) => self.workspace_motion.timer = Some(timer),
            Err(error) => {
                tracing::warn!(%error, "could not schedule workspace motion");
                self.workspace_motion.clear();
                self.overview_motion.clear();
                self.stop_swipe_visual();
                self.refresh_pointer_surface(0);
                self.restore_active_workspace_focus();
                self.request_repaint();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn switches_retarget_from_current_positions_and_remain_bounded() {
        let now = Instant::now();
        let mut motion = WorkspaceMotion::default();
        motion.start(0, 1, Direction::Next, 1280, now);
        let midway = now + SETTLE / 2;
        let before = motion.scenes(midway);
        motion.start(1, 2, Direction::Next, 1280, midway);
        for (workspace, offset) in before {
            assert_eq!(
                motion
                    .scenes(midway)
                    .iter()
                    .find(|(id, _)| *id == workspace)
                    .unwrap()
                    .1,
                offset
            );
        }
        assert_eq!(motion.scenes(midway)[0], (2, 1440.0));
        let before = motion.scenes(midway + SETTLE / 4);
        motion.start(2, 1, Direction::Previous, 1280, midway + SETTLE / 4);
        for (workspace, offset) in before {
            assert_eq!(
                motion
                    .scenes(midway + SETTLE / 4)
                    .iter()
                    .find(|(id, _)| *id == workspace)
                    .unwrap()
                    .1,
                offset
            );
        }
        for index in 0..1000 {
            motion.start(index % 10, (index + 1) % 10, Direction::Next, 1280, midway);
            assert!(motion.tracks.len() <= 10);
        }
        motion.advance(0, now + Duration::from_secs(2));
        assert!(!motion.active());
    }
    #[test]
    fn wrap_direction_uses_navigation_intent_and_same_goal_does_not_restart() {
        let now = Instant::now();
        let mut motion = WorkspaceMotion::default();
        motion.start(9, 0, Direction::Next, 1280, now);
        assert_eq!(motion.scenes(now), vec![(0, 1280.0), (9, 0.0)]);
        motion.advance(0, now + SETTLE);
        assert!(!motion.active());
        motion.start(0, 9, Direction::Previous, 1280, now);
        assert_eq!(motion.scenes(now)[0], (9, -1280.0));
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use smithay::reexports::{calloop::EventLoop, wayland_server::Display};

    #[test]
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn shared_driver_finishes_and_cancels_without_leaving_timers() {
        let mut event_loop = EventLoop::try_new().unwrap();
        let mut state = Villain::new(
            &mut event_loop,
            Display::new().unwrap(),
            crate::config::RuntimeConfig::load().unwrap(),
        );
        state.output_size = (1280, 800).into();
        state.switch_workspace_immediate(1);
        state
            .workspace_motion
            .start(0, 1, Direction::Next, 1280, Instant::now());
        state.schedule_motion_tick();
        let timer = state.workspace_motion.timer;
        state.schedule_motion_tick();
        assert_eq!(
            state.workspace_motion.timer, timer,
            "coalesce timer requests"
        );
        assert!(state.workspace_scene_visible(0));
        assert!(state.workspace_scene_visible(1));
        let deadline = Instant::now() + Duration::from_secs(1);
        while state.timed_workspace_motion() {
            assert!(Instant::now() < deadline);
            event_loop
                .dispatch(Duration::from_millis(20), &mut state)
                .unwrap();
        }
        assert!(state.workspace_motion.timer.is_none());
        assert!(!state.workspace_scene_visible(0));
        assert_eq!(state.active_workspace, 1);
        assert_eq!(state.last_workspace, Some(0));

        for interruption in 0..4 {
            state
                .workspace_motion
                .start(0, 1, Direction::Next, 1280, Instant::now());
            state.schedule_motion_tick();
            match interruption {
                0 => {
                    state.host_focused = false;
                    state.maintain_swipe();
                    state.host_focused = true;
                }
                1 => {
                    state
                        .dispatch(crate::dispatch::Dispatch::SetOverviewVisible(true))
                        .unwrap();
                }
                2 => {
                    state.finish_workspace_motion();
                }
                _ => {
                    state.cancel_workspace_motion();
                }
            }
            assert!(!state.timed_workspace_motion());
            assert!(state.workspace_motion.timer.is_none());
            state
                .dispatch(crate::dispatch::Dispatch::SetOverviewVisible(false))
                .unwrap();
        }
        state
            .workspace_motion
            .start(0, 1, Direction::Next, 1280, Instant::now());
        state.schedule_motion_tick();
        // The release of the click that switched (e.g. a bar button) keeps the slide.
        state.handle_compositor_button(0x110, smithay::backend::input::ButtonState::Released, 1);
        assert!(state.timed_workspace_motion());
        state.handle_compositor_button(0x110, smithay::backend::input::ButtonState::Pressed, 1);
        assert!(!state.timed_workspace_motion());
        assert!(state.workspace_motion.timer.is_none());
        assert_eq!(state.active_workspace, 1);
        state.release_pointer_buttons();
    }

    #[test]
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn two_output_motion_animates_only_switched_output_and_skips_output_focus_switch() {
        use smithay::{
            output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
            reexports::{calloop::EventLoop, wayland_server::Display},
        };

        let mut event_loop = EventLoop::try_new().unwrap();
        let mut state = Villain::new(
            &mut event_loop,
            Display::new().unwrap(),
            crate::config::RuntimeConfig::load().unwrap(),
        );
        let mut make_output = |name: &str, size: (i32, i32), loc: (i32, i32)| {
            let output = Output::new(
                name.into(),
                PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: "test".into(),
                    model: "test".into(),
                    serial_number: String::new(),
                },
            );
            output.change_current_state(
                Some(Mode {
                    size: size.into(),
                    refresh: 60_000,
                }),
                None,
                Some(Scale::Integer(1)),
                Some(loc.into()),
            );
            state.space.map_output(&output, loc);
            output
        };
        let primary = make_output("left", (1280, 800), (0, 0));
        let secondary = make_output("right", (960, 600), (1280, 0));
        state.output_size = (1280, 800).into();
        state.output_layout = Some(crate::output_layout::OutputLayout::new(
            primary.clone(),
            secondary.clone(),
        ));

        state.switch_workspace_immediate(1);
        assert!(!state.workspace_motion_blocked());

        // Switching secondary from ws2 -> ws4 animates on secondary at 960px width.
        state.switch_workspace_direction(3, Direction::Next);
        state.begin_workspace_motion(1, 3, Direction::Next);
        assert_eq!(state.workspace_motion.output(), Some(&secondary));
        assert!(state.workspace_motion.matches_output(&secondary));
        assert!(!state.workspace_motion.matches_output(&primary));
        assert!(state.output_animating(&secondary));
        assert!(!state.output_animating(&primary));
        assert_eq!(state.output_for_workspace(1), Some(&secondary));
        let scenes = state.workspace_motion.scenes(Instant::now());
        assert_eq!(scenes[0].0, 3);
        assert!(
            (800.0..=960.0).contains(&scenes[0].1),
            "expected 960px secondary slide, got {scenes:?}"
        );

        // Focusing primary's already-visible ws1 does not start motion on primary
        // and keeps secondary's ongoing slide alive until its settle completes.
        state.switch_workspace(0);
        assert_eq!(state.active_workspace, 0);
        assert_eq!(state.workspace_motion.output(), Some(&secondary));
        assert!(!state.output_animating(&primary));
        assert!(state.output_animating(&secondary));

        let deadline = Instant::now() + Duration::from_secs(1);
        while state.timed_workspace_motion() {
            assert!(Instant::now() < deadline);
            event_loop
                .dispatch(Duration::from_millis(20), &mut state)
                .unwrap();
        }
        assert!(state.workspace_motion.timer.is_none());
        assert!(state.workspace_motion.output().is_none());
        assert_eq!(state.workspace_on_output(&primary), 0);
        assert_eq!(state.workspace_on_output(&secondary), 3);
    }

    #[test]
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn reduced_motion_blocks_workspace_slide_and_leaves_no_timer() {
        use smithay::reexports::{calloop::EventLoop, wayland_server::Display};

        let mut event_loop = EventLoop::try_new().unwrap();
        let mut config = crate::config::RuntimeConfig::load().unwrap();
        config.reduced_motion = true;
        let mut state = Villain::new(&mut event_loop, Display::new().unwrap(), config);
        state.output_size = (1280, 800).into();
        assert!(state.workspace_motion_blocked());

        state.switch_workspace_direction(1, Direction::Next);
        state.begin_workspace_motion(0, 1, Direction::Next);
        assert_eq!(state.active_workspace, 1);
        assert!(!state.timed_workspace_motion());
        assert!(state.workspace_motion.scenes(Instant::now()).is_empty());
        assert!(state.workspace_motion.output().is_none());
        assert!(state.workspace_motion.timer.is_none());
    }
}
