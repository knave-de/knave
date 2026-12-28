//! Per-output Variable Refresh Rate (VRR) policy resolution and sync state.

use knave_config::{DisplayConfig, VrrMode};
use smithay::{backend::drm::VrrSupport, output::Output};

use crate::state::Villain;

/// Resolve the effective VRR mode for `output_name`.
///
/// Rules apply in file order using the same case-insensitive glob matching as
/// device rules; later rules override earlier ones only when they set `vrr`.
pub(crate) fn resolve_mode(rules: &[DisplayConfig], output_name: &str) -> VrrMode {
    let mut mode = VrrMode::Off;
    for rule in rules {
        if crate::input_devices::matches(&rule.name, output_name)
            && let Some(value) = rule.vrr
        {
            mode = value;
        }
    }
    mode
}

pub(crate) fn desired_enabled(mode: VrrMode, fullscreen_active: bool) -> bool {
    match mode {
        VrrMode::Off => false,
        VrrMode::On => true,
        VrrMode::Fullscreen => fullscreen_active,
    }
}

/// Per-output DRM VRR capability and retry-suppression state.
#[derive(Clone, Copy, Debug)]
pub(crate) struct VrrState {
    support: VrrSupport,
    /// Last desired state that failed `use_vrr`, preventing per-frame retry loops.
    failed_target: Option<bool>,
    /// Avoid repeating the unsupported-hardware warning on every frame.
    warned_unsupported: bool,
}

impl VrrState {
    pub(crate) fn new(support: VrrSupport) -> Self {
        Self {
            support,
            failed_target: None,
            warned_unsupported: false,
        }
    }

    pub(crate) fn support(&self) -> VrrSupport {
        self.support
    }

    pub(crate) fn set_support(&mut self, support: VrrSupport) {
        self.support = support;
        self.reset_notifications();
    }

    pub(crate) fn reset_notifications(&mut self) {
        self.failed_target = None;
        self.warned_unsupported = false;
    }

    /// Returns `true` once per transition to enabling VRR on an unsupported output.
    pub(crate) fn take_unsupported_warning(&mut self, desired: bool) -> bool {
        if desired && self.support == VrrSupport::NotSupported {
            if self.warned_unsupported {
                false
            } else {
                self.warned_unsupported = true;
                true
            }
        } else {
            self.warned_unsupported = false;
            false
        }
    }

    /// Returns `true` when `use_vrr(desired)` should be attempted before rendering.
    ///
    /// Disabling is always allowed when the surface currently reports VRR enabled,
    /// even if the connector reports `NotSupported`, so stale CRTC state can be cleared.
    pub(crate) fn should_sync(&mut self, desired: bool, current_enabled: bool) -> bool {
        if desired == current_enabled {
            self.failed_target = None;
            return false;
        }
        if desired && self.support == VrrSupport::NotSupported {
            return false;
        }
        if self.failed_target == Some(desired) {
            return false;
        }
        true
    }

    pub(crate) fn record_success(&mut self, desired: bool) {
        self.failed_target = None;
        if !desired {
            self.warned_unsupported = false;
        }
    }

    pub(crate) fn record_failure(&mut self, desired: bool) {
        self.failed_target = Some(desired);
    }
}

impl Villain {
    pub(crate) fn output_vrr_mode(&self, output: &Output) -> VrrMode {
        resolve_mode(&self.config.output.display, &output.name())
    }

    pub(crate) fn desired_vrr(&self, output: &Output) -> bool {
        if let Some(override_enabled) = self.output_mgmt.adaptive_sync_override(&output.name()) {
            return override_enabled;
        }
        let mode = self.output_vrr_mode(output);
        let fullscreen_active = !self.session_lock.active
            && !self.overview_visible
            && self.workspace_has_fullscreen(self.workspace_on_output(output));
        let game_mode_auto_vrr = fullscreen_active
            && self.config.game_mode.auto_vrr
            && self.game_mode_active_on_output(output);
        desired_enabled(mode, fullscreen_active) || game_mode_auto_vrr
    }

    pub(crate) fn reset_vrr_state(&mut self) {
        if let Some(tty) = self.tty.as_mut() {
            tty.reset_vrr_state();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(name: &str, vrr: Option<VrrMode>) -> DisplayConfig {
        DisplayConfig {
            name: name.into(),
            mode: None,
            vrr,
            hdr: None,
            sdr_brightness: None,
            color_management: None,
            transform: None,
            scale: None,
            position: None,
            workspaces: None,
        }
    }

    #[test]
    fn resolves_output_rules_in_order_with_case_insensitive_globs() {
        let rules = [
            rule("DP-*", Some(VrrMode::On)),
            rule("dp-1", Some(VrrMode::Fullscreen)),
            rule("DP-1", None),
            rule("HDMI-A-?", Some(VrrMode::Off)),
        ];

        assert_eq!(resolve_mode(&rules, "eDP-1"), VrrMode::Off);
        assert_eq!(resolve_mode(&rules, "DP-2"), VrrMode::On);
        // An unset vrr field does not clear an earlier matching rule.
        assert_eq!(resolve_mode(&rules, "DP-1"), VrrMode::Fullscreen);
        assert_eq!(resolve_mode(&rules, "hdmi-a-1"), VrrMode::Off);
        assert_eq!(resolve_mode(&rules, "HDMI-A-12"), VrrMode::Off);
    }

    #[test]
    fn desired_enabled_matches_vrr_policy() {
        assert!(!desired_enabled(VrrMode::Off, false));
        assert!(!desired_enabled(VrrMode::Off, true));
        assert!(desired_enabled(VrrMode::On, false));
        assert!(desired_enabled(VrrMode::On, true));
        assert!(!desired_enabled(VrrMode::Fullscreen, false));
        assert!(desired_enabled(VrrMode::Fullscreen, true));
    }

    #[test]
    fn vrr_state_suppresses_retries_and_repeated_warnings() {
        let mut unsupported = VrrState::new(VrrSupport::NotSupported);
        assert!(unsupported.take_unsupported_warning(true));
        assert!(!unsupported.take_unsupported_warning(true));
        assert!(!unsupported.should_sync(true, false));
        // Clearing stale VRR remains allowed even if connector reports NotSupported.
        assert!(unsupported.should_sync(false, true));
        assert!(!unsupported.take_unsupported_warning(false));
        assert!(unsupported.take_unsupported_warning(true));

        let mut supported = VrrState::new(VrrSupport::Supported);
        assert!(!supported.take_unsupported_warning(true));
        assert!(supported.should_sync(true, false));
        supported.record_failure(true);
        assert!(!supported.should_sync(true, false));
        // A different target or explicit reset permits a new attempt.
        assert!(supported.should_sync(false, true));
        supported.reset_notifications();
        assert!(supported.should_sync(true, false));
        supported.record_success(true);
        assert!(!supported.should_sync(true, true));
    }

    #[test]
    fn vrr_state_allows_modeset_capable_outputs_and_resets_on_support_change() {
        let mut hdmi = VrrState::new(VrrSupport::RequiresModeset);
        assert!(!hdmi.take_unsupported_warning(true));
        assert!(hdmi.should_sync(true, false));
        hdmi.record_failure(true);
        assert!(!hdmi.should_sync(true, false));
        hdmi.set_support(VrrSupport::Supported);
        assert!(hdmi.should_sync(true, false));
        // Matching current state clears a stale failure latch.
        hdmi.record_failure(false);
        assert!(!hdmi.should_sync(false, false));
        assert!(hdmi.should_sync(true, false));
    }
}
