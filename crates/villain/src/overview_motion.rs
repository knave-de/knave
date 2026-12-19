//! Overview presentation motion: the desktop zooming into Overview and the
//! carousel sliding between workspaces. Visibility, Shell pane geometry and
//! workspace activation keep their owners; this only decides where existing
//! panes are drawn while they settle.
use crate::{motion::Tween, state::Villain};
use knave_desktop_api::OverviewPane;
use smithay::{
    output::Output,
    utils::{Logical, Rectangle, Size},
};
use std::time::{Duration, Instant};

pub(crate) const REVEAL: Duration = Duration::from_millis(220);
const SLIDE: Duration = Duration::from_millis(200);
/// Matches the Shell carousel spacing for workspaces that enter without a previous card.
const CAROUSEL_GAP: f64 = 24.0;

pub(crate) type Rect = Rectangle<f64, Logical>;

#[derive(Clone, Copy, Debug)]
enum Progress {
    /// Overview was requested; the zoom starts once Shell supplies its panes.
    Held(f64),
    /// A swipe owns the progress until release.
    Tracked(f64),
    Settling(Tween),
}
impl Progress {
    fn sample(&self, now: Instant) -> f64 {
        match self {
            Self::Held(value) | Self::Tracked(value) => *value,
            Self::Settling(tween) => tween.sample(now).value,
        }
    }
}

/// 0 is the plain desktop and 1 is the settled Overview.
pub(crate) struct Reveal {
    output: Output,
    /// Last main pane Shell supplied, kept so closing can zoom after Shell clears its panes.
    pane: Option<OverviewPane>,
    progress: Progress,
}

