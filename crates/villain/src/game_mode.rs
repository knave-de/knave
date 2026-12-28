//! Game Mode policy and Smithay frame-pacing/content protocols.
//!
//! Owns `wp_fifo_v1`, `wp_commit_timing_v1`, `wp_content_type_v1`, and
//! `wp_alpha_modifier_v1` alongside the runtime Game Mode toggle and policy
//! used by VRR and tearing control.

use std::time::Duration;

use knave_config::GameModePolicy;
use smithay::{
    desktop::Window,
    output::Output,
    reexports::{
        wayland_protocols::wp::content_type::v1::server::wp_content_type_v1,
        wayland_server::{DisplayHandle, protocol::wl_surface::WlSurface},
    },
    utils::{Clock, Monotonic, Time},
    wayland::{
        alpha_modifier::AlphaModifierState,
        commit_timing::{CommitTimerBarrierStateUserData, CommitTimingManagerState},
        compositor::{self, TraversalAction, with_states, with_surface_tree_downward},
        content_type::{ContentTypeState, ContentTypeSurfaceCachedState},
        fifo::{FifoBarrierCachedState, FifoManagerState},
    },
};

use crate::state::Villain;

/// Far-future deadline used to release commit-timer barriers immediately when
/// a surface is hidden, covered, or frame pacing is disabled.
const FLUSH_DEADLINE_SECS: u64 = 1 << 32;

/// Compositor-owned Game Mode state and frame/presentation protocol globals.
pub(crate) struct GameModeState {
    #[allow(dead_code)]
    fifo: FifoManagerState,
    #[allow(dead_code)]
    commit_timing: CommitTimingManagerState,
    #[allow(dead_code)]
    content_type: ContentTypeState,
    #[allow(dead_code)]
    alpha_modifier: AlphaModifierState,
    /// Runtime override set via IPC (`None` follows `[compositor.game_mode].mode`).
    runtime_override: Option<bool>,
}

impl GameModeState {
    /// Register the four Game Mode Wayland globals for all clients, including
    /// sandboxed applications (such as Flatpak games).
    pub(crate) fn new(display: &DisplayHandle) -> Self {
        Self {
            fifo: FifoManagerState::new::<Villain>(display),
            commit_timing: CommitTimingManagerState::new::<Villain>(display),
            content_type: ContentTypeState::new::<Villain>(display),
            alpha_modifier: AlphaModifierState::new::<Villain>(display),
            runtime_override: None,
        }
    }

    pub(crate) fn set_override(&mut self, enabled: Option<bool>) {
        self.runtime_override = enabled;
    }

    pub(crate) fn runtime_override(&self) -> Option<bool> {
        self.runtime_override
    }
}

/// Returns the committed `wp_content_type_v1` hint for `states`.
fn content_type_from_states(states: &compositor::SurfaceData) -> wp_content_type_v1::Type {
    *states
        .cached_state
        .get::<ContentTypeSurfaceCachedState>()
        .current()
        .content_type()
}

/// Returns `true` when `surface` (or a subsurface in its tree) declares `game`.
pub(crate) fn surface_tree_is_game(surface: &WlSurface) -> bool {
    let is_game = std::cell::Cell::new(false);
    with_surface_tree_downward(
        surface,
        (),
        |_, _, _| {
            if is_game.get() {
                TraversalAction::SkipChildren
            } else {
                TraversalAction::DoChildren(())
            }
        },
        |_, states, _| {
            // `with_surface_tree_downward` already holds this surface's lock;
            // never re-enter `with_states` inside the callback.
            if !is_game.get() && content_type_from_states(states) == wp_content_type_v1::Type::Game
            {
                is_game.set(true);
            }
        },
        |_, _, _| true,
    );
    is_game.get()
}

/// Drain `wp_fifo_v1` and `wp_commit_timing_v1` barriers on a surface tree.
///
/// When `flush_all` is `true` (for occluded/hidden surfaces or when frame
/// pacing is disabled), every queued commit-timer barrier is released so the
/// client cannot stall waiting for a hidden surface to be presented.
/// Returns `true` if any barrier was signaled or a future timer deadline remains.
pub(crate) fn drain_surface_tree_barriers(
    surface: &WlSurface,
    deadline: Time<Monotonic>,
    flush_all: bool,
) -> (bool, bool) {
    let signaled_any = std::cell::Cell::new(false);
    let has_future_deadline = std::cell::Cell::new(false);
    let effective_deadline = if flush_all {
        Time::from(Duration::from_secs(FLUSH_DEADLINE_SECS))
    } else {
        deadline
    };
    with_surface_tree_downward(
        surface,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |_, states, _| {
            let (fifo_signaled, timer_signaled, future_pending) =
                drain_single_surface_barriers(states, effective_deadline);
            if fifo_signaled || timer_signaled {
                signaled_any.set(true);
            }
            if future_pending {
                has_future_deadline.set(true);
            }
        },
        |_, _, _| true,
    );
    (signaled_any.get(), has_future_deadline.get())
}

fn drain_single_surface_barriers(
    states: &compositor::SurfaceData,
    deadline: Time<Monotonic>,
) -> (bool, bool, bool) {
    let mut fifo_signaled = false;
    let mut timer_signaled = false;
    let mut future_pending = false;

    if let Some(barrier) = states
        .cached_state
        .get::<FifoBarrierCachedState>()
        .current()
        .barrier
        .take()
    {
        barrier.signal();
        fifo_signaled = true;
    }
    if let Some(timer_state) = states.data_map.get::<CommitTimerBarrierStateUserData>()
        && let Ok(mut guard) = timer_state.lock()
    {
        timer_signaled = guard.signal_until(deadline);
        future_pending = guard.next_deadline().is_some();
    }

    (fifo_signaled, timer_signaled, future_pending)
}

