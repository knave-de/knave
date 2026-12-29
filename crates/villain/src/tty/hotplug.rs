//! Match DRM outputs to the connectors that are plugged in, at startup and
//! whenever udev or a resume reports a change.

use super::*;
use smithay::reexports::{calloop::timer::TimeoutAction, wayland_server::backend::GlobalId};
use std::time::Duration;

/// How long a removed `wl_output` global stays bindable. A client may already
/// have a bind in flight, and binding a freed global is a fatal protocol error.
const GLOBAL_GRACE: Duration = Duration::from_secs(5);

/// An output clients know about, with or without a CRTC driving it.
pub(super) struct Advertised {
    pub(super) output: Output,
    pub(super) global: GlobalId,
}

/// Outputs to publish after a scan changed what is connected.
pub(super) struct Changes {
    /// Outputs that stay mapped, in layout order.
    outputs: Vec<Output>,
    added: Vec<Output>,
    /// Outputs that no longer exist.
    retired: Vec<Advertised>,
    /// Connector names whose CRTC state was lost, even if the output remains.
    lost_scanout: Vec<String>,
}

impl Tty {
    /// Bring `outputs` in line with the connected connectors.
    pub(super) fn reconcile(
        &mut self,
        state: &mut Villain,
    ) -> Result<Option<Changes>, Box<dyn Error>> {
        let resources = self.drm.resource_handles()?;
        let mut connected = Vec::new();
        let mut unknown = Vec::new();
        for handle in resources.connectors() {
            match self.drm.get_connector(*handle, true) {
                Ok(info)
                    if info.state() == connector::State::Connected && !info.modes().is_empty() =>
                {
                    connected.push(info);
                }
                Ok(_) => {}
                // Dock connectors can vanish between the two ioctls. Another
                // event follows, so keep whatever is on screen until then.
                Err(error) => {
                    tracing::warn!(connector = ?handle, %error, "could not probe connector");
                    unknown.push(*handle);
                }
            }
        }

        let before = self.advertised_outputs();
        let mut lost_scanout = Vec::new();
        let mut retired = Vec::new();
        for mut entry in std::mem::take(&mut self.outputs) {
            if let Some(info) = connected
                .iter()
                .find(|info| info.handle() == entry.connector)
            {
                // A different monitor can replace the old one between two scans.
                if !info.modes().contains(&entry.surface.pending_mode()) {
                    entry.mode_check_pending = true;
                }
                self.outputs.push(entry);
            } else if unknown.contains(&entry.connector) {
                self.outputs.push(entry);
            } else {
                tracing::info!(output = %entry.output.name(), "display disconnected");
                lost_scanout.push(entry.output.name());
                if entry.hdr.active {
                    entry.hdr.restore_sdr(&self.drm, entry.connector);
                }
                // Dropping the surface disables its CRTC for the next display.
                retired.push(Advertised {
                    output: entry.output,
                    global: entry.global,
                });
            }
        }
        retired.extend(self.placeholder.take());

        for info in &connected {
            if self
                .outputs
                .iter()
                .any(|entry| entry.connector == info.handle())
            {
                continue;
            }
            let name = connector_output_name(info.interface(), info.interface_id());
            // Reuse the placeholder so its windows and panels never move.
            let known = retired
                .iter()
                .position(|entry| entry.output.name() == name)
                .map(|index| retired.remove(index));
            if let Some(known) = self.attach(state, &resources, info, name, known) {
                retired.push(known);
            }
        }
        if self.outputs.is_empty() && !retired.is_empty() {
            // Monitors that power off can disconnect. Windows and panels need an
            // output to live on, so the first one stays until a display returns.
            self.placeholder = Some(retired.remove(0));
        }
        // The same monitors then get the same workspaces in any plug order.
        self.outputs.sort_by_key(|entry| {
            resources
                .connectors()
                .iter()
                .position(|handle| *handle == entry.connector)
        });

        let outputs = self.advertised_outputs();
        if outputs == before && lost_scanout.is_empty() {
            return Ok(None);
        }
        let added = outputs
            .iter()
            .filter(|output| !before.contains(output))
            .cloned()
            .collect();
        Ok(Some(Changes {
            outputs,
            added,
            retired,
            lost_scanout,
        }))
    }

    fn advertised_outputs(&self) -> Vec<Output> {
        self.outputs
            .iter()
            .map(|entry| &entry.output)
            .chain(self.placeholder.as_ref().map(|entry| &entry.output))
            .cloned()
            .collect()
    }