pub(crate) struct RevealFrame {
    pub output: Output,
    pub progress: f64,
    pub pane: Option<OverviewPane>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PaneFrame {
    pub workspace: usize,
    /// Texture size; the pane cache keeps one texture while `rect` moves.
    pub size: Size<i32, Logical>,
    pub corner_radius: u16,
    pub rect: Rect,
    pub alpha: f64,
}

#[derive(Clone, Debug, PartialEq)]
struct Track {
    workspace: usize,
    size: Size<i32, Logical>,
    corner_radius: u16,
    from: Rect,
    to: Rect,
    from_alpha: f64,
    to_alpha: f64,
}

#[derive(Clone, Copy, Debug)]
enum SlideProgress {
    /// A horizontal swipe owns the position until release.
    Tracked(f64),
    Settling(Tween),
}

struct Slide {
    output: Output,
    progress: SlideProgress,
    tracks: Vec<Track>,
    /// Direction of the swipe that is dragging the carousel; `true` is next.
    swipe: Option<bool>,
}
impl Slide {
    fn sample(&self, now: Instant) -> f64 {
        match self.progress {
            SlideProgress::Tracked(value) => value,
            SlideProgress::Settling(tween) => tween.sample(now).value,
        }
    }
}

#[derive(Default)]
pub(crate) struct OverviewMotion {
    reveal: Option<Reveal>,
    slide: Option<Slide>,
}

fn lerp(from: f64, to: f64, t: f64) -> f64 {
    from + (to - from) * t
}
pub(crate) fn lerp_rect(from: Rect, to: Rect, t: f64) -> Rect {
    Rectangle::new(
        (lerp(from.loc.x, to.loc.x, t), lerp(from.loc.y, to.loc.y, t)).into(),
        (
            lerp(from.size.w, to.size.w, t),
            lerp(from.size.h, to.size.h, t),
        )
            .into(),
    )
}
pub(crate) fn pane_rect(pane: &OverviewPane) -> Rect {
    Rectangle::new(
        (f64::from(pane.x), f64::from(pane.y)).into(),
        (f64::from(pane.width), f64::from(pane.height)).into(),
    )
}
fn pane_size(pane: &OverviewPane) -> Size<i32, Logical> {
    (
        i32::try_from(pane.width).unwrap_or(i32::MAX),
        i32::try_from(pane.height).unwrap_or(i32::MAX),
    )
        .into()
}
fn center_x(rect: Rect) -> f64 {
    rect.loc.x + rect.size.w / 2.0
}
/// Shell's selected carousel card is always its largest pane.
pub(crate) fn main_pane(panes: &[OverviewPane]) -> Option<&OverviewPane> {
    panes
        .iter()
        .max_by_key(|pane| u64::from(pane.width) * u64::from(pane.height))
}
fn workspace_index(pane: &OverviewPane) -> usize {
    (pane.workspace.0 as usize).saturating_sub(1)
}

/// Move every pane from where it is shown now to Shell's new layout. Panes that
/// only exist on one side slide with the selected workspace and fade.
fn plan_slide(old: &[PaneFrame], new: &[OverviewPane]) -> Vec<Track> {
    let mut used = vec![false; old.len()];
    let mut matched = vec![None; new.len()];
    // Unchanged panes such as the workspace strip stay put.
    for (index, pane) in new.iter().enumerate() {
        let rect = pane_rect(pane);
        if let Some(previous) = old.iter().enumerate().position(|(candidate, frame)| {
            !used[candidate] && frame.workspace == workspace_index(pane) && frame.rect == rect
        }) {
            used[previous] = true;
            matched[index] = Some(previous);
        }
    }
    let mut pairs = Vec::new();
    for (index, pane) in new.iter().enumerate() {
        if matched[index].is_some() {
            continue;
        }
        for (previous, frame) in old.iter().enumerate() {
            if !used[previous] && frame.workspace == workspace_index(pane) {
                let distance = (center_x(frame.rect) - center_x(pane_rect(pane))).abs()
                    + (frame.rect.loc.y - f64::from(pane.y)).abs();
                pairs.push((distance, index, previous));
            }
        }
    }
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (_, index, previous) in pairs {
        if matched[index].is_none() && !used[previous] {
            used[previous] = true;
            matched[index] = Some(previous);
        }
    }

    let new_main = new
        .iter()
        .enumerate()
        .max_by_key(|(_, pane)| u64::from(pane.width) * u64::from(pane.height));
    let travel = new_main.map_or(0.0, |(index, pane)| match matched[index] {
        Some(previous) => center_x(pane_rect(pane)) - center_x(old[previous].rect),
        None => {
            let old_main = old.iter().filter(|frame| frame.alpha > 0.0).max_by(|a, b| {
                (a.rect.size.w * a.rect.size.h).total_cmp(&(b.rect.size.w * b.rect.size.h))
            });
            let step = f64::from(pane.width) + CAROUSEL_GAP;
            match old_main {
                Some(frame) if frame.workspace > workspace_index(pane) => step,
                _ => -step,
            }
        }
    });
    // Only cards in the carousel row travel; other panes such as the strip fade in place.
    let row = new_main.map(|(_, pane)| pane_rect(pane));
    let shifted = |rect: Rect, dx: f64| {
        let middle = rect.loc.y + rect.size.h / 2.0;
        if row.is_some_and(|row| (row.loc.y..=row.loc.y + row.size.h).contains(&middle)) {
            Rectangle::new((rect.loc.x + dx, rect.loc.y).into(), rect.size)
        } else {
            rect
        }
    };

    let mut tracks = Vec::with_capacity(new.len() + old.len());
    for (index, pane) in new.iter().enumerate() {
        let to = pane_rect(pane);
        let size = pane_size(pane);
        tracks.push(match matched[index] {
            Some(previous) => {
                let frame = &old[previous];
                Track {
                    workspace: frame.workspace,
                    // The settled card's texture, so the slide ends without a render.
                    size,
                    corner_radius: pane.corner_radius,
                    from: frame.rect,
                    to,
                    from_alpha: frame.alpha,
                    to_alpha: 1.0,
                }
            }
            None => Track {
                workspace: workspace_index(pane),
                size,
                corner_radius: pane.corner_radius,
                from: shifted(to, -travel),
                to,
                from_alpha: 0.0,
                to_alpha: 1.0,
            },
        });
    }
    for (previous, frame) in old.iter().enumerate() {
        if !used[previous] && frame.alpha > 0.0 {
            tracks.push(Track {
                workspace: frame.workspace,
                size: frame.size,
                corner_radius: frame.corner_radius,
                from: frame.rect,
                to: shifted(frame.rect, travel),
                from_alpha: frame.alpha,
                to_alpha: 0.0,
            });
        }
    }
    tracks
}

/// Swipe preview: every card in the carousel row heads for its neighbour's
/// slot in the direction of travel, and the card leaving the row fades out.
/// Shell's real layout replaces these goals once the switch lands.
fn plan_drag(panes: &[OverviewPane], next: bool) -> Vec<Track> {
    let Some(main) = main_pane(panes) else {
        return Vec::new();
    };
    let row = pane_rect(main);
    let in_row = |rect: Rect| {
        let middle = rect.loc.y + rect.size.h / 2.0;
        (row.loc.y..=row.loc.y + row.size.h).contains(&middle)
    };
    let mut slots: Vec<Rect> = panes
        .iter()
        .map(pane_rect)
        .filter(|rect| in_row(*rect))
        .collect();
    slots.sort_by(|a, b| center_x(*a).total_cmp(&center_x(*b)));
    let step = f64::from(main.width) + CAROUSEL_GAP;
    panes
        .iter()
        .map(|pane| {
            let from = pane_rect(pane);
            let slot = in_row(from)
                .then(|| slots.iter().position(|slot| *slot == from))
                .flatten();
            let (to, to_alpha) = match slot {
                None => (from, 1.0),
                Some(index) => {
                    let goal = if next {
                        index.checked_sub(1)
                    } else {
                        Some(index + 1).filter(|goal| *goal < slots.len())
                    };
                    match goal {
                        Some(goal) => (slots[goal], 1.0),
                        None => {
                            let dx = if next { -step } else { step };
                            (
                                Rectangle::new((from.loc.x + dx, from.loc.y).into(), from.size),
                                0.0,
                            )
                        }
                    }
                }
            };
            Track {
                workspace: workspace_index(pane),
                size: pane_size(pane),
                corner_radius: pane.corner_radius,
                from,
                to,
                from_alpha: 1.0,
                to_alpha,
            }
        })
        .collect()
}

impl OverviewMotion {
    pub fn active(&self) -> bool {
        self.reveal.is_some() || self.slide.is_some()
    }
    /// Motion the shared refresh timer must advance; held and tracked reveals wait for input.
    pub fn timed(&self) -> bool {
        self.slide
            .as_ref()
            .is_some_and(|slide| matches!(slide.progress, SlideProgress::Settling(_)))
            || self
                .reveal
                .as_ref()
                .is_some_and(|reveal| matches!(reveal.progress, Progress::Settling(_)))
    }
    pub(crate) fn clear(&mut self) {
        self.reveal = None;
        self.slide = None;
    }
    pub(crate) fn output(&self) -> Option<&Output> {
        self.reveal
            .as_ref()
            .map(|reveal| &reveal.output)
            .or_else(|| self.slide.as_ref().map(|slide| &slide.output))
    }
    pub(crate) fn reveal_progress(&self, now: Instant) -> Option<f64> {
        self.reveal
            .as_ref()
            .map(|reveal| reveal.progress.sample(now))
    }
    pub(crate) fn reveal_pane(&self) -> Option<&OverviewPane> {
        self.reveal.as_ref().and_then(|reveal| reveal.pane.as_ref())
    }
    pub(crate) fn tracked(&self) -> bool {
        self.reveal
            .as_ref()
            .is_some_and(|reveal| matches!(reveal.progress, Progress::Tracked(_)))
    }
    /// A held reveal at the plain desktop draws nothing special yet.
    pub(crate) fn reveal_frame(&self, now: Instant) -> Option<RevealFrame> {
        let reveal = self.reveal.as_ref()?;
        if matches!(reveal.progress, Progress::Held(value) if value <= 0.0) {
            return None;
        }
        Some(RevealFrame {
            output: reveal.output.clone(),
            progress: reveal.progress.sample(now).clamp(0.0, 1.0),
            pane: reveal.pane.clone(),
        })
    }
    pub(crate) fn reveal_covers(&self, output: &Output, now: Instant) -> bool {
        self.reveal_frame(now)
            .is_some_and(|frame| &frame.output == output)
    }
    pub(crate) fn slide_frames(&self, output: &Output, now: Instant) -> Option<Vec<PaneFrame>> {
        let slide = self
            .slide
            .as_ref()
            .filter(|slide| &slide.output == output)?;
        let t = slide.sample(now);
        Some(
            slide
                .tracks
                .iter()
                .map(|track| PaneFrame {
                    workspace: track.workspace,
                    size: track.size,
                    corner_radius: track.corner_radius,
                    rect: lerp_rect(track.from, track.to, t),
                    alpha: lerp(track.from_alpha, track.to_alpha, t),
                })
                .collect(),
        )
    }
    fn start_reveal(&mut self, output: Output, pane: Option<OverviewPane>, progress: Progress) {
        self.slide = None;
        self.reveal = Some(Reveal {
            output,
            pane,
            progress,
        });
    }
    fn settle(&mut self, goal: f64, now: Instant) -> bool {
        let Some(reveal) = &mut self.reveal else {
            return false;
        };
        let from = reveal.progress.sample(now);
        reveal.progress = Progress::Settling(Tween::new(from, goal, now, REVEAL));
        true
    }
    fn track(&mut self, progress: f64) -> bool {
        let Some(reveal) = &mut self.reveal else {
            return false;
        };
        reveal.progress = Progress::Tracked(progress.clamp(0.0, 1.0));
        true
    }
    /// Shell supplied new panes. Returns whether a held reveal started.
    fn panes_committed(&mut self, main: Option<&OverviewPane>, now: Instant) -> bool {
        let Some(reveal) = &mut self.reveal else {
            return false;
        };
        if let Some(main) = main {
            reveal.pane = Some(main.clone());
        }
        if let Progress::Held(from) = reveal.progress {
            reveal.progress = Progress::Settling(Tween::new(from, 1.0, now, REVEAL));
            return true;
        }
        false
    }
    /// Returns whether anything visible moved.
    pub(crate) fn advance(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if let Some(slide) = &mut self.slide
            && let SlideProgress::Settling(tween) = slide.progress
        {
            changed = true;
            let sample = tween.sample(now);
            if sample.finished {
                if slide.swipe.is_some() {
                    // A committed drag holds its predicted layout until Shell's arrives.
                    slide.progress = SlideProgress::Tracked(sample.value);
                } else {
                    self.slide = None;
                }
            }
        }
        if let Some(reveal) = &self.reveal
            && let Progress::Settling(tween) = reveal.progress
        {
            changed = true;
            if tween.sample(now).finished {
                self.reveal = None;
            }
        }
        changed
    }
}

impl Villain {
    pub(crate) fn overview_motion_blocked(&self) -> bool {
        self.config.reduced_motion
            || (self.winit.is_none() && self.tty.is_none())
            || self.screenshot.intercepting_pointer()
            || !self.host_focused
            || self.tty.as_ref().is_some_and(|tty| !tty.is_active())
    }
    /// The output whose Overview composition is drawn, including while it zooms closed.
    pub(crate) fn overview_render_output(&self) -> Option<&Output> {
        self.overview_motion
            .reveal_frame(Instant::now())
            .and_then(|frame| self.space.outputs().find(|output| **output == frame.output))
            .or_else(|| self.overview_output())
    }
    /// Start zooming toward the new visibility. `from` continues an interrupted reveal.
    pub(crate) fn start_overview_reveal(
        &mut self,
        visible: bool,
        from: Option<f64>,
        pane: Option<OverviewPane>,
    ) {
        if self.overview_motion_blocked() {
            return;
        }
        let Some(output) = self.overview_output().cloned() else {
            return;
        };
        let now = Instant::now();
        let progress = if visible {
            Progress::Held(from.unwrap_or(0.0))
        } else {
            // Nothing to zoom out of when Overview never appeared.
            if pane.is_none() && from.is_none() {
                return;
            }
            Progress::Settling(Tween::new(from.unwrap_or(1.0), 0.0, now, REVEAL))
        };
        self.overview_motion.start_reveal(output, pane, progress);
        if visible && self.overview_mapped() {
            let main = main_pane(&self.overview_panes).cloned();
            self.overview_motion.panes_committed(main.as_ref(), now);
        }
        self.request_repaint();
        self.schedule_motion_tick();
    }
    /// A downward swipe in Overview previews closing before Overview is hidden.
    pub(crate) fn begin_tracked_overview_close(&mut self) -> bool {
        if self.overview_motion_blocked() || !self.overview_mapped() {
            return false;
        }
        let Some(output) = self.overview_output().cloned() else {
            return false;
        };
        let pane = main_pane(&self.overview_panes).cloned();
        self.overview_motion
            .start_reveal(output, pane, Progress::Tracked(1.0));
        self.request_repaint();
        true
    }
    pub(crate) fn track_overview_reveal(&mut self, progress: f64) {
        if self.overview_motion.track(progress) {
            self.request_repaint();
        }
    }
    pub(crate) fn settle_overview_reveal(&mut self, goal: f64) {
        if self.overview_motion.settle(goal, Instant::now()) {
            self.request_repaint();
            self.schedule_motion_tick();
        }
    }
    /// A swipe that stops without a decision returns to the current visibility.
    pub(crate) fn release_tracked_overview_reveal(&mut self) {
        if self.overview_motion.tracked() {
            self.settle_overview_reveal(if self.overview_visible { 1.0 } else { 0.0 });
        }
    }
    /// Called after the Overview layer commits; `previous` holds panes it replaced.
    pub(crate) fn overview_panes_committed(
        &mut self,
        was_mapped: bool,
        previous: Option<Vec<OverviewPane>>,
    ) {
        let now = Instant::now();
        if self.overview_motion.reveal.is_some() {
            let main = main_pane(&self.overview_panes).cloned();
            if self.overview_visible && self.overview_motion.panes_committed(main.as_ref(), now) {
                self.schedule_motion_tick();
            }
            self.request_repaint();
            return;
        }
        let Some(previous) = previous else {
            return;
        };
        if !was_mapped || !self.overview_visible || self.overview_motion_blocked() {
            return;
        }
        let Some(output) = self.overview_output().cloned() else {
            return;
        };
        let dragging = self
            .overview_motion
            .slide
            .as_ref()
            .is_some_and(|slide| slide.swipe.is_some());
        let sliding = self.overview_motion.slide.is_some();
        let switched = main_pane(&previous).map(|pane| pane.workspace)
            != main_pane(&self.overview_panes).map(|pane| pane.workspace);
        // A drag keeps its own goals until its switch arrives.
        if (!switched && !sliding) || (dragging && !switched) {
            return;
        }
        let shown = self
            .overview_motion
            .slide_frames(&output, now)
            .unwrap_or_else(|| {
                previous
                    .iter()
                    .map(|pane| PaneFrame {
                        workspace: workspace_index(pane),
                        size: pane_size(pane),
                        corner_radius: pane.corner_radius,
                        rect: pane_rect(pane),
                        alpha: 1.0,
                    })
                    .collect()
            });
        let tracks = plan_slide(&shown, &self.overview_panes);
        self.overview_motion.slide = Some(Slide {
            output,
            progress: SlideProgress::Settling(Tween::new(0.0, 1.0, now, SLIDE)),
            tracks,
            swipe: None,
        });
        self.request_repaint();
        self.schedule_motion_tick();
    }
    /// Move the carousel with a horizontal swipe in Overview. `progress` is
    /// the fraction of the way to the neighbouring workspace.
    pub(crate) fn track_overview_carousel(&mut self, next: bool, progress: f64) {
        if self.overview_motion_blocked()
            || self.overview_motion.reveal.is_some()
            || !self.overview_mapped()
        {
            return;
        }
        let Some(output) = self.overview_output().cloned() else {
            return;
        };
        let progress = progress.clamp(0.0, 1.0);
        match &mut self.overview_motion.slide {
            Some(slide) if slide.swipe == Some(next) => {
                slide.progress = SlideProgress::Tracked(progress);
            }
            slide => {
                *slide = Some(Slide {
                    output,
                    progress: SlideProgress::Tracked(progress),
                    tracks: plan_drag(&self.overview_panes, next),
                    swipe: Some(next),
                });
            }
        }
        self.request_repaint();
    }
    /// Finish a dragged carousel: on toward the switch, or back to rest.
    pub(crate) fn settle_overview_carousel(&mut self, commit: bool) {
        let now = Instant::now();
        let Some(slide) = &mut self.overview_motion.slide else {
            return;
        };
        let SlideProgress::Tracked(from) = slide.progress else {
            return;
        };
        let goal = if commit { 1.0 } else { 0.0 };
        slide.progress = SlideProgress::Settling(Tween::new(from, goal, now, SLIDE));
        // Keep the drag marker until Shell's layout arrives so a pane commit
        // in between does not restart the motion from the old layout.
        if !commit {
            slide.swipe = None;
        }
        self.request_repaint();
        self.schedule_motion_tick();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use knave_desktop_api::WorkspaceId;

    fn pane(workspace: u32, x: i32, y: i32, width: u32, height: u32) -> OverviewPane {
        OverviewPane {
            workspace: WorkspaceId(workspace),
            x,
            y,
            width,
            height,
            corner_radius: 12,
        }
    }
    fn shown(panes: &[OverviewPane]) -> Vec<PaneFrame> {
        panes
            .iter()
            .map(|pane| PaneFrame {
                workspace: workspace_index(pane),
                size: pane_size(pane),
                corner_radius: pane.corner_radius,
                rect: pane_rect(pane),
                alpha: 1.0,
            })
            .collect()
    }

    #[test]
    fn carousel_switch_slides_cards_and_keeps_the_strip_still() {
        // Strip thumbnails for 1..=3, selected 1 with side card 2.
        let strip = [
            pane(1, 100, 10, 80, 45),
            pane(2, 200, 10, 80, 45),
            pane(3, 300, 10, 80, 45),
        ];
        let mut before = strip.to_vec();
        before.extend([pane(2, 1100, 230, 880, 495), pane(1, 128, 170, 1024, 576)]);
        let mut after = strip.to_vec();
        after.extend([
            pane(1, -800, 230, 880, 495),
            pane(3, 1100, 230, 880, 495),
            pane(2, 128, 170, 1024, 576),
        ]);
        let tracks = plan_slide(&shown(&before), &after);
        assert_eq!(tracks.len(), 6);
        for track in &tracks[..3] {
            assert_eq!(track.from, track.to, "strip pane moved");
        }
        let selected = &tracks[5];
        assert_eq!(selected.workspace, 1);
        assert_eq!(selected.from, pane_rect(&before[3]));
        assert_eq!(selected.to, pane_rect(&after[5]));
        assert_eq!(
            selected.size,
            (1024, 576).into(),
            "uses the settled card texture"
        );
        let previous = &tracks[3];
        assert_eq!(previous.workspace, 0);
        assert_eq!(previous.from, pane_rect(&before[4]));
        // Workspace 3 enters from the right by the selected card's travel.
        let entering = &tracks[4];
        assert_eq!(entering.workspace, 2);
        assert_eq!((entering.from_alpha, entering.to_alpha), (0.0, 1.0));
        assert!(entering.from.loc.x > entering.to.loc.x);
    }

    #[test]
    fn jumping_to_an_unseen_workspace_slides_by_one_card_and_fades_the_old_one() {
        let before = [pane(1, 128, 170, 1024, 576)];
        let after = [pane(5, 128, 170, 1024, 576)];
        let tracks = plan_slide(&shown(&before), &after);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].from.loc.x, 128.0 + 1024.0 + CAROUSEL_GAP);
        assert_eq!(tracks[1].to.loc.x, 128.0 - 1024.0 - CAROUSEL_GAP);
        assert_eq!(tracks[1].to_alpha, 0.0);
        let back = plan_slide(&shown(&after), &before);
        assert!(back[0].from.loc.x < back[0].to.loc.x);
    }