/// Returns `true` when `surface` currently has an unsignaled FIFO or timer barrier.
pub(crate) fn surface_has_pending_barrier(surface: &WlSurface) -> bool {
    let mut pending = false;
    with_states(surface, |states| {
        if states
            .cached_state
            .get::<FifoBarrierCachedState>()
            .current()
            .barrier
            .is_some()
        {
            pending = true;
        }
        if !pending
            && let Some(timer_state) = states.data_map.get::<CommitTimerBarrierStateUserData>()
            && let Ok(guard) = timer_state.lock()
        {
            pending = guard.next_deadline().is_some();
        }
    });
    pending
}

impl Villain {
    /// Returns the active fullscreen window on `output`, if any.
    pub(crate) fn fullscreen_window_on_output(&self, output: &Output) -> Option<&Window> {
        if self.session_lock.active || self.overview_visible {
            return None;
        }
        let workspace = self.workspace_on_output(output);
        self.fullscreen_window_on_workspace(workspace)
    }

    /// Returns `true` when `output` currently shows a fullscreen window marked
    /// with `wp_content_type_v1::Type::Game`.
    pub(crate) fn output_has_fullscreen_game(&self, output: &Output) -> bool {
        self.fullscreen_window_on_output(output)
            .and_then(|window| window.toplevel().map(|t| t.wl_surface().clone()))
            .is_some_and(|surface| surface_tree_is_game(&surface))
    }

    /// Returns whether Game Mode is currently active on `output`.
    pub(crate) fn game_mode_active_on_output(&self, output: &Output) -> bool {
        if let Some(enabled) = self.game_mode.runtime_override() {
            return enabled;
        }
        match self.config.game_mode.mode {
            GameModePolicy::Off => false,
            GameModePolicy::On => true,
            GameModePolicy::Auto => self.output_has_fullscreen_game(output),
        }
    }

    /// Returns whether Game Mode is active globally (ignoring per-output auto checks).
    pub(crate) fn game_mode_enabled_for_toggle(&self) -> bool {
        self.game_mode
            .runtime_override()
            .unwrap_or(self.config.game_mode.mode == GameModePolicy::On)
    }

    /// Set the runtime Game Mode override (`None` restores `[compositor.game_mode].mode`).
    pub(crate) fn set_game_mode(&mut self, enabled: Option<bool>) {
        self.game_mode.set_override(enabled);
        tracing::info!(?enabled, "updated Game Mode override");
        self.desktop_state_dirty = true;
        self.request_repaint();
    }

    /// Drain FIFO and commit-timing barriers for visible windows and flush
    /// barriers for hidden/occluded surfaces so clients never deadlock.
    /// Returns `true` if any future commit-timing deadline remains queued.
    pub(crate) fn drain_frame_barriers(&mut self, output: &Output) -> bool {
        let clock = Clock::<Monotonic>::new();
        let now = clock.now();
        let frame_pacing = self.config.game_mode.frame_pacing;
        let mut any_signaled = false;
        let mut any_future = false;

        let windows: Vec<(Window, bool)> = (0..self.workspaces.len())
            .flat_map(|index| {
                let ws_visible = !self.session_lock.active
                    && (self.visible_workspaces().any(|v| v == index)
                        || self.workspace_scene_visible(index)
                        || self.overview_workspace_live(index));
                self.workspace_all_windows(index)
                    .into_iter()
                    .map(move |(window, unhidden)| (window, ws_visible && unhidden))
            })
            .collect();

        for (window, is_visible) in windows {
            let Some(surface) = window.toplevel().map(|t| t.wl_surface().clone()) else {
                continue;
            };
            let flush_all = !is_visible || !frame_pacing;
            let (signaled, future) = drain_surface_tree_barriers(&surface, now, flush_all);
            any_signaled |= signaled;
            any_future |= future;
        }

        // Release barriers on mapped/unmapped layer surfaces too.
        let layers: Vec<(WlSurface, bool)> = self
            .shell_surfaces
            .iter()
            .map(|entry| (entry.layer.wl_surface().clone(), entry.mapped))
            .collect();
        for (surface, mapped) in layers {
            let flush_all = !mapped || !frame_pacing;
            let (signaled, future) = drain_surface_tree_barriers(&surface, now, flush_all);
            any_signaled |= signaled;
            any_future |= future;
        }

        if any_signaled {
            self.request_repaint();
        }
        let _ = output;
        any_future
    }

    /// On commit, release barriers immediately for surfaces that are disabled
    /// or not currently paced, and wake the frame clock when a barrier awaits
    /// presentation.
    pub(crate) fn on_game_mode_surface_commit(&mut self, surface: &WlSurface) {
        if !surface_has_pending_barrier(surface) {
            return;
        }
        if !self.config.game_mode.frame_pacing {
            let now = Clock::<Monotonic>::new().now();
            let (signaled, _) = drain_surface_tree_barriers(surface, now, true);
            if signaled {
                self.request_repaint();
            }
            return;
        }
        let root = std::iter::successors(Some(surface.clone()), compositor::get_parent)
            .last()
            .unwrap();
        let output = self
            .window_for_surface(&root)
            .and_then(|window| self.workspace_for_window(&window))
            .and_then(|index| self.output_for_workspace(index))
            .or_else(|| self.space.outputs().next())
            .cloned();
        if let Some(output) = output {
            self.schedule_frame_callbacks(&output);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_mode_policy_strings_round_trip() {
        assert_eq!(GameModePolicy::Off.as_str(), "off");
        assert_eq!(GameModePolicy::Auto.as_str(), "auto");
        assert_eq!(GameModePolicy::On.as_str(), "on");
    }
}
