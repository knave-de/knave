//! Client-scoped wlroots taskbar handles. The ext list used by capture is independent.
use crate::{state::Villain, workspaces::WindowAction};
use knave_desktop_api::{WindowId, WindowSummary};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
    protocol::wl_output::WlOutput,
};
use std::collections::HashMap;
use wayland_protocols_wlr::foreign_toplevel::v1::server::{
    zwlr_foreign_toplevel_handle_v1::{self as handle, ZwlrForeignToplevelHandleV1 as Handle},
    zwlr_foreign_toplevel_manager_v1::{self as manager, ZwlrForeignToplevelManagerV1 as Manager},
};

pub(crate) fn init(display: &DisplayHandle) {
    display.create_global::<Villain, Manager, _>(2, ());
}

pub(crate) struct Subscription {
    owner: ClientId,
    manager: Manager,
    stopped: bool,
    // A destroyed handle stays as a tombstone until its window closes.
    windows: HashMap<WindowId, Option<Published>>,
}

struct Published {
    handle: Handle,
    title: String,
    app_id: String,
    states: Vec<u8>,
    outputs: Vec<WlOutput>,
}

fn states(info: &WindowSummary, version: u32) -> Vec<u8> {
    use handle::State;
    [
        (info.maximized, State::Maximized),
        (info.minimized, State::Minimized),
        (info.focused, State::Activated),
        (version >= 2 && info.fullscreen, State::Fullscreen),
    ]
    .into_iter()
    .filter(|(set, _)| *set)
    .flat_map(|(_, s)| (s as u32).to_ne_bytes())
    .collect()
}

impl Published {
    fn update(&mut self, info: &WindowSummary, outputs: Vec<WlOutput>, initial: bool) {
        let mut changed = initial;
        if initial || self.title != info.title {
            self.title.clone_from(&info.title);
            self.handle.title(self.title.clone());
            changed = true;
        }
        if initial || self.app_id != info.app_id {
            self.app_id.clone_from(&info.app_id);
            self.handle.app_id(self.app_id.clone());
            changed = true;
        }
        let flags = states(info, self.handle.version());
        if initial || flags != self.states {
            self.handle.state(flags.clone());
            self.states = flags;
            changed = true;
        }
        for old in &self.outputs {
            if old.is_alive() && !outputs.contains(old) {
                self.handle.output_leave(old);
                changed = true;
            }
        }
        for new in &outputs {
            if !self.outputs.contains(new) {
                self.handle.output_enter(new);
                changed = true;
            }
        }
        self.outputs = outputs;
        if changed {
            self.handle.done();
        }
    }
}

pub(crate) fn publish(state: &mut Villain, windows: &[WindowSummary]) {
    if state.toplevel_managers.is_empty() {
        return;
    }
    let outputs: HashMap<_, _> = windows
        .iter()
        .filter_map(|info| {
            let window = state.capture_window(info.id)?;
            Some((info.id, state.space.outputs_for_element(&window)))
        })
        .collect();
    for sub in &mut state.toplevel_managers {
        sub.windows.retain(|id, entry| {
            if outputs.contains_key(id) {
                return true;
            }
            if let Some(p) = entry
                && p.handle.is_alive()
            {
                p.handle.closed();
            }
            false
        });
        for info in windows {
            let initial = !sub.windows.contains_key(&info.id);
            if initial {
                if sub.stopped {
                    continue;
                }
                let Some(client) = sub.manager.client() else {
                    continue;
                };
                let Ok(handle) = client.create_resource::<Handle, _, Villain>(
                    &state.display_handle,
                    sub.manager.version(),
                    info.id,
                ) else {
                    continue;
                };
                sub.manager.toplevel(&handle);
                sub.windows.insert(
                    info.id,
                    Some(Published {
                        handle,
                        title: String::new(),
                        app_id: String::new(),
                        states: Vec::new(),
                        outputs: Vec::new(),
                    }),
                );
            }
            let Some(Some(p)) = sub.windows.get_mut(&info.id) else {
                continue;
            };
            let Some(client) = p.handle.client() else {
                continue;
            };
            let bound = outputs
                .get(&info.id)
                .into_iter()
                .flatten()
                .flat_map(|output| output.client_outputs(&client))
                .collect();
            p.update(info, bound, initial);
        }
    }
    state
        .toplevel_managers
        .retain(|s| !s.stopped || s.windows.values().any(Option::is_some));
}

