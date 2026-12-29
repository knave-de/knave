//! `xdg-dialog-v1` support for dialog and modal hints on XDG toplevels.

use smithay::{
    reexports::wayland_server::DisplayHandle,
    wayland::{
        compositor::with_states,
        shell::xdg::{
            ToplevelSurface, XdgToplevelSurfaceData,
            dialog::{ToplevelDialogHint, XdgDialogHandler, XdgDialogState},
        },
    },
};

use crate::state::Villain;

pub(crate) fn init(display: &DisplayHandle) -> XdgDialogState {
    XdgDialogState::new::<Villain>(display)
}

pub(crate) fn is_modal(toplevel: &ToplevelSurface) -> bool {
    let hint = with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .and_then(|data| data.lock().ok().map(|role| role.dialog_hint))
            .unwrap_or_default()
    });
    // GTK 4 attaches xdg_dialog_v1 (hint = Dialog) even to parentless normal
    // windows, so only Modal auto-floats here; parented dialogs float via
    // `parent.is_some()` in `refresh_window_hints`.
    matches!(hint, ToplevelDialogHint::Modal)
}

impl XdgDialogHandler for Villain {
    fn dialog_hint_changed(&mut self, toplevel: ToplevelSurface, _hint: ToplevelDialogHint) {
        if let Some(window) = self.window_for_surface(toplevel.wl_surface()) {
            self.refresh_window_hints(&window);
        }
    }
}
