//! `ext_workspace_v1` standard workspace discovery and activation.

use std::collections::{HashMap, HashSet};

use knave_desktop_api::{WorkspaceId, WorkspaceSummary};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
    protocol::wl_output::WlOutput,
};
use wayland_protocols::ext::workspace::v1::server::{
    ext_workspace_group_handle_v1::{self as group, ExtWorkspaceGroupHandleV1 as GroupHandle},
    ext_workspace_handle_v1::{self as workspace, ExtWorkspaceHandleV1 as WsHandle},
    ext_workspace_manager_v1::{self as manager, ExtWorkspaceManagerV1 as Manager},
};

use crate::state::Villain;

const MAX_MANAGERS_PER_CLIENT: usize = 8;

#[derive(Default)]
pub(crate) struct ExtWorkspaceState {
    subscriptions: Vec<Subscription>,
}

struct Subscription {
    owner: ClientId,
    manager: Manager,
    stopped: bool,
    groups: HashMap<String, PublishedGroup>,
    workspaces: HashMap<WorkspaceId, PublishedWorkspace>,
    pending_activate: Option<WorkspaceId>,
}

struct PublishedGroup {
    handle: GroupHandle,
    outputs: Vec<WlOutput>,
}

struct PublishedWorkspace {
    handle: WsHandle,
    group_key: String,
    name: String,
    coordinates: Vec<u8>,
    state: workspace::State,
}

impl ExtWorkspaceState {
    pub(crate) fn new(display: &DisplayHandle) -> Self {
        display.create_global::<Villain, Manager, _>(1, ());
        Self::default()
    }
}

fn workspace_state_flags(info: &WorkspaceSummary) -> workspace::State {
    if info.active || info.output.is_some() {
        workspace::State::Active
    } else {
        workspace::State::Hidden
    }
}

fn workspace_coordinates(number: u32) -> Vec<u8> {
    number.saturating_sub(1).to_ne_bytes().to_vec()
}

