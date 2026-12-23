//! One owner per swipe stream; logical activation uses the shared workspace switch path.
use crate::{motion::Tween, workspace_motion::SETTLE};
use crate::{state::Villain, workspace_navigation::Direction};
use knave_config::gesture::{GestureAction, GestureBinding, GestureConfig, GestureDirection};
use smithay::{
    input::pointer::{GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent},
    utils::SERIAL_COUNTER,
};
use std::time::Instant;

pub(crate) fn bindings(config: &GestureConfig) -> Vec<GestureBinding> {
    let mut result = vec![
        GestureBinding {
            fingers: 3,
            direction: GestureDirection::Horizontal,
            action: GestureAction::Workspace,
        },
        GestureBinding {
            fingers: 3,
            direction: GestureDirection::Vertical,
            action: GestureAction::Overview,
        },
    ];
    for binding in &config.bind {
        if let Some(current) = result.iter_mut().find(|current| {
            current.fingers == binding.fingers && current.direction == binding.direction
        }) {
            *current = binding.clone();
        } else {
            result.push(binding.clone());
        }
    }
    result
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Axis {
    #[default]
    Pending,
    Horizontal,
    Vertical,
}
#[derive(Clone, Copy, Debug, Default)]
struct Recognizer {
    x: f64,
    y: f64,
    axis: Axis,
}
impl Recognizer {
    fn update(&mut self, x: f64, y: f64, width: f64) -> f64 {
        if !x.is_finite() || !y.is_finite() || width <= 0.0 {
            return self.offset(width);
        }
        self.x = (self.x + x).clamp(-width / 4.0, width / 4.0);
        self.y = (self.y + y).clamp(-1e6, 1e6);
        if self.axis == Axis::Pending && self.x.abs().max(self.y.abs()) >= 8.0 {
            if self.x.abs() > self.y.abs() * 1.25 {
                self.axis = Axis::Horizontal;
            } else if self.y.abs() > self.x.abs() * 1.25 {
                self.axis = Axis::Vertical;
            }
        }
        self.offset(width)
    }
    fn offset(&self, width: f64) -> f64 {
        if self.axis == Axis::Horizontal {
            (self.x * 4.0).clamp(-width.max(0.0), width.max(0.0))
        } else {
            0.0
        }
    }
    fn overview_visibility(&self, height: f64, cancelled: bool) -> Option<bool> {
        (self.axis == Axis::Vertical
            && !cancelled
            && height > 0.0
            && self.y.abs() * 4.0 >= height * 0.25)
            .then_some(self.y < 0.0)
    }
    /// Vertical travel as a fraction of the reveal; positive opens Overview.
    fn reveal_travel(&self, height: f64) -> f64 {
        if self.axis == Axis::Vertical && height > 0.0 {
            (-self.y * 4.0 / height).clamp(-1.0, 1.0)
        } else {
            0.0
        }
    }
    fn commits(&self, width: f64, cancelled: bool) -> bool {
        !cancelled && width > 0.0 && self.offset(width).abs() >= width * 0.25
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum RevealSwipe {
    Opening,
    Closing,
}

enum Owner {
    Client,
    Reserved(Recognizer),
    Discard,
}
struct Stream {
    device: String,
    source: usize,
    output: Option<smithay::output::Output>,
    owner: Owner,
    overview: bool,
    horizontal: bool,
    vertical: bool,
    /// Set once a vertical swipe starts driving the Overview zoom.
    reveal: Option<RevealSwipe>,
}
#[derive(Clone)]
pub(crate) struct Transition {
    pub source: usize,
    pub target: usize,
    pub output: Option<smithay::output::Output>,
    pub direction: Direction,
    pub offset: f64,
    target_was_occupied: bool,
    settle: Option<Tween>,
}
impl Transition {
    pub(crate) fn settling(&self) -> bool {
        self.settle.is_some()
    }
    pub(crate) fn matches_output(&self, output: &smithay::output::Output) -> bool {
        self.output.as_ref().is_none_or(|target| target == output)
    }
}
#[derive(Default)]
pub(crate) struct Gestures {
    stream: Option<Stream>,
    pub transition: Option<Transition>,
    transition_device: Option<String>,
}
impl Gestures {
    pub fn visible(&self, index: usize) -> bool {
        self.transition
            .as_ref()
            .is_some_and(|transition| transition.source == index || transition.target == index)
    }
    pub(crate) fn settling(&self) -> bool {
        self.transition.as_ref().is_some_and(Transition::settling)
    }
    fn reserved(&self) -> bool {
        self.stream
            .as_ref()
            .is_some_and(|stream| matches!(stream.owner, Owner::Reserved(_)))
    }
}

impl Villain {
    fn swipe_blocked(&self) -> bool {
        self.screenshot.intercepting_pointer()
            || self.pointer.is_grabbed()
            || !self.host_focused
            || self.tty.as_ref().is_some_and(|tty| !tty.is_active())
    }
    fn swipe_output_size(
        &self,
        output: Option<&smithay::output::Output>,
    ) -> smithay::utils::Size<i32, smithay::utils::Logical> {
        output
            .and_then(|output| self.space.output_geometry(output))
            .map_or(self.output_size, |geometry| geometry.size)
    }
    pub(crate) fn stop_swipe_visual(&mut self) {
        self.gestures.transition_device = None;
        if self.gestures.transition.take().is_some() {
            self.request_repaint();
            self.trim_dynamic_workspaces();
        }
        self.retire_motion_timer();
    }
    /// Keep a tombstone until End so an interrupted reserved stream cannot leak to clients.
    pub(crate) fn cancel_swipe(&mut self, time: u32) {
        let forward = self
            .gestures
            .stream
            .as_ref()
            .is_some_and(|stream| matches!(stream.owner, Owner::Client));
        if forward {
            self.pointer.clone().gesture_swipe_end(
                self,
                &GestureSwipeEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: smithay::backend::input::InputTime::from_millis(time),
                    cancelled: true,
                },
            );
        }
        if let Some(stream) = &mut self.gestures.stream {
            stream.owner = Owner::Discard;
            stream.reveal = None;
        }
        self.stop_swipe_visual();
        self.release_tracked_overview_reveal();
        self.settle_overview_carousel(false);
    }
    pub(crate) fn maintain_swipe(&mut self) {
        if (self.workspace_motion.active() && self.workspace_motion_blocked())
            || (self.overview_motion.active() && self.overview_motion_blocked())
        {
            self.cancel_workspace_motion();
        }
        let target_disappeared = self.config.workspace.skip_empty
            && self.gestures.reserved()
            && self.gestures.transition.as_ref().is_some_and(|transition| {
                transition.target_was_occupied && !self.workspace_occupied(transition.target)
            });
        // Overview can also disappear when the Shell surface is destroyed.
        let mode_changed = self.gestures.stream.as_ref().is_some_and(|stream| {
            matches!(stream.owner, Owner::Reserved(_)) && stream.overview != self.overview_visible
        });
        let output_changed = self.gestures.stream.as_ref().is_some_and(|stream| {
            matches!(stream.owner, Owner::Reserved(_))
                && stream.output.as_ref().is_some_and(|output| {
                    self.output_for_workspace(self.active_workspace) != Some(output)
                })
        });
        if mode_changed
            || output_changed
            || target_disappeared
            || ((self.gestures.reserved()
                || self.gestures.transition.is_some()
                || self.screenshot.intercepting_pointer())
                && self.swipe_blocked())
        {
            self.cancel_swipe(0);
        }
    }
    pub(crate) fn swipe_device_removed(&mut self, device: &str) {
        if self
            .gestures
            .stream
            .as_ref()
            .is_some_and(|stream| stream.device == device)
            || self.gestures.transition_device.as_deref() == Some(device)
        {
            self.cancel_swipe(0);
            self.gestures.stream = None;
        }
    }
    pub(crate) fn swipe_begin(&mut self, device: String, fingers: u32, time: u32) {
        if self
            .gestures
            .stream
            .as_ref()
            .is_some_and(|stream| stream.device != device)
        {
            return;
        }
        self.cancel_swipe(time);
        let enabled = |action| {
            self.config
                .gestures
                .iter()
                .any(|binding| binding.fingers == fingers && binding.action == action)
        };
        let horizontal = enabled(GestureAction::Workspace);
        let vertical = enabled(GestureAction::Overview);
        let owner = if self.screenshot.intercepting_pointer() {
            Owner::Discard
        } else if (horizontal || vertical) && !self.swipe_blocked() {
            Owner::Reserved(Recognizer::default())
        } else {
            self.pointer.clone().gesture_swipe_begin(
                self,
                &GestureSwipeBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: smithay::backend::input::InputTime::from_millis(time),
                    fingers,
                },
            );
            Owner::Client
        };
        if matches!(owner, Owner::Reserved(_)) {
            self.cancel_workspace_motion();
        }
        self.gestures.stream = Some(Stream {
            device,
            source: self.active_workspace,
            output: self.output_for_workspace(self.active_workspace).cloned(),
            overview: self.overview_visible,
            horizontal,
            vertical,
            owner,
            reveal: None,
        });
    }
    pub(crate) fn swipe_update(&mut self, device: &str, x: f64, y: f64, time: u32) {
        self.maintain_swipe();
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        let stream_output = self
            .gestures
            .stream
            .as_ref()
            .filter(|stream| stream.device == device)
            .and_then(|stream| stream.output.clone());
        let size = self.swipe_output_size(stream_output.as_ref());
        let (width, height) = (f64::from(size.w), f64::from(size.h));
        let Some(stream) = self
            .gestures
            .stream
            .as_mut()
            .filter(|stream| stream.device == device)
        else {
            return;
        };
        match &mut stream.owner {
            Owner::Client => self.pointer.clone().gesture_swipe_update(
                self,
                &GestureSwipeUpdateEvent {
                    time: smithay::backend::input::InputTime::from_millis(time),
                    delta: (x, y).into(),
                },
            ),
            Owner::Reserved(recognizer) => {
                let offset = recognizer.update(x, y, width);
                if stream.vertical && recognizer.axis == Axis::Vertical {
                    let travel = recognizer.reveal_travel(height);
                    self.track_overview_swipe(travel);
                    return;
                }
                // In Overview the carousel follows the fingers instead of the
                // desktop transition; the switch itself still lands on release.
                // Under reduced motion, skip sliding previews as well.
                if stream.overview
                    && stream.horizontal
                    && !self.config.reduced_motion
                    && recognizer.axis == Axis::Horizontal
                {
                    let source = stream.source;
                    let direction = if offset < 0.0 {
                        Direction::Next
                    } else {
                        Direction::Previous
                    };
                    // Nowhere to go: hold still instead of previewing a missing card.
                    let progress = if self.workspace_target(source, direction).is_some() {
                        offset.abs() / width
                    } else {
                        0.0
                    };
                    self.track_overview_carousel(direction == Direction::Next, progress);
                    return;
                }
                if stream.overview || !stream.horizontal || self.config.reduced_motion {
                    return;
                }
                if offset != 0.0 || self.gestures.transition.is_some() {
                    let source = stream.source;
                    let previous = self.gestures.transition.clone();
                    let direction = if offset < 0.0 {
                        Direction::Next
                    } else if offset > 0.0 {
                        Direction::Previous
                    } else {
                        previous
                            .as_ref()
                            .expect("existing preview at zero offset")
                            .direction
                    };
                    // Keep the preview stable while windows appear in intervening slots.
                    let target = previous
                        .as_ref()
                        .filter(|preview| {
                            preview.source == source && preview.direction == direction
                        })
                        .map(|preview| preview.target)
                        .or_else(|| self.workspace_target(source, direction));
                    let Some(target) = target else {
                        self.stop_swipe_visual();
                        return;
                    };
                    if !self.ensure_workspace_exists(target) {
                        self.stop_swipe_visual();
                        return;
                    }
                    self.gestures.transition_device = Some(device.into());
                    self.gestures.transition = Some(Transition {
                        source,
                        target,
                        output: stream_output,
                        direction,
                        offset,
                        target_was_occupied: previous
                            .as_ref()
                            .filter(|preview| {
                                preview.source == source && preview.direction == direction
                            })
                            .map_or_else(
                                || self.workspace_occupied(target),
                                |preview| preview.target_was_occupied,
                            ),
                        settle: None,
                    });
                    self.request_repaint();
                }
            }
            Owner::Discard => {}
        }
    }
    pub(crate) fn swipe_end(&mut self, device: &str, cancelled: bool, time: u32) {
        self.maintain_swipe();
        if !self
            .gestures
            .stream
            .as_ref()
            .is_some_and(|stream| stream.device == device)
        {
            return;
        }
        let stream = self.gestures.stream.take().expect("matching stream");
        match stream.owner {
            Owner::Client => self.pointer.clone().gesture_swipe_end(
                self,
                &GestureSwipeEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: smithay::backend::input::InputTime::from_millis(time),
                    cancelled,
                },
            ),
            Owner::Reserved(recognizer) => {
                let size = self.swipe_output_size(stream.output.as_ref());
                if let Some(reveal) = stream.reveal {
                    let goal = recognizer.overview_visibility(f64::from(size.h), cancelled);
                    match (reveal, goal) {
                        (RevealSwipe::Opening, Some(true))
                        | (RevealSwipe::Closing, Some(true) | None) => {
                            self.settle_overview_reveal(1.0);
                        }
                        // Hiding continues the zoom from the tracked position.
                        (RevealSwipe::Opening, Some(false) | None)
                        | (RevealSwipe::Closing, Some(false)) => self.set_overview_visible(false),
                    }
                    return;
                }
                if stream.vertical
                    && let Some(visible) =
                        recognizer.overview_visibility(f64::from(size.h), cancelled)
                {
                    self.set_overview_visible(visible);
                    return;
                }
                if !stream.horizontal {
                    return;
                }
                let width = f64::from(size.w);
                let commit = recognizer.commits(width, cancelled);
                if stream.overview || self.config.reduced_motion {
                    self.stop_swipe_visual();
                    let direction = if recognizer.offset(width) < 0.0 {
                        Direction::Next
                    } else {
                        Direction::Previous
                    };
                    let target = commit
                        .then(|| self.workspace_target(stream.source, direction))
                        .flatten();
                    self.settle_overview_carousel(target.is_some());
                    if let Some(target) = target {
                        self.switch_workspace_immediate(target);
                        self.trim_dynamic_workspaces();
                    }
                    return;
                }
                let Some(mut transition) = self.gestures.transition.take() else {
                    return;
                };
                let end = if commit {
                    width.copysign(transition.offset)
                } else {
                    0.0
                };
                if commit {
                    // The same activation/focus/history path, without starting a second animation.
                    self.switch_workspace_immediate(transition.target);
                }
                transition.settle =
                    Some(Tween::new(transition.offset, end, Instant::now(), SETTLE));
                self.gestures.transition_device = Some(stream.device);
                self.gestures.transition = Some(transition);
                self.trim_dynamic_workspaces();
                self.request_repaint();
                self.schedule_motion_tick();
            }
            Owner::Discard => {}
        }
    }
    /// Follow a vertical swipe with the Overview zoom. Opening shows Overview at
    /// once so Shell can lay out its panes while the fingers are still down.
    fn track_overview_swipe(&mut self, travel: f64) {
        if self.config.reduced_motion {
            return;
        }
        let Some((overview, reveal)) = self
            .gestures
            .stream
            .as_ref()
            .map(|stream| (stream.overview, stream.reveal))
        else {
            return;
        };
        let reveal = match reveal {
            Some(reveal) => Some(reveal),
            None if !overview && travel > 0.0 => {
                self.change_overview_visible(true, true);
                self.overview_visible.then_some(RevealSwipe::Opening)
            }
            None if overview && travel < 0.0 => self
                .begin_tracked_overview_close()
                .then_some(RevealSwipe::Closing),
            None => None,
        };
        let visible = self.overview_visible;
        if let Some(stream) = &mut self.gestures.stream {
            // The stream now expects the visibility it caused.
            stream.overview = visible;
            stream.reveal = reveal;
        }
        match reveal {
            Some(RevealSwipe::Opening) => self.track_overview_reveal(travel),
            Some(RevealSwipe::Closing) => self.track_overview_reveal(1.0 + travel),
            None => {}
        }
    }
    pub(crate) fn advance_swipe_settle(&mut self, now: Instant) -> bool {
        let Some(transition) = &mut self.gestures.transition else {
            return false;
        };
        let Some(tween) = transition.settle else {
            return false;
        };
        let sample = tween.sample(now);
        transition.offset = sample.value;
        if sample.finished {
            self.gestures.transition = None;
            self.gestures.transition_device = None;
            self.trim_dynamic_workspaces();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn gesture_workspace_lifecycle_and_timer_cleanup() {
        use smithay::reexports::{calloop::EventLoop, wayland_server::Display};
        let mut event_loop = EventLoop::try_new().unwrap();
        let mut state = Villain::new(
            &mut event_loop,
            Display::new().unwrap(),
            crate::config::RuntimeConfig::load().unwrap(),
        );
        state.output_size = (1280, 800).into();
        state.swipe_begin("pad".into(), 3, 1);
        state.swipe_update("other", -200.0, 0.0, 2);
        state.swipe_end("other", false, 3);
        assert!(state.gestures.transition.is_none());
        state.swipe_update("pad", -100.0, 0.0, 4);
        assert_eq!(state.active_workspace, 0);
        assert_eq!(state.gestures.transition.as_ref().unwrap().offset, -400.0);
        state.swipe_end("pad", false, 5);
        assert_eq!(state.active_workspace, 1);
        assert!(state.workspace_motion.timer.is_some());
        let deadline = Instant::now() + Duration::from_secs(1);
        while state.gestures.transition.is_some() {
            assert!(Instant::now() < deadline);
            event_loop
                .dispatch(Duration::from_millis(20), &mut state)
                .unwrap();
        }
        assert!(state.workspace_motion.timer.is_none());
        state.swipe_begin("pad".into(), 3, 6);
        state.swipe_update("pad", -100.0, 0.0, 7);
        state.swipe_end("pad", false, 8);
        assert_eq!(state.active_workspace, 2);
        state.swipe_device_removed("pad");
        assert!(state.gestures.transition.is_none());
        assert!(state.workspace_motion.timer.is_none());
        state.switch_workspace(1);
        state.swipe_begin("pad".into(), 3, 6);
        state.swipe_update("pad", -100.0, 0.0, 7);
        state.swipe_end("pad", true, 8);
        assert_eq!(state.active_workspace, 1);
        state.swipe_device_removed("pad");
        assert!(state.gestures.transition.is_none());
        assert!(state.workspace_motion.timer.is_none());
        state.swipe_begin("pad".into(), 3, 9);
        state.swipe_update("pad", -100.0, 0.0, 10);
        state.host_focused = false;
        state.maintain_swipe();
        state.host_focused = true;
        state.swipe_update("pad", -100.0, 0.0, 11);
        state.swipe_end("pad", false, 12);
        assert_eq!(state.active_workspace, 1);
        assert!(state.gestures.transition.is_none());
    }
    #[test]
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn overview_switches_on_release_without_desktop_motion() {
        use smithay::reexports::{calloop::EventLoop, wayland_server::Display};
        let mut event_loop = EventLoop::try_new().unwrap();
        let mut state = Villain::new(
            &mut event_loop,
            Display::new().unwrap(),
            crate::config::RuntimeConfig::load().unwrap(),
        );
        state.output_size = (1280, 800).into();
        state.set_overview_visible(true);
        for (delta, cancelled, expected) in [
            (100., false, 0),
            (-50., false, 0),
            (-100., true, 0),
            (-100., false, 1),
            (100., false, 0),
        ] {
            let source = state.active_workspace;
            state.swipe_begin("pad".into(), 3, 1);
            state.swipe_update("pad", delta, 0., 2);
            assert_eq!(state.active_workspace, source);
            assert!(state.gestures.transition.is_none());
            state.swipe_end("pad", cancelled, 3);
            assert_eq!(state.active_workspace, expected);
            assert!(state.overview_visible);
            assert!(state.gestures.transition.is_none());
            assert!(state.workspace_motion.timer.is_none());
        }
        state.swipe_begin("pad".into(), 3, 1);
        state.swipe_update("pad", -100., 0., 2);
        state.set_overview_visible(false);
        state.swipe_end("pad", false, 3);
        assert_eq!(state.active_workspace, 0);
    }

    #[test]
    fn default_overrides_merge_by_identity_and_later_wins() {
        let mut config = GestureConfig {
            bind: vec![GestureBinding {
                fingers: 4,
                direction: GestureDirection::Horizontal,
                action: GestureAction::Workspace,
            }],
        };
        assert_eq!(bindings(&config).len(), 3);
        assert_eq!(bindings(&config)[1].action, GestureAction::Overview);
        config.bind.push(GestureBinding {
            fingers: 3,
            direction: GestureDirection::Horizontal,
            action: GestureAction::None,
        });
        assert_eq!(bindings(&config)[0].action, GestureAction::None);
        config.bind.push(GestureBinding {
            fingers: 3,
            direction: GestureDirection::Horizontal,
            action: GestureAction::Workspace,
        });
        assert_eq!(bindings(&config)[0].action, GestureAction::Workspace);
    }
    #[test]
    fn thresholds_reversal_clamping_and_cancellation() {
        let mut recognizer = Recognizer::default();
        assert_eq!(recognizer.update(-7.0, 0.0, 1000.0), 0.0);
        assert_eq!(recognizer.update(-1.0, 0.0, 1000.0), -32.0);
        assert!(!recognizer.commits(1000.0, false));
        recognizer.update(-54.5, 0.0, 1000.0);
        assert!(recognizer.commits(1000.0, false));
        assert!(!recognizer.commits(1000.0, true));
        assert_eq!(recognizer.update(400.0, 0.0, 1000.0), 1000.0);
        assert_eq!(recognizer.update(-20.0, 0.0, 1000.0), 920.0);
        assert_eq!(recognizer.update(f64::NAN, 0.0, 1000.0), 920.0);
    }
    #[test]
    fn vertical_dominance_locks_out_horizontal_motion() {
        let mut recognizer = Recognizer::default();
        assert_eq!(recognizer.update(2.0, 10.0, 1000.0), 0.0);
        assert_eq!(recognizer.update(200.0, 0.0, 1000.0), 0.0);
        assert!(!recognizer.commits(1000.0, false));
        assert_eq!(recognizer.overview_visibility(800., false), None);
        recognizer.update(0., -60., 1000.);
        assert_eq!(recognizer.overview_visibility(800., false), Some(true));
        assert_eq!(recognizer.overview_visibility(800., true), None);
        recognizer.update(0., 100., 1000.);
        assert_eq!(recognizer.overview_visibility(800., false), Some(false));
        let mut diagonal = Recognizer::default();
        assert_eq!(diagonal.update(10.0, 10.0, 1000.0), 0.0);
        assert_eq!(diagonal.update(5.0, 0.0, 1000.0), 60.0);
    }

    #[test]
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn two_output_swipes_target_only_the_focused_output() {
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

        // Focus secondary (workspace index 1 -> ws2); primary displays ws1 (index 0).
        state.switch_workspace_immediate(1);
        assert!(!state.swipe_blocked());

        // -60.0 produces -240px = 25% of secondary's 960px width (would fail on 1280px).
        state.swipe_begin("pad".into(), 3, 1);
        state.swipe_update("pad", -60.0, 0.0, 2);
        let preview = state
            .gestures
            .transition
            .as_ref()
            .expect("secondary swipe transition");
        assert_eq!(preview.source, 1);
        assert_eq!(preview.target, 3);
        assert_eq!(preview.offset, -240.0);
        assert_eq!(preview.output.as_ref(), Some(&secondary));
        assert!(preview.matches_output(&secondary));
        assert!(!preview.matches_output(&primary));
        assert_eq!(state.output_for_workspace(3), Some(&secondary));

        state.swipe_end("pad", false, 3);
        assert_eq!(state.active_workspace, 3);
        assert_eq!(state.workspace_on_output(&primary), 0);
        assert_eq!(state.workspace_on_output(&secondary), 3);
        assert!(state.output_animating(&secondary));
        assert!(!state.output_animating(&primary));
        assert_eq!(state.output_for_workspace(1), Some(&secondary));
        assert!(state.workspace_motion.timer.is_some());

        let deadline = Instant::now() + Duration::from_secs(1);
        while state.gestures.transition.is_some() {
            assert!(Instant::now() < deadline);
            event_loop
                .dispatch(Duration::from_millis(20), &mut state)
                .unwrap();
        }
        assert!(state.workspace_motion.timer.is_none());
        assert!(!state.output_animating(&secondary));

        // Vertical swipe up/down opens/closes Overview using secondary's 600px height:
        // -38.0 -> 152px >= 25% of 600px (150px), whereas 25% of 800px is 200px.
        state.swipe_begin("pad".into(), 3, 4);
        state.swipe_update("pad", 0.0, -38.0, 5);
        state.swipe_end("pad", false, 6);
        assert!(state.overview_visible);

        // Horizontal swipe while Overview is open on secondary switches on release,
        // staying on the secondary output when swiping Previous from ws4.
        state.swipe_begin("pad".into(), 3, 7);
        state.swipe_update("pad", 60.0, 0.0, 8);
        assert!(state.gestures.transition.is_none());
        state.swipe_end("pad", false, 9);
        assert_eq!(state.active_workspace, 1);
        assert_eq!(state.workspace_on_output(&secondary), 1);
        assert_eq!(state.workspace_on_output(&primary), 0);

        state.swipe_begin("pad".into(), 3, 10);
        state.swipe_update("pad", 0.0, 38.0, 11);
        state.swipe_end("pad", false, 12);
        assert!(!state.overview_visible);
    }

    #[test]
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn reduced_motion_switches_workspaces_on_release_without_slide_or_timer() {
        use smithay::reexports::{calloop::EventLoop, wayland_server::Display};

        let mut event_loop = EventLoop::try_new().unwrap();
        let mut config = crate::config::RuntimeConfig::load().unwrap();
        config.reduced_motion = true;
        let mut state = Villain::new(&mut event_loop, Display::new().unwrap(), config);
        state.output_size = (1280, 800).into();

        state.swipe_begin("pad".into(), 3, 1);
        state.swipe_update("pad", -100.0, 0.0, 2);
        assert_eq!(state.active_workspace, 0);
        assert!(state.gestures.transition.is_none());
        assert!(state.workspace_motion.timer.is_none());
        state.swipe_end("pad", false, 3);
        assert_eq!(state.active_workspace, 1);
        assert!(state.gestures.transition.is_none());
        assert!(state.workspace_motion.timer.is_none());

        state.swipe_begin("pad".into(), 3, 4);
        state.swipe_update("pad", -50.0, 0.0, 5);
        state.swipe_end("pad", false, 6);
        assert_eq!(state.active_workspace, 1);
        assert!(state.gestures.transition.is_none());
        assert!(state.workspace_motion.timer.is_none());

        state.swipe_begin("pad".into(), 3, 7);
        state.swipe_update("pad", -100.0, 0.0, 8);
        state.swipe_end("pad", true, 9);
        assert_eq!(state.active_workspace, 1);
        assert!(state.gestures.transition.is_none());
        assert!(state.workspace_motion.timer.is_none());

        state.swipe_begin("pad".into(), 3, 10);
        state.swipe_update("pad", 0.0, -60.0, 11);
        state.swipe_end("pad", false, 12);
        assert!(state.overview_visible);

        state.swipe_begin("pad".into(), 3, 13);
        state.swipe_update("pad", 0.0, 100.0, 14);
        state.swipe_end("pad", false, 15);
        assert!(!state.overview_visible);
    }
}
