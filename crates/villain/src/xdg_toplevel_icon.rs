//! `xdg-toplevel-icon-v1` support.
//!
//! Smithay tracks the double-buffered icon name and pixel buffers in
//! `ToplevelIconCachedState` on each toplevel's `wl_surface`.

use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::XdgToplevel;
use smithay::{
    reexports::wayland_server::{DisplayHandle, protocol::wl_surface::WlSurface},
    wayland::{
        compositor::with_states,
        xdg_toplevel_icon::{
            ToplevelIconCachedState, XdgToplevelIconHandler, XdgToplevelIconManager,
        },
    },
};

use crate::state::Villain;

pub(crate) fn init(display: &DisplayHandle) -> XdgToplevelIconManager {
    XdgToplevelIconManager::new::<Villain>(display)
}

/// Returns the committed XDG icon name for `surface`, if the client supplied one.
#[allow(dead_code)]
pub(crate) fn icon_name(surface: &WlSurface) -> Option<String> {
    with_states(surface, |states| {
        states
            .cached_state
            .get::<ToplevelIconCachedState>()
            .current()
            .icon_name()
            .map(str::to_owned)
    })
}

impl XdgToplevelIconHandler for Villain {
    fn set_icon(&mut self, _toplevel: XdgToplevel, _wl_surface: WlSurface) {
        self.desktop_state_dirty = true;
    }
}