impl GlobalDispatch<Manager, ()> for Villain {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        client: &Client,
        resource: New<Manager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let manager = init.init(resource, ());
        let owner = client.id();
        // Each subscription can create one server-side resource per window.
        if state
            .toplevel_managers
            .iter()
            .filter(|s| s.owner == owner)
            .count()
            >= 8
        {
            manager.finished();
            return;
        }
        state.toplevel_managers.push(Subscription {
            owner,
            manager,
            stopped: false,
            windows: HashMap::new(),
        });
        // Queue the initial handles before a following wl_display.sync.
        let windows = state.window_info();
        publish(state, &windows);
    }

    fn can_view(client: Client, _: &()) -> bool {
        crate::security_context::is_untrusted_allowed(&client)
    }
}

impl Dispatch<Manager, ()> for Villain {
    fn request(
        state: &mut Self,
        _: &Client,
        manager: &Manager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::Stop = request {
            if let Some(sub) = state
                .toplevel_managers
                .iter_mut()
                .find(|s| s.manager == *manager)
            {
                sub.stopped = true;
            }
            manager.finished();
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &Manager, _: &()) {
        state.toplevel_managers.retain(|s| {
            s.manager != *resource || (s.stopped && s.windows.values().any(Option::is_some))
        });
    }
}

impl Dispatch<Handle, WindowId> for Villain {
    fn request(
        state: &mut Self,
        _: &Client,
        handle: &Handle,
        request: handle::Request,
        id: &WindowId,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        use handle::Request;
        let Some(window) = state.capture_window(*id) else {
            return;
        };
        match request {
            Request::Activate { seat }
                if state.seat.owns(&seat) && state.exclusive_layer_focus().is_none() =>
            {
                state.restore_window(*id);
                state.focus_window(*id);
            }
            Request::SetMinimized => state.apply_window_action(&window, WindowAction::Minimize),
            Request::UnsetMinimized => {
                state.restore_window(*id);
            }
            Request::Close => state.apply_window_action(&window, WindowAction::Close),
            Request::SetMaximized => state.set_window_maximized(&window, true),
            Request::UnsetMaximized => state.set_window_maximized(&window, false),
            Request::SetFullscreen { .. } => state.set_window_fullscreen(&window, true),
            Request::UnsetFullscreen => state.set_window_fullscreen(&window, false),
            Request::SetRectangle { width, height, .. } if width < 0 || height < 0 => handle
                .post_error(
                    handle::Error::InvalidRectangle,
                    "negative taskbar rectangle",
                ),
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &Handle, id: &WindowId) {
        state.toplevel_managers.retain_mut(|sub| {
            if let Some(slot) = sub.windows.get_mut(id)
                && slot.as_ref().is_some_and(|p| p.handle == *resource)
            {
                *slot = None;
            }
            !sub.stopped || sub.windows.values().any(Option::is_some)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use knave_desktop_api::WorkspaceId;

    #[test]
    fn state_array_is_native_endian_and_versioned() {
        let mut info = WindowSummary {
            pid: None,
            geometry: None,
            id: WindowId(1),
            workspace: WorkspaceId(1),
            title: String::new(),
            app_id: String::new(),
            minimized: false,
            maximized: true,
            focused: true,
            fullscreen: true,
            floating: false,
        };
        let words = |values: &[u32]| {
            values
                .iter()
                .flat_map(|n| n.to_ne_bytes())
                .collect::<Vec<_>>()
        };
        assert_eq!(states(&info, 1), words(&[0, 2]));
        assert_eq!(states(&info, 2), words(&[0, 2, 3]));
        info.maximized = false;
        info.focused = false;
        info.fullscreen = false;
        assert!(states(&info, 2).is_empty());
        info.minimized = true;
        assert_eq!(states(&info, 1), words(&[1]));
    }
}
