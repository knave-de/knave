//! `xdg-foreign` v2 support for cross-client parent/dialog attachment.
//!
//! Smithay writes the imported parent directly onto `XdgToplevelSurfaceData`
//! and invokes `XdgShellHandler::parent_changed`, which Villain already routes
//! through `refresh_window_hints` to float and center the child over its parent.

use smithay::{
    reexports::wayland_server::DisplayHandle,
    wayland::xdg_foreign::{XdgForeignHandler, XdgForeignState},
};

use crate::state::Villain;

pub(crate) fn init(display: &DisplayHandle) -> XdgForeignState {
    XdgForeignState::new::<Villain>(display)
}

impl XdgForeignHandler for Villain {
    fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
        &mut self.xdg_foreign_state
    }
}
