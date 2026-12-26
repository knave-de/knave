//! `xdg-activation-v1` focus handoff with bounded, short-lived tokens.

use std::time::Duration;

use smithay::{
    reexports::wayland_server::{DisplayHandle, protocol::wl_surface::WlSurface},
    wayland::xdg_activation::{
        XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
    },
};

use crate::state::Villain;

/// Maximum lifetime of an activation token before it is ignored and pruned.
pub(crate) const TOKEN_TTL: Duration = Duration::from_secs(10);

pub(crate) fn init(display: &DisplayHandle) -> XdgActivationState {
    XdgActivationState::new::<Villain>(display)
}

fn token_is_fresh(data: &XdgActivationTokenData) -> bool {
    data.timestamp.elapsed() <= TOKEN_TTL
}

impl XdgActivationHandler for Villain {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        // Prune expired tokens opportunistically so storage stays bounded.
        self.xdg_activation_state
            .retain_tokens(|_, existing| token_is_fresh(existing));
        // Require either a seat serial or an origin surface to curb unsolicited
        // background focus stealing.
        let has_valid_seat = data
            .serial
            .as_ref()
            .is_some_and(|(_, seat)| self.seat.owns(seat));
        has_valid_seat || data.surface.is_some()
    }

    fn request_activation(
        &mut self,
        _token: XdgActivationToken,
        token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        if !token_is_fresh(&token_data) {
            return;
        }
        if self.session_lock.active || self.exclusive_layer_focus().is_some() {
            return;
        }
        let Some(window) = self.window_for_surface(&surface) else {
            return;
        };
        let Some(id) = self.window_id(&window) else {
            return;
        };
        self.restore_window(id);
        self.focus_window(id);
    }
}
