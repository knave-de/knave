//! Central imperative command interface for compositor state changes.

use std::{fmt, io};

use knave_desktop_api::{
    DesktopCommand, MasterPosition, OverviewWindowAction, ResizeEdge, ShellPanel, WindowId,
    WindowTarget, WorkspaceId,
};

use crate::{state::Villain, workspace_navigation::Direction};

pub use knave_desktop_api::{
    CardinalDirection as FocusDirection, FocusCycleDirection as FocusCycleStep,
};

fn validate_master_delta(delta: i16) -> Result<(), DispatchError> {
    if delta == 0 || !(-80..=80).contains(&delta) {
        return Err(DispatchError::Interaction(
            "resize-master change must be -80..-1 or 1..80",
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub enum Dispatch {
    Lock,
    PlacePanel(ShellPanel, String),
    SetNightLight(Option<u16>),
    SetGameMode(Option<bool>),
    ToggleGameMode,
    ToggleFloatingFocused,
    ControlOverviewWindow(WindowId, OverviewWindowAction),
    MoveOverviewWindowToWorkspace {
        window: WindowId,
        source: WorkspaceId,
        destination: WorkspaceId,
    },
    MoveWindow(WindowTarget),
    ResizeWindow(WindowTarget, Option<ResizeEdge>),
    ReloadConfig,
    ResizeMaster(i16),
    ResetMaster,
    SetMasterPosition(MasterPosition),
    CycleMasterPosition(FocusCycleStep),
    PromoteMaster,
    ResetLayout,
    CloseFocused,
    MinimizeFocused,
    MaximizeFocused,
    UnmaximizeFocused,
    ToggleMaximizeFocused,
    RestoreLastMinimized,
    FocusWorkspace(usize),
    MoveFocusedToWorkspace(usize),
    MoveFocusedToNextMonitor,
    MoveFocusedToPreviousMonitor,
    FocusNextMonitor,
    FocusPreviousMonitor,
    PreviousWorkspace,
    LastWorkspace,
    NextWorkspace,
    FocusWindow(WindowId),
    RestoreWindow(WindowId),
    FocusCycle(FocusCycleStep),
    FocusDirection(FocusDirection),
    MoveDirection(FocusDirection),
    Spawn(Vec<String>),
    Quit,
    ToggleOverview,
    SetOverviewVisible(bool),
    Screenshot {
        mode: crate::screenshot::ScreenshotMode,
        clipboard: bool,
    },
    GlobalShortcutActivated {
        app_id: String,
        session_handle: String,
        shortcut_id: String,
    },
    GlobalShortcutDeactivated {
        app_id: String,
        session_handle: String,
        shortcut_id: String,
    },
}

impl From<DesktopCommand> for Dispatch {
    fn from(request: DesktopCommand) -> Self {
        match request {
            DesktopCommand::Screenshot { mode, destination } => Self::Screenshot {
                mode,
                clipboard: destination == knave_desktop_api::ScreenshotDestination::Clipboard,
            },
            DesktopCommand::MoveFocusedToWorkspace { workspace } => {
                Self::MoveFocusedToWorkspace(workspace.0 as usize)
            }
            DesktopCommand::MoveFocusedToNextMonitor => Self::MoveFocusedToNextMonitor,
            DesktopCommand::MoveFocusedToPreviousMonitor => Self::MoveFocusedToPreviousMonitor,
            DesktopCommand::FocusNextMonitor => Self::FocusNextMonitor,
            DesktopCommand::FocusPreviousMonitor => Self::FocusPreviousMonitor,
            DesktopCommand::ResizeMaster { delta } => Self::ResizeMaster(delta),
            DesktopCommand::SetMasterPosition { position } => Self::SetMasterPosition(position),
            DesktopCommand::CycleMasterPosition { direction } => {
                Self::CycleMasterPosition(direction)
            }
            DesktopCommand::PromoteMaster => Self::PromoteMaster,
            DesktopCommand::ResetLayout => Self::ResetLayout,
            DesktopCommand::ToggleOverview => Self::ToggleOverview,
            DesktopCommand::PreviousWorkspace => Self::PreviousWorkspace,
            DesktopCommand::NextWorkspace => Self::NextWorkspace,
            DesktopCommand::LastWorkspace => Self::LastWorkspace,
            DesktopCommand::ResetMaster => Self::ResetMaster,
            DesktopCommand::FocusCycle { direction } => Self::FocusCycle(direction),
            DesktopCommand::FocusDirection { direction } => Self::FocusDirection(direction),
            DesktopCommand::MoveDirection { direction } => Self::MoveDirection(direction),
            DesktopCommand::PlacePanel { panel, output } => Self::PlacePanel(panel, output),
            DesktopCommand::SetNightLight { temperature } => Self::SetNightLight(temperature),
            DesktopCommand::SetGameMode { enabled } => Self::SetGameMode(enabled),
            DesktopCommand::ToggleGameMode => Self::ToggleGameMode,
            DesktopCommand::ToggleFloatingFocused => Self::ToggleFloatingFocused,
            DesktopCommand::ControlOverviewWindow { window, control } => {
                Self::ControlOverviewWindow(window, control)
            }
            DesktopCommand::MoveOverviewWindowToWorkspace {
                window,
                source,
                destination,
            } => Self::MoveOverviewWindowToWorkspace {
                window,
                source,
                destination,
            },
            DesktopCommand::MoveWindow { target } => Self::MoveWindow(target),
            DesktopCommand::ResizeWindow { target, edge } => Self::ResizeWindow(target, edge),
            DesktopCommand::ReloadConfiguration => Self::ReloadConfig,
            DesktopCommand::CloseFocused => Self::CloseFocused,
            DesktopCommand::MaximizeFocused => Self::MaximizeFocused,
            DesktopCommand::UnmaximizeFocused => Self::UnmaximizeFocused,
            DesktopCommand::ToggleMaximizeFocused => Self::ToggleMaximizeFocused,
            DesktopCommand::MinimizeFocused => Self::MinimizeFocused,
            DesktopCommand::RestoreLastMinimized => Self::RestoreLastMinimized,
            DesktopCommand::FocusWorkspace { workspace } => {
                Self::FocusWorkspace(workspace.0 as usize)
            }
            DesktopCommand::FocusWindow { window } => Self::FocusWindow(window),
            DesktopCommand::RestoreWindow { window } => Self::RestoreWindow(window),
            DesktopCommand::Spawn { argv } => Self::Spawn(argv),
            DesktopCommand::Lock => Self::Lock,
            DesktopCommand::Quit => Self::Quit,
            DesktopCommand::SetOverviewVisible { visible } => Self::SetOverviewVisible(visible),
        }
    }
}

#[derive(Debug)]
pub enum DispatchError {
    Interaction(&'static str),
    Config(String),
    NoFocusedWindow,
    NoMinimizedWindow,
    InvalidWorkspace(usize),
    UnknownWindow(WindowId),
    MinimizedWindow(WindowId),
    EmptyCommand,
    Spawn(io::Error),
    Screenshot(String),
}

impl fmt::Display for DispatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Interaction(message) => formatter.write_str(message),
            Self::Config(error) => write!(formatter, "configuration reload failed: {error}"),
            Self::NoFocusedWindow => write!(formatter, "no window is focused"),
            Self::NoMinimizedWindow => write!(formatter, "no minimized window to restore"),
            Self::InvalidWorkspace(workspace) => {
                write!(formatter, "workspace {workspace} does not exist")
            }
            Self::UnknownWindow(window) => write!(formatter, "window {} does not exist", window.0),
            Self::MinimizedWindow(window) => {
                write!(
                    formatter,
                    "window {} is minimized; restore it first",
                    window.0
                )
            }
            Self::EmptyCommand => write!(formatter, "spawn command is empty"),
            Self::Spawn(error) => write!(formatter, "could not spawn command: {error}"),
            Self::Screenshot(error) => write!(formatter, "screenshot failed: {error}"),
        }
    }
}

impl std::error::Error for DispatchError {}

impl Villain {
    /// Validate an Overview drop against current state before reusing the
    /// keyboard move core; the Shell's snapshot may be older than this state.
    fn move_overview_window(
        &mut self,
        id: WindowId,
        source: WorkspaceId,
        destination: WorkspaceId,
    ) -> Result<(), DispatchError> {
        if !self.overview_visible {
            return Err(DispatchError::Interaction("overview is closed"));
        }
        if source.0 as usize != self.active_workspace + 1 {
            return Err(DispatchError::Interaction(
                "source workspace is no longer shown in overview",
            ));
        }
        let target = (destination.0 as usize)
            .checked_sub(1)
            .filter(|index| *index < self.workspaces.len())
            .ok_or(DispatchError::InvalidWorkspace(destination.0 as usize))?;
        if target == self.active_workspace {
            return Err(DispatchError::Interaction(
                "window is already on that workspace",
            ));
        }
        let window = self
            .capture_window(id)
            .ok_or(DispatchError::UnknownWindow(id))?;
        // Only windows drawn in the active preview can be dragged from it.
        if !self
            .workspace_layout(self.active_workspace)
            .into_iter()
            .any(|entry| entry.0 == window && entry.5)
        {
            return Err(DispatchError::Interaction("window is not visible"));
        }
        self.move_active_window_to_workspace(id, target)
            .then_some(())
            .ok_or(DispatchError::Interaction("window could not be moved"))
    }

    pub fn dispatch(&mut self, dispatch: Dispatch) -> Result<(), DispatchError> {
        if self.session_lock.active && !matches!(dispatch, Dispatch::Lock) {
            return Err(DispatchError::Interaction("session locked"));
        }
        match dispatch {
            Dispatch::SetNightLight(temperature) => {
                self.night_light
                    .set(temperature)
                    .map_err(DispatchError::Interaction)?;
                self.request_repaint();
                Ok(())
            }
            Dispatch::SetGameMode(enabled) => {
                self.set_game_mode(enabled);
                Ok(())
            }
            Dispatch::ToggleGameMode => {
                let next = !self.game_mode_enabled_for_toggle();
                self.set_game_mode(Some(next));
                Ok(())
            }
            Dispatch::ToggleFloatingFocused => self.toggle_floating_focused(),
            Dispatch::ControlOverviewWindow(id, control) => {
                if !self.overview_visible {
                    return Err(DispatchError::Interaction("overview is closed"));
                }
                let window = self
                    .capture_window(id)
                    .ok_or(DispatchError::UnknownWindow(id))?;
                let placement = self
                    .workspace_layout(self.active_workspace)
                    .into_iter()
                    .find(|entry| entry.0 == window && entry.5)
                    .ok_or(DispatchError::Interaction("window is not visible"))?;
                use crate::workspaces::WindowAction;
                match control {
                    OverviewWindowAction::ToggleFloating => self.toggle_window_floating(&window)?,
                    OverviewWindowAction::Minimize => {
                        self.apply_window_action(&window, WindowAction::Minimize)
                    }
                    OverviewWindowAction::ToggleMaximize if !placement.2 => {
                        self.set_window_maximized(&window, !placement.3)
                    }
                    OverviewWindowAction::ToggleMaximize => {
                        return Err(DispatchError::Interaction(
                            "exit fullscreen before maximizing",
                        ));
                    }
                    OverviewWindowAction::Close => {
                        self.apply_window_action(&window, WindowAction::Close)
                    }
                }
                Ok(())
            }
            Dispatch::MoveOverviewWindowToWorkspace {
                window,
                source,
                destination,
            } => self.move_overview_window(window, source, destination),
            Dispatch::MoveWindow(target) => self.begin_window_interaction(target, false, None),
            Dispatch::ResizeWindow(target, edge) => {
                self.begin_window_interaction(target, true, edge)
            }
            Dispatch::ReloadConfig => {
                let config = self
                    .config
                    .reload()
                    .map_err(|error| DispatchError::Config(error.to_string()))?;
                if config.keyboard != self.config.keyboard {
                    self.apply_keyboard(&config.keyboard)
                        .map_err(DispatchError::Config)?;
                }
                let output_scale_changed = self.config.output_scale != config.output_scale;
                let mirror_changed = self.config.output.mirror != config.output.mirror;
                let output_layout_changed = self.config.output.layout != config.output.layout
                    || self.config.output.display != config.output.display;
                self.cancel_swipe(0);
                self.cancel_workspace_motion();
                self.release_pointer_buttons();
                self.appearance_renderer.clear();
                let timeout_changed = self.config.idle_lock_seconds != config.idle_lock_seconds;
                let titlebar_changed = self.config.titlebar != config.titlebar;
                let notifications_changed = self.config.notifications != config.notifications;
                self.config = config;
                if timeout_changed {
                    self.arm_idle();
                }
                if mirror_changed {
                    self.apply_output_mirror(self.config.output.mirror);
                }
                self.trim_dynamic_workspaces();
                if titlebar_changed {
                    self.sync_titlebar_policy();
                }
                if output_scale_changed || output_layout_changed {
                    self.apply_output_config();
                } else if !titlebar_changed && !mirror_changed {
                    self.relayout_active_workspace();
                }
                if notifications_changed {
                    self.refresh_pointer(0);
                }
                self.request_repaint();
                crate::session::prepare_environment(self);
                if self.owns_session {
                    crate::session::activate(self, false);
                }
                self.apply_input_config();
                self.reset_vrr_state();
                if let Some(tty) = self.tty.as_mut() {
                    tty.sync_all_hdr(&self.config.output.display);
                }
                self.color_mgmt.notify_outputs_changed();
                self.publish_reload_event();
                tracing::info!("configuration reloaded");
                Ok(())
            }
            Dispatch::ResizeMaster(delta) => {
                validate_master_delta(delta)?;
                self.resize_master(Some(delta));
                Ok(())
            }
            Dispatch::ResetMaster => {
                self.resize_master(None);
                Ok(())
            }
            Dispatch::SetMasterPosition(position) => {
                self.set_master_position(match position {
                    MasterPosition::Left => knave_config::MasterPosition::Left,
                    MasterPosition::Right => knave_config::MasterPosition::Right,
                    MasterPosition::Top => knave_config::MasterPosition::Top,
                    MasterPosition::Bottom => knave_config::MasterPosition::Bottom,
                });
                Ok(())
            }
            Dispatch::CycleMasterPosition(direction) => {
                let current = self.master_position(self.active_workspace);
                let next = match direction {
                    FocusCycleStep::Next => current.next(),
                    FocusCycleStep::Previous => current.previous(),
                };
                self.set_master_position(next);
                Ok(())
            }
            Dispatch::PromoteMaster => self.promote_master(),
            Dispatch::ResetLayout => {
                self.reset_layout();
                Ok(())
            }
            Dispatch::CloseFocused => self
                .close_focused_window()
                .then_some(())
                .ok_or(DispatchError::NoFocusedWindow),
            Dispatch::MaximizeFocused => self
                .maximize_focused_window(Some(true))
                .then_some(())
                .ok_or(DispatchError::NoFocusedWindow),
            Dispatch::UnmaximizeFocused => self
                .maximize_focused_window(Some(false))
                .then_some(())
                .ok_or(DispatchError::NoFocusedWindow),
            Dispatch::ToggleMaximizeFocused => self
                .maximize_focused_window(None)
                .then_some(())
                .ok_or(DispatchError::NoFocusedWindow),
            Dispatch::MinimizeFocused => self
                .minimize_focused_window()
                .then_some(())
                .ok_or(DispatchError::NoFocusedWindow),
            Dispatch::RestoreLastMinimized => self
                .restore_last_minimized_window()
                .then_some(())
                .ok_or(DispatchError::NoMinimizedWindow),
            Dispatch::FocusWorkspace(workspace) => {
                if workspace == 0 || workspace > crate::workspace_navigation::MAX_WORKSPACES {
                    return Err(DispatchError::InvalidWorkspace(workspace));
                }
                let index = workspace - 1;
                // Number shortcuts may select fixed slots or the already
                // materialized dynamic tail, but must not skip ahead and
                // manufacture several empty workspaces at once.
                if index < self.workspaces.len() {
                    self.switch_workspace(index);
                }
                Ok(())
            }
            Dispatch::MoveFocusedToWorkspace(workspace) => {
                if workspace == 0 || workspace > crate::workspace_navigation::MAX_WORKSPACES {
                    return Err(DispatchError::InvalidWorkspace(workspace));
                }
                self.move_focused_to_workspace(workspace - 1)
                    .then_some(())
                    .ok_or(DispatchError::NoFocusedWindow)
            }
            Dispatch::MoveFocusedToNextMonitor => self.move_focused_to_monitor(true),
            Dispatch::MoveFocusedToPreviousMonitor => self.move_focused_to_monitor(false),
            Dispatch::FocusNextMonitor => {
                self.focus_monitor(true);
                Ok(())
            }
            Dispatch::FocusPreviousMonitor => {
                self.focus_monitor(false);
                Ok(())
            }
            Dispatch::PreviousWorkspace => {
                if let Some(target) =
                    self.workspace_target(self.active_workspace, Direction::Previous)
                {
                    self.switch_workspace_direction(target, Direction::Previous);
                }
                Ok(())
            }
            Dispatch::LastWorkspace => {
                if let Some(target) = self.last_workspace_on_focused_output() {
                    self.switch_workspace(target);
                }
                Ok(())
            }
            Dispatch::NextWorkspace => {
                if let Some(target) = self.workspace_target(self.active_workspace, Direction::Next)
                {
                    self.switch_workspace_direction(target, Direction::Next);
                }
                Ok(())
            }
            Dispatch::FocusCycle(step) => {
                self.cycle_focus(step);
                Ok(())
            }
            Dispatch::MoveDirection(direction) => {
                self.move_focused_directional(direction);
                Ok(())
            }
            Dispatch::FocusDirection(direction) => {
                self.focus_directional(direction);
                Ok(())
            }
            Dispatch::FocusWindow(window) => match self.focus_window(window) {
                Some(true) => Ok(()),
                Some(false) => Err(DispatchError::MinimizedWindow(window)),
                None => Err(DispatchError::UnknownWindow(window)),
            },
            Dispatch::RestoreWindow(window) => self
                .restore_window(window)
                .then_some(())
                .ok_or(DispatchError::UnknownWindow(window)),
            Dispatch::Spawn(argv) => {
                if argv.is_empty() {
                    Err(DispatchError::EmptyCommand)
                } else {
                    self.spawn(argv).map_err(DispatchError::Spawn)
                }
            }
            Dispatch::Lock => self.launch_locker().map_err(DispatchError::Spawn),
            Dispatch::Quit => {
                self.loop_signal.stop();
                Ok(())
            }
            Dispatch::ToggleOverview => {
                self.set_overview_visible(!(self.overview_visible || self.overview_reopen_pending));
                Ok(())
            }
            Dispatch::PlacePanel(panel, output) => self
                .place_panel(panel, &output)
                .map_err(DispatchError::Interaction),
            Dispatch::SetOverviewVisible(visible) => {
                self.set_overview_visible(visible);
                Ok(())
            }
            Dispatch::Screenshot { mode, clipboard } => {
                crate::screenshot::begin(self, mode, clipboard).map_err(DispatchError::Screenshot)
            }
            Dispatch::GlobalShortcutActivated {
                app_id,
                session_handle,
                shortcut_id,
            } => {
                self.ipc_server.publish_event(
                    knave_desktop_api::DesktopEvent::GlobalShortcutActivated {
                        app_id,
                        session_handle,
                        shortcut_id,
                    },
                );
                Ok(())
            }
            Dispatch::GlobalShortcutDeactivated {
                app_id,
                session_handle,
                shortcut_id,
            } => {
                self.ipc_server.publish_event(
                    knave_desktop_api::DesktopEvent::GlobalShortcutDeactivated {
                        app_id,
                        session_handle,
                        shortcut_id,
                    },
                );
                Ok(())
            }
        }
    }

    pub(crate) fn set_overview_visible(&mut self, visible: bool) {
        self.change_overview_visible(visible, false);
    }
    /// `keep_swipe` lets the swipe that drives the Overview zoom keep its stream.
    pub(crate) fn change_overview_visible(&mut self, visible: bool, keep_swipe: bool) {
        self.overview_reopen_pending = false;
        if visible
            && !self.overview_visible
            && self.outputs_extended()
            && self.overview_mapped()
            && self.overview_output() != self.output_for_workspace(self.active_workspace)
        {
            // Wait for the old layer to unmap before configuring the new size.
            // Publishing a reopen early can let Shell coalesce away the hide.
            self.overview_reopen_pending = true;
            return;
        }
        if self.overview_visible != visible {
            // Continue an interrupted zoom from where it is drawn.
            let reveal_from = self
                .overview_motion
                .reveal_progress(std::time::Instant::now());
            let reveal_pane = self
                .overview_motion
                .reveal_pane()
                .cloned()
                .or_else(|| crate::overview_motion::main_pane(&self.overview_panes).cloned());
            if !keep_swipe {
                self.cancel_swipe(0);
            }
            self.cancel_workspace_motion();
            self.release_pointer_buttons();
            if visible {
                self.place_overview_on_focused_output();
            } else {
                for entry in &mut self.shell_surfaces {
                    if entry.mapped && entry.layer.namespace() == "knave-shell-overview" {
                        entry.hide_pending = true;
                    }
                }
            }
            self.overview_visible = visible;
            self.desktop_state_dirty = true;
            self.request_repaint();
            self.start_overview_reveal(visible, reveal_from, reveal_pane);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_dispatch_maps_to_internal_dispatch() {
        assert_eq!(
            Dispatch::from(DesktopCommand::FocusWorkspace {
                workspace: knave_desktop_api::WorkspaceId(2),
            }),
            Dispatch::FocusWorkspace(2)
        );
        assert_eq!(
            Dispatch::from(DesktopCommand::MinimizeFocused),
            Dispatch::MinimizeFocused
        );
        assert_eq!(
            Dispatch::from(DesktopCommand::MoveOverviewWindowToWorkspace {
                window: WindowId(7),
                source: WorkspaceId(1),
                destination: WorkspaceId(3),
            }),
            Dispatch::MoveOverviewWindowToWorkspace {
                window: WindowId(7),
                source: WorkspaceId(1),
                destination: WorkspaceId(3),
            }
        );
    }
    #[test]
    fn native_commands_map() {
        use knave_desktop_api::{
            CardinalDirection, FocusCycleDirection, ScreenshotDestination, ScreenshotMode,
        };
        for (command, expected) in [
            (
                DesktopCommand::Screenshot {
                    mode: ScreenshotMode::Region,
                    destination: ScreenshotDestination::Save,
                },
                Dispatch::Screenshot {
                    mode: ScreenshotMode::Region,
                    clipboard: false,
                },
            ),
            (
                DesktopCommand::Screenshot {
                    mode: ScreenshotMode::Window,
                    destination: ScreenshotDestination::Clipboard,
                },
                Dispatch::Screenshot {
                    mode: ScreenshotMode::Window,
                    clipboard: true,
                },
            ),
            (
                DesktopCommand::MoveFocusedToWorkspace {
                    workspace: WorkspaceId(2),
                },
                Dispatch::MoveFocusedToWorkspace(2),
            ),
            (
                DesktopCommand::MoveFocusedToNextMonitor,
                Dispatch::MoveFocusedToNextMonitor,
            ),
            (
                DesktopCommand::MoveFocusedToPreviousMonitor,
                Dispatch::MoveFocusedToPreviousMonitor,
            ),
            (DesktopCommand::FocusNextMonitor, Dispatch::FocusNextMonitor),
            (
                DesktopCommand::FocusPreviousMonitor,
                Dispatch::FocusPreviousMonitor,
            ),
            (
                DesktopCommand::ResizeMaster { delta: -80 },
                Dispatch::ResizeMaster(-80),
            ),
            (
                DesktopCommand::SetMasterPosition {
                    position: MasterPosition::Bottom,
                },
                Dispatch::SetMasterPosition(MasterPosition::Bottom),
            ),
            (
                DesktopCommand::CycleMasterPosition {
                    direction: FocusCycleDirection::Previous,
                },
                Dispatch::CycleMasterPosition(FocusCycleDirection::Previous),
            ),
            (DesktopCommand::PromoteMaster, Dispatch::PromoteMaster),
            (DesktopCommand::ResetLayout, Dispatch::ResetLayout),
            (DesktopCommand::ToggleOverview, Dispatch::ToggleOverview),
            (
                DesktopCommand::PreviousWorkspace,
                Dispatch::PreviousWorkspace,
            ),
            (DesktopCommand::NextWorkspace, Dispatch::NextWorkspace),
            (DesktopCommand::LastWorkspace, Dispatch::LastWorkspace),
            (DesktopCommand::ResetMaster, Dispatch::ResetMaster),
            (
                DesktopCommand::FocusCycle {
                    direction: FocusCycleDirection::Next,
                },
                Dispatch::FocusCycle(FocusCycleDirection::Next),
            ),
            (
                DesktopCommand::FocusCycle {
                    direction: FocusCycleDirection::Previous,
                },
                Dispatch::FocusCycle(FocusCycleDirection::Previous),
            ),
            (
                DesktopCommand::FocusDirection {
                    direction: CardinalDirection::Left,
                },
                Dispatch::FocusDirection(CardinalDirection::Left),
            ),
            (
                DesktopCommand::FocusDirection {
                    direction: CardinalDirection::Right,
                },
                Dispatch::FocusDirection(CardinalDirection::Right),
            ),
            (
                DesktopCommand::FocusDirection {
                    direction: CardinalDirection::Up,
                },
                Dispatch::FocusDirection(CardinalDirection::Up),
            ),
            (
                DesktopCommand::FocusDirection {
                    direction: CardinalDirection::Down,
                },
                Dispatch::FocusDirection(CardinalDirection::Down),
            ),
            (
                DesktopCommand::MoveDirection {
                    direction: CardinalDirection::Left,
                },
                Dispatch::MoveDirection(CardinalDirection::Left),
            ),
            (
                DesktopCommand::MoveDirection {
                    direction: CardinalDirection::Right,
                },
                Dispatch::MoveDirection(CardinalDirection::Right),
            ),
            (
                DesktopCommand::MoveDirection {
                    direction: CardinalDirection::Up,
                },
                Dispatch::MoveDirection(CardinalDirection::Up),
            ),
            (
                DesktopCommand::MoveDirection {
                    direction: CardinalDirection::Down,
                },
                Dispatch::MoveDirection(CardinalDirection::Down),
            ),
        ] {
            assert_eq!(Dispatch::from(command), expected)
        }
    }
    #[test]
    fn rejects_invalid_master_changes() {
        for delta in [-81, 0, 81] {
            assert!(matches!(
                validate_master_delta(delta),
                Err(DispatchError::Interaction(_))
            ))
        }
    }
}