    #[test]
    fn dragging_moves_row_cards_to_neighbour_slots_and_keeps_the_strip() {
        let panes = [
            pane(2, 200, 10, 80, 45),
            pane(1, -800, 230, 880, 495),
            pane(3, 1100, 230, 880, 495),
            pane(2, 128, 170, 1024, 576),
        ];
        let next = plan_drag(&panes, true);
        assert_eq!(next[0].from, next[0].to, "strip thumbnail stays");
        assert_eq!(next[3].to, pane_rect(&panes[1]), "selected card heads left");
        assert_eq!(
            next[2].to,
            pane_rect(&panes[3]),
            "next card grows into the middle"
        );
        assert_eq!(next[1].to_alpha, 0.0, "leftmost card leaves the row");
        let previous = plan_drag(&panes, false);
        assert_eq!(previous[1].to, pane_rect(&panes[3]));
        assert_eq!(previous[2].to_alpha, 0.0);
    }

    #[test]
    fn strip_thumbnails_outside_the_carousel_row_fade_in_place() {
        let before = [pane(1, 100, 10, 80, 45), pane(1, 128, 170, 1024, 576)];
        let after = [
            pane(1, 100, 10, 80, 45),
            pane(2, 200, 10, 80, 45),
            pane(2, 128, 170, 1024, 576),
        ];
        let tracks = plan_slide(&shown(&before), &after);
        let thumbnail = &tracks[1];
        assert_eq!(thumbnail.from, thumbnail.to);
        assert_eq!((thumbnail.from_alpha, thumbnail.to_alpha), (0.0, 1.0));
        assert_ne!(tracks[2].from, tracks[2].to, "carousel card slides");
    }

    #[test]
    fn reveal_holds_until_panes_then_settles_and_retires() {
        let now = Instant::now();
        let mut motion = OverviewMotion::default();
        let output = Output::new(
            "test".into(),
            smithay::output::PhysicalProperties {
                size: (0, 0).into(),
                subpixel: smithay::output::Subpixel::Unknown,
                make: "test".into(),
                model: "test".into(),
                serial_number: String::new(),
            },
        );
        motion.start_reveal(output.clone(), None, Progress::Held(0.0));
        assert!(motion.reveal_frame(now).is_none());
        assert!(!motion.timed());
        assert!(motion.panes_committed(Some(&pane(1, 0, 0, 10, 10)), now));
        assert!(motion.timed());
        let frame = motion.reveal_frame(now + REVEAL / 2).unwrap();
        assert!(frame.progress > 0.5 && frame.progress < 1.0);
        assert!(frame.pane.is_some());
        assert!(motion.track(2.0));
        assert_eq!(motion.reveal_progress(now), Some(1.0));
        assert!(!motion.timed());
        motion.settle(0.0, now);
        motion.advance(now + REVEAL);
        assert!(!motion.active());
    }
}