pub(crate) fn publish(state: &mut Villain, workspaces: &[WorkspaceSummary]) {
    if state.ext_workspace.subscriptions.is_empty() {
        return;
    }
    let output_objects: HashMap<String, smithay::output::Output> = state
        .space
        .outputs()
        .map(|output| (output.name(), output.clone()))
        .collect();
    let default_group = state
        .space
        .outputs()
        .next()
        .map(smithay::output::Output::name)
        .unwrap_or_else(|| "default".to_owned());

    let group_key_for = |ws: &WorkspaceSummary| -> String {
        ws.owner
            .clone()
            .or_else(|| ws.output.clone())
            .unwrap_or_else(|| default_group.clone())
    };

    let mut group_keys: HashSet<String> = output_objects.keys().cloned().collect();
    for ws in workspaces {
        group_keys.insert(group_key_for(ws));
    }

    for sub in &mut state.ext_workspace.subscriptions {
        if sub.stopped {
            continue;
        }
        let Some(client) = sub.manager.client() else {
            continue;
        };
        let mut changed = false;

        // Remove disappeared workspaces first.
        sub.workspaces.retain(|id, entry| {
            if workspaces.iter().any(|ws| ws.workspace == *id) {
                return true;
            }
            if let Some(group) = sub.groups.get(&entry.group_key)
                && group.handle.is_alive()
                && entry.handle.is_alive()
            {
                group.handle.workspace_leave(&entry.handle);
            }
            if entry.handle.is_alive() {
                entry.handle.removed();
            }
            changed = true;
            false
        });

        // Remove disappeared groups.
        sub.groups.retain(|key, group| {
            if group_keys.contains(key) {
                return true;
            }
            if group.handle.is_alive() {
                group.handle.removed();
            }
            changed = true;
            false
        });

        // Create/update groups.
        for key in &group_keys {
            let bound_outputs: Vec<WlOutput> = output_objects
                .get(key)
                .into_iter()
                .flat_map(|output| output.client_outputs(&client))
                .collect();
            let entry = sub.groups.entry(key.clone()).or_insert_with(|| {
                let handle = client
                    .create_resource::<GroupHandle, _, Villain>(
                        &state.display_handle,
                        sub.manager.version(),
                        (),
                    )
                    .expect("create ext_workspace_group_handle_v1");
                sub.manager.workspace_group(&handle);
                handle.capabilities(group::GroupCapabilities::empty());
                changed = true;
                PublishedGroup {
                    handle,
                    outputs: Vec::new(),
                }
            });
            for old in &entry.outputs {
                if old.is_alive() && !bound_outputs.contains(old) {
                    entry.handle.output_leave(old);
                    changed = true;
                }
            }
            for new in &bound_outputs {
                if !entry.outputs.contains(new) {
                    entry.handle.output_enter(new);
                    changed = true;
                }
            }
            entry.outputs = bound_outputs;
        }

        // Create/update workspaces.
        for ws in workspaces {
            let name = ws.number.to_string();
            let coords = workspace_coordinates(ws.number);
            let flags = workspace_state_flags(ws);
            let target_group = group_key_for(ws);

            if let Some(entry) = sub.workspaces.get_mut(&ws.workspace) {
                if entry.group_key != target_group {
                    if let Some(old) = sub.groups.get(&entry.group_key)
                        && old.handle.is_alive()
                    {
                        old.handle.workspace_leave(&entry.handle);
                    }
                    if let Some(new) = sub.groups.get(&target_group)
                        && new.handle.is_alive()
                    {
                        new.handle.workspace_enter(&entry.handle);
                    }
                    entry.group_key = target_group;
                    changed = true;
                }
                if entry.name != name {
                    entry.name.clone_from(&name);
                    entry.handle.name(name);
                    changed = true;
                }
                if entry.coordinates != coords {
                    entry.coordinates.clone_from(&coords);
                    entry.handle.coordinates(coords);
                    changed = true;
                }
                if entry.state != flags {
                    entry.state = flags;
                    entry.handle.state(flags);
                    changed = true;
                }
            } else if let Ok(handle) = client.create_resource::<WsHandle, _, Villain>(
                &state.display_handle,
                sub.manager.version(),
                ws.workspace,
            ) {
                sub.manager.workspace(&handle);
                handle.id(format!("ws-{}", ws.workspace.0));
                handle.name(name.clone());
                handle.coordinates(coords.clone());
                handle.capabilities(workspace::WorkspaceCapabilities::Activate);
                handle.state(flags);
                if let Some(group) = sub.groups.get(&target_group) {
                    group.handle.workspace_enter(&handle);
                }
                sub.workspaces.insert(
                    ws.workspace,
                    PublishedWorkspace {
                        handle,
                        group_key: target_group,
                        name,
                        coordinates: coords,
                        state: flags,
                    },
                );
                changed = true;
            }
        }

        if changed {
            sub.manager.done();
        }
    }
    state.ext_workspace.subscriptions.retain(|sub| !sub.stopped);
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
        if state
            .ext_workspace
            .subscriptions
            .iter()
            .filter(|s| s.owner == owner)
            .count()
            >= MAX_MANAGERS_PER_CLIENT
        {
            manager.finished();
            return;
        }
        state.ext_workspace.subscriptions.push(Subscription {
            owner,
            manager,
            stopped: false,
            groups: HashMap::new(),
            workspaces: HashMap::new(),
            pending_activate: None,
        });
        let workspaces = state.workspace_info();
        publish(state, &workspaces);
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
        match request {
            manager::Request::Commit => {
                let target = state
                    .ext_workspace
                    .subscriptions
                    .iter_mut()
                    .find(|s| s.manager == *manager)
                    .and_then(|s| s.pending_activate.take());
                if let Some(id) = target
                    && !state.session_lock.active
                    && state.exclusive_layer_focus().is_none()
                    && let Some(index) = id.0.checked_sub(1).map(|i| i as usize)
                    && index < state.workspaces.len()
                    && state.workspace_is_assigned(index)
                {
                    state.switch_workspace_immediate(index);
                }
            }
            manager::Request::Stop => {
                if let Some(sub) = state
                    .ext_workspace
                    .subscriptions
                    .iter_mut()
                    .find(|s| s.manager == *manager)
                {
                    sub.stopped = true;
                }
                manager.finished();
                state.ext_workspace.subscriptions.retain(|s| !s.stopped);
            }
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &Manager, _: &()) {
        state
            .ext_workspace
            .subscriptions
            .retain(|s| s.manager != *resource);
    }
}

impl Dispatch<GroupHandle, ()> for Villain {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &GroupHandle,
        _: group::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<WsHandle, WorkspaceId> for Villain {
    fn request(
        state: &mut Self,
        _: &Client,
        handle: &WsHandle,
        request: workspace::Request,
        id: &WorkspaceId,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let workspace::Request::Activate = request
            && let Some(sub) = state.ext_workspace.subscriptions.iter_mut().find(|s| {
                s.workspaces
                    .get(id)
                    .is_some_and(|entry| entry.handle == *handle)
            })
        {
            sub.pending_activate = Some(*id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_coordinates_and_state_flags() {
        assert_eq!(workspace_coordinates(1), 0u32.to_ne_bytes());
        assert_eq!(workspace_coordinates(4), 3u32.to_ne_bytes());

        let active = WorkspaceSummary {
            workspace: WorkspaceId(1),
            number: 1,
            owner: None,
            active: true,
            output: Some("eDP-1".into()),
            window_count: 1,
            visible_window_count: 1,
        };
        let hidden = WorkspaceSummary {
            active: false,
            output: None,
            ..active.clone()
        };
        assert_eq!(workspace_state_flags(&active), workspace::State::Active);
        assert_eq!(workspace_state_flags(&hidden), workspace::State::Hidden);
    }
}
