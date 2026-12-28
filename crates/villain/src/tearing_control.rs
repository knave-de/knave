//! `wp_tearing_control_v1` protocol handler and presentation-hint policy.
//!
//! Tracks each surface's double-buffered `PresentationHint` (`vsync`/`async`).
//! Actual asynchronous KMS flips require `DRM_MODE_PAGE_FLIP_ASYNC` support in
//! the display backend; pinned Smithay `7ff0ede`'s `GbmBufferedSurface` does
//! not expose that flag, so `backend_supports_async_flip` stays `false` and no
//! fake async flips are claimed.

use std::sync::atomic::{AtomicBool, Ordering};

use smithay::{
    output::Output,
    reexports::{
        wayland_protocols::wp::tearing_control::v1::server::{
            wp_tearing_control_manager_v1::{self, WpTearingControlManagerV1},
            wp_tearing_control_v1::{self, PresentationHint, WpTearingControlV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum, Weak,
            backend::GlobalId, protocol::wl_surface::WlSurface,
        },
    },
    wayland::compositor::{Cacheable, with_states},
};

use crate::state::Villain;

/// Double-buffered tearing hint attached to a `WlSurface`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TearingControlCachedState {
    hint: PresentationHint,
}

impl Default for TearingControlCachedState {
    fn default() -> Self {
        Self {
            hint: PresentationHint::Vsync,
        }
    }
}

impl TearingControlCachedState {
    pub(crate) fn hint(self) -> PresentationHint {
        self.hint
    }
}

impl Cacheable for TearingControlCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

/// Ensures at most one live `wp_tearing_control_v1` object exists per surface.
#[derive(Default)]
struct TearingSurfaceMarker {
    attached: AtomicBool,
}

pub(crate) struct TearingSurfaceData(Weak<WlSurface>);

pub(crate) struct TearingControlState {
    #[allow(dead_code)]
    global: GlobalId,
    /// Set to `true` only once the active output backend exposes async flips.
    backend_supports_async_flip: bool,
}

impl TearingControlState {
    pub(crate) fn new(display: &DisplayHandle) -> Self {
        let global = display.create_global::<Villain, WpTearingControlManagerV1, ()>(1, ());
        Self {
            global,
            // Smithay 7ff0ede's GbmBufferedSurface / DrmSurface does not expose
            // DRM_MODE_PAGE_FLIP_ASYNC.
            backend_supports_async_flip: false,
        }
    }

    pub(crate) fn backend_supports_async_flip(&self) -> bool {
        self.backend_supports_async_flip
    }
}

/// Returns the committed `PresentationHint` for `surface`.
pub(crate) fn surface_presentation_hint(surface: &WlSurface) -> PresentationHint {
    with_states(surface, |states| {
        states
            .cached_state
            .get::<TearingControlCachedState>()
            .current()
            .hint()
    })
}

/// Pure policy check for whether tearing would be allowed for a given output.
pub(crate) fn tearing_allowed(
    config_allow_tearing: bool,
    game_mode_active: bool,
    surface_requests_async: bool,
    backend_supports_async_flip: bool,
) -> bool {
    config_allow_tearing
        && game_mode_active
        && surface_requests_async
        && backend_supports_async_flip
}

impl GlobalDispatch<WpTearingControlManagerV1, ()> for Villain {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WpTearingControlManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(_client: Client, _global_data: &()) -> bool {
        true
    }
}

impl Dispatch<WpTearingControlManagerV1, ()> for Villain {
    fn request(
        _state: &mut Self,
        _client: &Client,
        manager: &WpTearingControlManagerV1,
        request: wp_tearing_control_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_tearing_control_manager_v1::Request::GetTearingControl { id, surface } => {
                let already_attached = with_states(&surface, |states| {
                    let marker = states
                        .data_map
                        .get_or_insert::<TearingSurfaceMarker, _>(Default::default);
                    marker.attached.swap(true, Ordering::AcqRel)
                });
                if already_attached {
                    manager.post_error(
                        wp_tearing_control_manager_v1::Error::TearingControlExists,
                        "the surface already has a wp_tearing_control_v1 object",
                    );
                    return;
                }
                data_init.init(id, TearingSurfaceData(surface.downgrade()));
            }
            wp_tearing_control_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<WpTearingControlV1, TearingSurfaceData> for Villain {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WpTearingControlV1,
        request: wp_tearing_control_v1::Request,
        data: &TearingSurfaceData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_tearing_control_v1::Request::SetPresentationHint { hint } => {
                let Ok(surface) = data.0.upgrade() else {
                    return;
                };
                let parsed = match hint {
                    WEnum::Value(value) => value,
                    WEnum::Unknown(_) => return,
                };
                with_states(&surface, |states| {
                    states
                        .cached_state
                        .get::<TearingControlCachedState>()
                        .pending()
                        .hint = parsed;
                });
            }
            wp_tearing_control_v1::Request::Destroy => {
                if let Ok(surface) = data.0.upgrade() {
                    with_states(&surface, |states| {
                        if let Some(marker) = states.data_map.get::<TearingSurfaceMarker>() {
                            marker.attached.store(false, Ordering::Release);
                        }
                        states
                            .cached_state
                            .get::<TearingControlCachedState>()
                            .pending()
                            .hint = PresentationHint::Vsync;
                    });
                }
            }
            _ => {}
        }
    }

    fn destroyed(
        _state: &mut Self,
        _client: smithay::reexports::wayland_server::backend::ClientId,
        _resource: &WpTearingControlV1,
        data: &TearingSurfaceData,
    ) {
        if let Ok(surface) = data.0.upgrade() {
            with_states(&surface, |states| {
                if let Some(marker) = states.data_map.get::<TearingSurfaceMarker>() {
                    marker.attached.store(false, Ordering::Release);
                }
                states
                    .cached_state
                    .get::<TearingControlCachedState>()
                    .pending()
                    .hint = PresentationHint::Vsync;
            });
        }
    }
}

impl Villain {
    /// Returns `true` when the active fullscreen window on `output` requested
    /// asynchronous presentation (`PresentationHint::Async`).
    pub(crate) fn output_requests_tearing(&self, output: &Output) -> bool {
        self.fullscreen_window_on_output(output)
            .and_then(|window| window.toplevel().map(|t| t.wl_surface().clone()))
            .is_some_and(|surface| surface_presentation_hint(&surface) == PresentationHint::Async)
    }

    /// Returns `true` when `output` should attempt an asynchronous (tearing) flip.
    #[allow(dead_code)]
    pub(crate) fn should_allow_tearing(&self, output: &Output) -> bool {
        tearing_allowed(
            self.config.game_mode.allow_tearing,
            self.game_mode_active_on_output(output),
            self.output_requests_tearing(output),
            self.tearing_control.backend_supports_async_flip(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tearing_policy_requires_all_conditions() {
        assert!(!tearing_allowed(false, true, true, true));
        assert!(!tearing_allowed(true, false, true, true));
        assert!(!tearing_allowed(true, true, false, true));
        assert!(!tearing_allowed(true, true, true, false));
        assert!(tearing_allowed(true, true, true, true));
    }
}