    /// Drive `info` with a free CRTC. Returns `known` when no CRTC could be used.
    fn attach(
        &mut self,
        state: &mut Villain,
        resources: &smithay::reexports::drm::control::ResourceHandles,
        info: &connector::Info,
        name: String,
        known: Option<Advertised>,
    ) -> Option<Advertised> {
        let rules = &state.config.output.display;
        let Some(mode) =
            select_connector_mode(info.modes(), resolve_output_mode(rules, &name), &name)
        else {
            return known;
        };
        let Some(surface) = self.scanout_surface(resources, info, mode) else {
            tracing::warn!(output = %name, "connected display has no usable CRTC; leaving it dark");
            return known;
        };
        let crtc = surface.crtc();
        clear_cursor_planes(surface.surface());
        let vrr_support = query_vrr_support(&surface, info.handle(), &name);
        resync_vrr_cache(&self.drm, &surface, crtc, &name);
        let mut hdr = crate::drm_hdr::DrmHdrState::probe(&self.drm, info.handle());
        if crate::color_management::resolve_hdr_enabled(rules, &name) {
            hdr.sync(&self.drm, info.handle(), &name, true);
        }
        let is_internal = crate::tablet_touch::is_internal_connector(info.interface());
        if is_internal {
            state.mark_internal_output(name.clone());
        }
        let wl_mode = Mode {
            size: (i32::from(mode.size().0), i32::from(mode.size().1)).into(),
            refresh: mode_refresh_mhz(&mode) as i32,
        };
        let Advertised { output, global } = known.unwrap_or_else(|| {
            let output = Output::new(
                name,
                PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: "Villain".into(),
                    model: "DRM/KMS".into(),
                    serial_number: String::new(),
                },
            );
            let global = output.create_global::<Villain>(&state.display_handle);
            Advertised { output, global }
        });
        output.change_current_state(Some(wl_mode), None, None, None);
        output.set_preferred(wl_mode);
        tracing::info!(
            output = %output.name(),
            ?crtc,
            mode = ?mode.size(),
            refresh_mhz = wl_mode.refresh,
            "display connected"
        );
        self.outputs.push(DrmOutput {
            surface,
            connector: info.handle(),
            damage: OutputDamageTracker::from_output(&output),
            output,
            global,
            vrr: crate::vrr::VrrState::new(vrr_support),
            hdr,
            mode_check_pending: false,
            pending: false,
            lock_flip: false,
            dirty: true,
            is_internal,
            lid_powered_down: false,
            runtime_powered_down: false,
        });
        None
    }

    fn scanout_surface(
        &mut self,
        resources: &smithay::reexports::drm::control::ResourceHandles,
        info: &connector::Info,
        mode: smithay::reexports::drm::control::Mode,
    ) -> Option<BufferedSurface> {
        for encoder in info.encoders() {
            let Ok(encoder) = self.drm.get_encoder(*encoder) else {
                continue;
            };
            for crtc in resources.filter_crtcs(encoder.possible_crtcs()) {
                if self
                    .outputs
                    .iter()
                    .any(|entry| entry.surface.crtc() == crtc)
                {
                    continue;
                }
                let surface = match self.drm.create_surface(crtc, mode, &[info.handle()]) {
                    Ok(surface) => surface,
                    Err(error) => {
                        tracing::debug!(?crtc, %error, "CRTC unusable for connector");
                        continue;
                    }
                };
                match GbmBufferedSurface::new(
                    surface,
                    self.allocator.clone(),
                    &[Fourcc::Argb8888, Fourcc::Abgr8888],
                    self.renderer
                        .egl_context()
                        .dmabuf_render_formats()
                        .iter()
                        .copied(),
                ) {
                    Ok(surface) => return Some(surface),
                    Err(error) => {
                        tracing::warn!(?crtc, %error, "could not allocate display buffers");
                    }
                }
            }
        }
        None
    }

    /// The output kept for windows and panels while no display is connected.
    pub(super) fn placeholder(&self) -> Option<&Output> {
        self.placeholder.as_ref().map(|entry| &entry.output)
    }
}

/// Apply a scan requested by udev or a session resume.
pub(crate) fn reconcile_if_needed(state: &mut Villain) {
    // Connectors belong to another DRM master while the session is inactive.
    if !state
        .tty
        .as_ref()
        .is_some_and(|tty| tty.active && tty.rescan)
    {
        return;
    }
    let Some(mut tty) = state.tty.take() else {
        return;
    };
    tty.rescan = false;
    let changes = tty.reconcile(state);
    state.tty = Some(tty);
    match changes {
        Ok(Some(changes)) => publish(state, changes),
        Ok(None) => state.request_repaint(),
        Err(error) => tracing::warn!(%error, "could not scan displays"),
    }
}

fn publish(state: &mut Villain, changes: Changes) {
    let Changes {
        outputs,
        added,
        retired,
        lost_scanout,
    } = changes;
    for name in &lost_scanout {
        crate::gamma_control::output_lost(state, name);
        state.output_power.output_lost(name);
        state.output_mgmt.forget_output(name);
    }
    let removed: Vec<Output> = retired.iter().map(|entry| entry.output.clone()).collect();
    for output in &removed {
        state.input_ext.internal_outputs.remove(&output.name());
    }
    state.replace_outputs(&outputs, &added, &removed);
    for entry in retired {
        let global = entry.global;
        state
            .display_handle
            .disable_global::<Villain>(global.clone());
        let expired = global.clone();
        if let Err(error) = state.loop_handle.insert_source(
            smithay::reexports::calloop::timer::Timer::from_duration(GLOBAL_GRACE),
            move |_, _, state| {
                state
                    .display_handle
                    .remove_global::<Villain>(expired.clone());
                TimeoutAction::Drop
            },
        ) {
            tracing::warn!(%error, "could not schedule output global removal");
            state.display_handle.remove_global::<Villain>(global);
        }
    }
}
