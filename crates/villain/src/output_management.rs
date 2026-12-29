//! `zwlr_output_management_v1` (runtime-only monitor configuration).
//!
//! Changes applied through this protocol live strictly in memory and never
//! modify `config.toml`. On `knave reload` or compositor restart, `config.toml`
//! remains the persistent source of truth.

use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
};

use smithay::{
    output::{Mode, Output, Scale},
    reexports::wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
        backend::ClientId, protocol::wl_output,
    },
    utils::{Point, Transform},
};
use wayland_protocols_wlr::output_management::v1::server::{
    zwlr_output_configuration_head_v1::{
        self as cfg_head, ZwlrOutputConfigurationHeadV1 as CfgHead,
    },
    zwlr_output_configuration_v1::{self as cfg, ZwlrOutputConfigurationV1 as Cfg},
    zwlr_output_head_v1::{self as head, ZwlrOutputHeadV1 as Head},
    zwlr_output_manager_v1::{self as manager, ZwlrOutputManagerV1 as Manager},
    zwlr_output_mode_v1::{self as mode, ZwlrOutputModeV1 as WlMode},
};

use crate::state::Villain;

const MAX_MANAGERS_PER_CLIENT: usize = 8;
const MANAGER_VERSION: u32 = 4;

#[derive(Default)]
pub(crate) struct OutputManagementState {
    serial: u32,
    managers: Vec<Subscription>,
    /// Runtime adaptive-sync overrides keyed by output name. Cleared on reload.
    pub(crate) adaptive_sync_overrides: HashMap<String, bool>,
}

struct Subscription {
    owner: ClientId,
    manager: Manager,
    stopped: bool,
    heads: HashMap<String, PublishedHead>,
}

struct PublishedHead {
    head: Head,
    modes: Vec<(Mode, WlMode)>,
    enabled: bool,
    current_mode: Option<Mode>,
    position: Point<i32, smithay::utils::Logical>,
    transform: Transform,
    scale: f64,
    adaptive_sync: bool,
}

#[derive(Clone)]
pub(crate) struct HeadData {
    name: String,
}

#[derive(Clone)]
pub(crate) struct ModeData {
    head_name: String,
    mode: Mode,
}

#[derive(Clone, Debug, Default)]
struct PendingHeadProps {
    mode: Option<Mode>,
    custom_mode: bool,
    position: Option<Point<i32, smithay::utils::Logical>>,
    transform: Option<Transform>,
    scale: Option<f64>,
    adaptive_sync: Option<bool>,
}

pub(crate) struct ConfigData {
    inner: Mutex<ConfigState>,
}

struct ConfigState {
    serial: u32,
    used: bool,
    enabled: HashMap<String, PendingHeadProps>,
    disabled: HashSet<String>,
}

pub(crate) struct ConfigHeadData {
    config: Cfg,
    name: String,
    set_flags: Mutex<HeadPropertyFlags>,
}

#[derive(Default)]
struct HeadPropertyFlags {
    mode: bool,
    position: bool,
    transform: bool,
    scale: bool,
    adaptive_sync: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct HeadSnapshot {
    name: String,
    description: String,
    make: String,
    model: String,
    serial_number: String,
    physical_size: (i32, i32),
    modes: Vec<Mode>,
    preferred: Option<Mode>,
    current_mode: Option<Mode>,
    enabled: bool,
    position: Point<i32, smithay::utils::Logical>,
    transform: Transform,
    scale: f64,
    adaptive_sync: bool,
}

impl OutputManagementState {
    pub(crate) fn new(display: &DisplayHandle) -> Self {
        display.create_global::<Villain, Manager, _>(MANAGER_VERSION, ());
        Self {
            serial: 1,
            managers: Vec::new(),
            adaptive_sync_overrides: HashMap::new(),
        }
    }

    pub(crate) fn clear_overrides(&mut self) {
        self.adaptive_sync_overrides.clear();
    }

    pub(crate) fn forget_output(&mut self, output_name: &str) {
        self.adaptive_sync_overrides.remove(output_name);
    }

