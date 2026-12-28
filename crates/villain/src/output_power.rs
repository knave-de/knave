//! `zwlr_output_power_management_v1` (runtime-only DPMS on/off control).

use std::collections::{HashMap, HashSet};

use smithay::{
    output::Output,
    reexports::wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
        backend::ClientId,
    },
};
use wayland_protocols_wlr::output_power_management::v1::server::{
    zwlr_output_power_manager_v1::{self as manager, ZwlrOutputPowerManagerV1 as Manager},
    zwlr_output_power_v1::{self as power, Mode as PowerMode, ZwlrOutputPowerV1 as Power},
};

use crate::state::Villain;

const MAX_HANDLES_PER_CLIENT: usize = 32;

#[derive(Default)]
pub(crate) struct OutputPowerState {
    powered_off: HashSet<String>,
    handles: HashMap<String, Vec<(ClientId, Power)>>,
}

pub(crate) struct PowerData {
    output_name: Option<String>,
}

impl OutputPowerState {
    pub(crate) fn new(display: &DisplayHandle) -> Self {
        display.create_global::<Villain, Manager, _>(1, ());
        Self::default()
    }

    pub(crate) fn is_powered_off(&self, output_name: &str) -> bool {
        self.powered_off.contains(output_name)
    }

    pub(crate) fn set_powered_off(&mut self, output_name: &str, off: bool) -> bool {
        let changed = if off {
            self.powered_off.insert(output_name.to_owned())
        } else {
            self.powered_off.remove(output_name)
        };
        if changed {
            let mode = if off { PowerMode::Off } else { PowerMode::On };
            if let Some(handles) = self.handles.get_mut(output_name) {
                handles.retain(|(_, handle)| handle.is_alive());
                for (_, handle) in handles {
                    handle.mode(mode);
                }
            }
        }
        changed
    }

    /// A display that returns starts powered on, with new control objects.
    pub(crate) fn output_lost(&mut self, output_name: &str) {
        self.powered_off.remove(output_name);
        for (_, handle) in self.handles.remove(output_name).into_iter().flatten() {
            if handle.is_alive() {
                handle.failed();
            }
        }
    }

    fn total_for_client(&self, owner: &ClientId) -> usize {
        self.handles
            .values()
            .flat_map(|list| list.iter())
            .filter(|(client, handle)| client == owner && handle.is_alive())
            .count()
    }
}

impl GlobalDispatch<Manager, ()> for Villain {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<Manager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }

    fn can_view(client: Client, _: &()) -> bool {
        crate::security_context::is_untrusted_allowed(&client)
    }
}

impl Dispatch<Manager, ()> for Villain {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &Manager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetOutputPower { id, output } = request {
            let owner = client.id();
            let resolved = Output::from_resource(&output)
                .filter(|candidate| state.space.outputs().any(|known| known == candidate));
            let Some(output) = resolved else {
                let handle = init.init(id, PowerData { output_name: None });
                handle.failed();
                return;
            };
            if state.output_power.total_for_client(&owner) >= MAX_HANDLES_PER_CLIENT {
                let handle = init.init(id, PowerData { output_name: None });
                handle.failed();
                return;
            }
            let name = output.name();
            let handle = init.init(
                id,
                PowerData {
                    output_name: Some(name.clone()),
                },
            );
            let mode = if state.output_power.is_powered_off(&name) {
                PowerMode::Off
            } else {
                PowerMode::On
            };
            handle.mode(mode);
            state
                .output_power
                .handles
                .entry(name)
                .or_default()
                .push((owner, handle));
        }
    }
}

impl Dispatch<Power, PowerData> for Villain {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &Power,
        request: power::Request,
        data: &PowerData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let power::Request::SetMode { mode } = request {
            let Some(output_name) = data.output_name.as_deref() else {
                return;
            };
            let off = match mode {
                WEnum::Value(PowerMode::Off) => true,
                WEnum::Value(PowerMode::On) => false,
                _ => {
                    resource.post_error(power::Error::InvalidMode, "invalid output power mode");
                    return;
                }
            };
            if !state
                .space
                .outputs()
                .any(|candidate| candidate.name() == output_name)
            {
                resource.failed();
                return;
            }
            if state.output_power.set_powered_off(output_name, off) {
                crate::output_management::notify_changed(state);
                state.request_repaint();
            }
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &Power, data: &PowerData) {
        if let Some(name) = &data.output_name
            && let Some(handles) = state.output_power.handles.get_mut(name)
        {
            handles.retain(|(_, handle)| handle != resource);
            if handles.is_empty() {
                state.output_power.handles.remove(name);
            }
        }
    }
}