    pub(crate) fn adaptive_sync_override(&self, output_name: &str) -> Option<bool> {
        self.adaptive_sync_overrides.get(output_name).copied()
    }
}

pub(crate) fn notify_changed(state: &mut Villain) {
    if state.output_mgmt.managers.is_empty() {
        state.output_mgmt.serial = state.output_mgmt.serial.wrapping_add(1);
        return;
    }
    state.output_mgmt.serial = state.output_mgmt.serial.wrapping_add(1);
    let serial = state.output_mgmt.serial;
    let snapshots = snapshot_outputs(state);
    for sub in &mut state.output_mgmt.managers {
        if sub.stopped {
            continue;
        }
        let changed = sync_subscription(sub, &snapshots, &state.display_handle);
        if changed {
            sub.manager.done(serial);
        }
    }
    state.output_mgmt.managers.retain(|s| !s.stopped);
}

fn snapshot_outputs(state: &Villain) -> Vec<HeadSnapshot> {
    let outputs: Vec<Output> = state.space.outputs().cloned().collect();
    outputs
        .into_iter()
        .map(|output| {
            let name = output.name();
            let props = output.physical_properties();
            let modes = output.modes();
            let preferred = output.preferred_mode();
            let current_mode = output.current_mode();
            let position = state
                .space
                .output_geometry(&output)
                .map(|geo| geo.loc)
                .unwrap_or_default();
            let transform = output.current_transform();
            let scale = state.output_scale_for(&output);
            let enabled = !state.output_power.is_powered_off(&name);
            let adaptive_sync = state.desired_vrr(&output);
            HeadSnapshot {
                description: format!("{} {}", props.make, props.model).trim().to_owned(),
                make: props.make,
                model: props.model,
                serial_number: props.serial_number,
                physical_size: (props.size.w, props.size.h),
                name,
                modes,
                preferred,
                current_mode,
                enabled,
                position,
                transform,
                scale,
                adaptive_sync,
            }
        })
        .collect()
}

fn send_initial_head(
    manager: &Manager,
    display: &DisplayHandle,
    snapshot: &HeadSnapshot,
) -> Option<PublishedHead> {
    let client = manager.client()?;
    let head = client
        .create_resource::<Head, _, Villain>(
            display,
            manager.version(),
            HeadData {
                name: snapshot.name.clone(),
            },
        )
        .ok()?;
    manager.head(&head);
    head.name(snapshot.name.clone());
    head.description(snapshot.description.clone());
    head.physical_size(snapshot.physical_size.0, snapshot.physical_size.1);
    if head.version() >= 2 {
        head.make(snapshot.make.clone());
        head.model(snapshot.model.clone());
        head.serial_number(snapshot.serial_number.clone());
    }
    let mut modes = Vec::with_capacity(snapshot.modes.len());
    let mut current_res = None;
    for mode in &snapshot.modes {
        let Ok(res) = client.create_resource::<WlMode, _, Villain>(
            display,
            manager.version().min(3),
            ModeData {
                head_name: snapshot.name.clone(),
                mode: *mode,
            },
        ) else {
            continue;
        };
        head.mode(&res);
        res.size(mode.size.w, mode.size.h);
        res.refresh(mode.refresh);
        if snapshot.preferred == Some(*mode) {
            res.preferred();
        }
        if snapshot.current_mode == Some(*mode) {
            current_res = Some(res.clone());
        }
        modes.push((*mode, res));
    }
    head.enabled(i32::from(snapshot.enabled));
    if snapshot.enabled {
        if let Some(current) = current_res {
            head.current_mode(&current);
        }
        head.position(snapshot.position.x, snapshot.position.y);
        head.transform(to_wl_transform(snapshot.transform));
        head.scale(snapshot.scale);
        if head.version() >= 4 {
            head.adaptive_sync(adaptive_sync_state(snapshot.adaptive_sync));
        }
    }
    Some(PublishedHead {
        head,
        modes,
        enabled: snapshot.enabled,
        current_mode: snapshot.current_mode,
        position: snapshot.position,
        transform: snapshot.transform,
        scale: snapshot.scale,
        adaptive_sync: snapshot.adaptive_sync,
    })
}

fn sync_subscription(
    sub: &mut Subscription,
    snapshots: &[HeadSnapshot],
    display: &DisplayHandle,
) -> bool {
    let mut changed = false;
    let present: HashSet<&str> = snapshots.iter().map(|s| s.name.as_str()).collect();
    sub.heads.retain(|name, published| {
        if present.contains(name.as_str()) {
            return true;
        }
        for (_, mode) in &published.modes {
            if mode.is_alive() {
                mode.finished();
            }
        }
        if published.head.is_alive() {
            published.head.finished();
        }
        changed = true;
        false
    });

    for snapshot in snapshots {
        if let Some(published) = sub.heads.get_mut(&snapshot.name) {
            if published.enabled != snapshot.enabled {
                published.enabled = snapshot.enabled;
                published.head.enabled(i32::from(snapshot.enabled));
                changed = true;
            }
            if snapshot.enabled {
                if published.current_mode != snapshot.current_mode {
                    published.current_mode = snapshot.current_mode;
                    if let Some((_, res)) = snapshot
                        .current_mode
                        .and_then(|m| published.modes.iter().find(|(mode, _)| *mode == m))
                    {
                        published.head.current_mode(res);
                    }
                    changed = true;
                }
                if published.position != snapshot.position {
                    published.position = snapshot.position;
                    published
                        .head
                        .position(snapshot.position.x, snapshot.position.y);
                    changed = true;
                }
                if published.transform != snapshot.transform {
                    published.transform = snapshot.transform;
                    published
                        .head
                        .transform(to_wl_transform(snapshot.transform));
                    changed = true;
                }
                if (published.scale - snapshot.scale).abs() > f64::EPSILON {
                    published.scale = snapshot.scale;
                    published.head.scale(snapshot.scale);
                    changed = true;
                }
                if published.adaptive_sync != snapshot.adaptive_sync {
                    published.adaptive_sync = snapshot.adaptive_sync;
                    if published.head.version() >= 4 {
                        published
                            .head
                            .adaptive_sync(adaptive_sync_state(snapshot.adaptive_sync));
                    }
                    changed = true;
                }
            }
        } else if let Some(published) = send_initial_head(&sub.manager, display, snapshot) {
            sub.heads.insert(snapshot.name.clone(), published);
            changed = true;
        }
    }
    changed
}

fn adaptive_sync_state(enabled: bool) -> head::AdaptiveSyncState {
    if enabled {
        head::AdaptiveSyncState::Enabled
    } else {
        head::AdaptiveSyncState::Disabled
    }
}

fn to_wl_transform(transform: Transform) -> wl_output::Transform {
    match transform {
        Transform::Normal => wl_output::Transform::Normal,
        Transform::_90 => wl_output::Transform::_90,
        Transform::_180 => wl_output::Transform::_180,
        Transform::_270 => wl_output::Transform::_270,
        Transform::Flipped => wl_output::Transform::Flipped,
        Transform::Flipped90 => wl_output::Transform::Flipped90,
        Transform::Flipped180 => wl_output::Transform::Flipped180,
        Transform::Flipped270 => wl_output::Transform::Flipped270,
    }
}

fn from_wl_transform(transform: wl_output::Transform) -> Transform {
    match transform {
        wl_output::Transform::Normal => Transform::Normal,
        wl_output::Transform::_90 => Transform::_90,
        wl_output::Transform::_180 => Transform::_180,
        wl_output::Transform::_270 => Transform::_270,
        wl_output::Transform::Flipped => Transform::Flipped,
        wl_output::Transform::Flipped90 => Transform::Flipped90,
        wl_output::Transform::Flipped180 => Transform::Flipped180,
        wl_output::Transform::Flipped270 => Transform::Flipped270,
        _ => Transform::Normal,
    }
}

fn validate_config(
    enabled: &HashMap<String, PendingHeadProps>,
    disabled: &HashSet<String>,
    known_outputs: &HashSet<String>,
) -> Result<(), cfg::Error> {
    for name in known_outputs {
        if !enabled.contains_key(name) && !disabled.contains(name) {
            return Err(cfg::Error::UnconfiguredHead);
        }
    }
    Ok(())
}

fn check_applyable(
    enabled: &HashMap<String, PendingHeadProps>,
    known_outputs: &HashSet<String>,
) -> bool {
    if enabled.is_empty() {
        return false;
    }
    for (name, props) in enabled {
        if !known_outputs.contains(name) {
            return false;
        }
        if props.custom_mode {
            return false;
        }
    }
    true
}

impl GlobalDispatch<Manager, ()> for Villain {
    fn bind(
        state: &mut Self,
        display: &DisplayHandle,
        client: &Client,
        resource: New<Manager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let manager = init.init(resource, ());
        let owner = client.id();
        if state
            .output_mgmt
            .managers
            .iter()
            .filter(|sub| sub.owner == owner)
            .count()
            >= MAX_MANAGERS_PER_CLIENT
        {
            manager.finished();
            return;
        }
        let mut sub = Subscription {
            owner,
            manager: manager.clone(),
            stopped: false,
            heads: HashMap::new(),
        };
        let snapshots = snapshot_outputs(state);
        sync_subscription(&mut sub, &snapshots, display);
        manager.done(state.output_mgmt.serial);
        state.output_mgmt.managers.push(sub);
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
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::CreateConfiguration { id, serial } => {
                init.init(
                    id,
                    ConfigData {
                        inner: Mutex::new(ConfigState {
                            serial,
                            used: false,
                            enabled: HashMap::new(),
                            disabled: HashSet::new(),
                        }),
                    },
                );
            }
            manager::Request::Stop => {
                if let Some(sub) = state
                    .output_mgmt
                    .managers
                    .iter_mut()
                    .find(|sub| sub.manager == *manager)
                {
                    sub.stopped = true;
                }
                manager.finished();
                state.output_mgmt.managers.retain(|sub| !sub.stopped);
            }
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &Manager, _: &()) {
        state
            .output_mgmt
            .managers
            .retain(|sub| sub.manager != *resource);
    }
}

impl Dispatch<Head, HeadData> for Villain {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Head,
        _: head::Request,
        _: &HeadData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<WlMode, ModeData> for Villain {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WlMode,
        _: mode::Request,
        _: &ModeData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<Cfg, ConfigData> for Villain {
    fn request(
        state: &mut Self,
        _: &Client,
        config: &Cfg,
        request: cfg::Request,
        data: &ConfigData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            cfg::Request::EnableHead { id, head } => {
                let Some(head_data) = head.data::<HeadData>() else {
                    init.init(
                        id,
                        ConfigHeadData {
                            config: config.clone(),
                            name: String::new(),
                            set_flags: Mutex::new(HeadPropertyFlags::default()),
                        },
                    );
                    return;
                };
                let mut inner = data.inner.lock().unwrap();
                if inner.used {
                    config.post_error(
                        cfg::Error::AlreadyUsed,
                        "configuration already applied or tested",
                    );
                    init.init(
                        id,
                        ConfigHeadData {
                            config: config.clone(),
                            name: String::new(),
                            set_flags: Mutex::new(HeadPropertyFlags::default()),
                        },
                    );
                    return;
                }
                if inner.enabled.contains_key(&head_data.name)
                    || inner.disabled.contains(&head_data.name)
                {
                    config.post_error(
                        cfg::Error::AlreadyConfiguredHead,
                        "head was already configured",
                    );
                }
                inner.enabled.entry(head_data.name.clone()).or_default();
                init.init(
                    id,
                    ConfigHeadData {
                        config: config.clone(),
                        name: head_data.name.clone(),
                        set_flags: Mutex::new(HeadPropertyFlags::default()),
                    },
                );
            }
            cfg::Request::DisableHead { head } => {
                let Some(head_data) = head.data::<HeadData>() else {
                    return;
                };
                let mut inner = data.inner.lock().unwrap();
                if inner.used {
                    config.post_error(
                        cfg::Error::AlreadyUsed,
                        "configuration already applied or tested",
                    );
                    return;
                }
                if inner.enabled.contains_key(&head_data.name)
                    || inner.disabled.contains(&head_data.name)
                {
                    config.post_error(
                        cfg::Error::AlreadyConfiguredHead,
                        "head was already configured",
                    );
                    return;
                }
                inner.disabled.insert(head_data.name.clone());
            }
            cfg::Request::Test | cfg::Request::Apply => {
                let is_apply = matches!(request, cfg::Request::Apply);
                let (serial, enabled, disabled) = {
                    let mut inner = data.inner.lock().unwrap();
                    if inner.used {
                        config.post_error(
                            cfg::Error::AlreadyUsed,
                            "configuration already applied or tested",
                        );
                        return;
                    }
                    inner.used = true;
                    (inner.serial, inner.enabled.clone(), inner.disabled.clone())
                };
                if serial != state.output_mgmt.serial {
                    config.cancelled();
                    return;
                }
                let known: HashSet<String> = state.space.outputs().map(Output::name).collect();
                if let Err(error) = validate_config(&enabled, &disabled, &known) {
                    config.post_error(error, "not all output heads were configured");
                    return;
                }
                if !check_applyable(&enabled, &known) {
                    config.failed();
                    return;
                }
                if !is_apply {
                    config.succeeded();
                    return;
                }
                if apply_runtime_config(state, &enabled, &disabled) {
                    config.succeeded();
                    notify_changed(state);
                } else {
                    config.failed();
                }
            }
            cfg::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<CfgHead, ConfigHeadData> for Villain {
    fn request(
        state: &mut Self,
        _: &Client,
        cfg_head: &CfgHead,
        request: cfg_head::Request,
        data: &ConfigHeadData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(cfg_data) = data.config.data::<ConfigData>() else {
            return;
        };
        let mut inner = cfg_data.inner.lock().unwrap();
        if inner.used {
            data.config.post_error(
                cfg::Error::AlreadyUsed,
                "configuration already applied or tested",
            );
            return;
        }
        let mut flags = data.set_flags.lock().unwrap();
        let Some(props) = inner.enabled.get_mut(&data.name) else {
            return;
        };
        match request {
            cfg_head::Request::SetMode { mode } => {
                if flags.mode {
                    cfg_head.post_error(cfg_head::Error::AlreadySet, "mode already set");
                    return;
                }
                flags.mode = true;
                let Some(mode_data) = mode.data::<ModeData>() else {
                    cfg_head.post_error(cfg_head::Error::InvalidMode, "unknown mode");
                    return;
                };
                if mode_data.head_name != data.name {
                    cfg_head
                        .post_error(cfg_head::Error::InvalidMode, "mode does not belong to head");
                    return;
                }
                props.mode = Some(mode_data.mode);
            }
            cfg_head::Request::SetCustomMode {
                width,
                height,
                refresh,
            } => {
                if flags.mode {
                    cfg_head.post_error(cfg_head::Error::AlreadySet, "mode already set");
                    return;
                }
                flags.mode = true;
                if width <= 0 || height <= 0 || refresh < 0 {
                    cfg_head.post_error(
                        cfg_head::Error::InvalidCustomMode,
                        "invalid custom mode dimensions or refresh",
                    );
                    return;
                }
                // Check if the requested mode matches an advertised mode; otherwise mark custom.
                let matched = state
                    .space
                    .outputs()
                    .find(|output| output.name() == data.name)
                    .and_then(|output| {
                        output.modes().into_iter().find(|mode| {
                            mode.size.w == width
                                && mode.size.h == height
                                && (refresh == 0 || mode.refresh == refresh)
                        })
                    });
                if let Some(mode) = matched {
                    props.mode = Some(mode);
                } else {
                    props.custom_mode = true;
                }
            }
            cfg_head::Request::SetPosition { x, y } => {
                if flags.position {
                    cfg_head.post_error(cfg_head::Error::AlreadySet, "position already set");
                    return;
                }
                flags.position = true;
                props.position = Some((x, y).into());
            }
            cfg_head::Request::SetTransform { transform } => {
                if flags.transform {
                    cfg_head.post_error(cfg_head::Error::AlreadySet, "transform already set");
                    return;
                }
                flags.transform = true;
                match transform {
                    WEnum::Value(value) => props.transform = Some(from_wl_transform(value)),
                    WEnum::Unknown(_) => {
                        cfg_head.post_error(
                            cfg_head::Error::InvalidTransform,
                            "invalid output transform",
                        );
                    }
                }
            }
            cfg_head::Request::SetScale { scale } => {
                if flags.scale {
                    cfg_head.post_error(cfg_head::Error::AlreadySet, "scale already set");
                    return;
                }
                flags.scale = true;
                if !scale.is_finite() || scale <= 0.0 {
                    cfg_head.post_error(
                        cfg_head::Error::InvalidScale,
                        "output scale must be positive and finite",
                    );
                    return;
                }
                props.scale = Some(scale);
            }
            cfg_head::Request::SetAdaptiveSync { state: sync_state } => {
                if flags.adaptive_sync {
                    cfg_head.post_error(cfg_head::Error::AlreadySet, "adaptive sync already set");
                    return;
                }
                flags.adaptive_sync = true;
                match sync_state {
                    WEnum::Value(head::AdaptiveSyncState::Enabled) => {
                        props.adaptive_sync = Some(true);
                    }
                    WEnum::Value(head::AdaptiveSyncState::Disabled) => {
                        props.adaptive_sync = Some(false);
                    }
                    _ => {
                        cfg_head.post_error(
                            cfg_head::Error::InvalidAdaptiveSyncState,
                            "invalid adaptive sync state",
                        );
                    }
                }
            }
            _ => {}
        }
    }
}

fn apply_runtime_config(
    state: &mut Villain,
    enabled: &HashMap<String, PendingHeadProps>,
    disabled: &HashSet<String>,
) -> bool {
    let outputs: Vec<Output> = state.space.outputs().cloned().collect();
    // Apply DRM mode changes first so we can fail cleanly before mutating Space.
    if let Some(tty) = state.tty.as_mut() {
        for (name, props) in enabled {
            if let Some(mode) = props.mode
                && !tty.set_runtime_mode(name, mode)
            {
                return false;
            }
        }
    }
    for name in disabled {
        state.output_power.set_powered_off(name, true);
    }
    let mut primary_size = None;
    for output in &outputs {
        let name = output.name();
        let Some(props) = enabled.get(&name) else {
            continue;
        };
        state.output_power.set_powered_off(&name, false);
        let new_transform = props.transform;
        let new_scale = props.scale.map(Scale::Fractional);
        let new_position = props.position;
        if new_transform.is_some() || new_scale.is_some() || new_position.is_some() {
            output.change_current_state(props.mode, new_transform, new_scale, new_position);
        }
        let loc = new_position.unwrap_or_else(|| {
            state
                .space
                .output_geometry(output)
                .map(|geo| geo.loc)
                .unwrap_or_default()
        });
        state.space.map_output(output, loc);
        if let Some(sync) = props.adaptive_sync {
            state
                .output_mgmt
                .adaptive_sync_overrides
                .insert(name.clone(), sync);
        }
        if primary_size.is_none()
            && let Some(mode) = output.current_mode()
        {
            let transformed = output.current_transform().transform_size(mode.size);
            let scale = state.output_scale_for(output);
            primary_size = Some(crate::render::output_logical_size(transformed, scale));
        }
    }
    if let Some(size) = primary_size {
        state.output_size = size;
        state.pointer_location = state.clamp_to_outputs(state.pointer_location);
    }
    if let Some(tty) = state.tty.as_mut() {
        tty.refresh_damage();
    }
    state.relayout_active_workspace();
    state.publish_output_scale();
    state.request_repaint();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_complete_configuration_and_rejects_empty_enable_set() {
        let known: HashSet<String> = ["eDP-1", "DP-1"].into_iter().map(String::from).collect();
        let mut enabled = HashMap::new();
        enabled.insert("eDP-1".into(), PendingHeadProps::default());
        let mut disabled = HashSet::new();

        // Missing DP-1.
        assert_eq!(
            validate_config(&enabled, &disabled, &known),
            Err(cfg::Error::UnconfiguredHead)
        );
        // Complete with DP-1 disabled.
        disabled.insert("DP-1".into());
        assert_eq!(validate_config(&enabled, &disabled, &known), Ok(()));
        assert!(check_applyable(&enabled, &known));

        // Disabling every output is rejected at test/apply time.
        enabled.clear();
        disabled.insert("eDP-1".into());
        assert_eq!(validate_config(&enabled, &disabled, &known), Ok(()));
        assert!(!check_applyable(&enabled, &known));
    }

    #[test]
    fn rejects_custom_mode_at_apply_time() {
        let known: HashSet<String> = ["eDP-1"].into_iter().map(String::from).collect();
        let mut enabled = HashMap::new();
        enabled.insert(
            "eDP-1".into(),
            PendingHeadProps {
                custom_mode: true,
                ..Default::default()
            },
        );
        assert!(!check_applyable(&enabled, &known));
    }
}
