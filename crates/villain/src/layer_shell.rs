//! Output-owned desktop surfaces, independent of workspace membership.
use crate::{focus::KeyboardFocus, state::Villain};
use knave_desktop_api::ShellPanel;
use smithay::{
    backend::renderer::utils::with_renderer_surface_state,
    desktop::{LayerSurface, WindowSurfaceType, layer_map_for_output},
    output::Output,
    reexports::wayland_server::protocol::{wl_output::WlOutput, wl_surface::WlSurface},
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
    wayland::shell::wlr_layer::{
        self, KeyboardInteractivity, Layer, WlrLayerShellHandler, WlrLayerShellState,
    },
};

pub struct ShellSurface {
    pub layer: LayerSurface,
    pub output: Output,
    pub mapped: bool,
    pub hide_pending: bool,
    panel_output: Option<Output>,
    /// The client chose this output, so the surface goes away with it.
    pinned: bool,
}

impl WlrLayerShellHandler for Villain {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: wlr_layer::LayerSurface,
        output: Option<WlOutput>,
        layer: Layer,
        namespace: String,
    ) {
        tracing::info!(%namespace, ?layer, "new layer surface");
        let pinned = output.is_some();
        let requested = output
            .and_then(|o| Output::from_resource(&o))
            .filter(|o| self.space.outputs().any(|candidate| candidate == o));
        if pinned && requested.is_none() {
            // The display was unplugged while this request was in flight.
            surface.send_close();
            return;
        }
        let output = requested.or_else(|| {
            if (namespace == "knave-shell-overview" && self.overview_visible)
                || namespace == knave_desktop_api::notifications::CENTER_LAYER_NAMESPACE
            {
                self.output_for_workspace(self.active_workspace).cloned()
            } else {
                self.space.outputs().next().cloned()
            }
        });
        let Some(output) = output else {
            surface.send_close();
            return;
        };
        self.shell_surfaces.push(ShellSurface {
            layer: LayerSurface::new(surface, namespace),
            output,
            mapped: false,
            hide_pending: false,
            panel_output: None,
            pinned,
        });
    }

    fn layer_destroyed(&mut self, surface: wlr_layer::LayerSurface) {
        let was_overview = self.shell_surfaces.iter().any(|entry| {
            entry.layer.layer_surface() == &surface
                && entry.layer.namespace() == "knave-shell-overview"
        });
        let had_keyboard_focus = self.keyboard.current_focus()
            == Some(KeyboardFocus::Wayland(surface.wl_surface().clone()));
        self.dismiss_layer_popups(surface.wl_surface());
        if was_overview {
            self.overview_motion.clear();
            self.overview_panes.clear();
            self.pending_overview_panes = None;
            self.overview_visible = false;
            self.overview_reopen_pending = false;
            self.desktop_state_dirty = true;
            self.request_repaint();
        }
        self.shell_surfaces.retain(|entry| {
            if entry.layer.layer_surface() == &surface {
                layer_map_for_output(&entry.output).unmap_layer(&entry.layer);
                false
            } else {
                true
            }
        });
        self.relayout_active_workspace();
        if had_keyboard_focus {
            self.restore_active_workspace_focus();
        }
    }
}

impl Villain {
    pub fn layer_commit(&mut self, surface: &WlSurface) -> bool {
        let Some(index) = self
            .shell_surfaces
            .iter()
            .position(|e| e.layer.wl_surface() == surface)
        else {
            return false;
        };
        let mapped =
            with_renderer_surface_state(surface, |s| s.buffer().is_some()).unwrap_or(false);
        let entry = &mut self.shell_surfaces[index];
        if mapped
            && let Some(panel_output) = &entry.panel_output
            && entry.output != *panel_output
        {
            layer_map_for_output(&entry.output).unmap_layer(&entry.layer);
            entry.output = panel_output.clone();
        }
        let workspace = self.workspace_on_output(&self.shell_surfaces[index].output);
        let old_area = self.workspace_usable_area(workspace);
        let entry = &mut self.shell_surfaces[index];
        let mut reopen_overview = false;
        let was_mapped = entry.mapped;
        {
            let mut map = layer_map_for_output(&entry.output);
            if was_mapped && !mapped {
                map.unmap_layer(&entry.layer);
            } else {
                // Arrange even the initial bufferless commit to negotiate its size.
                map.map_layer(&entry.layer)
                    .expect("layer belongs to its assigned output");
                map.arrange();
                if !smithay::wayland::compositor::with_states(surface, |states| {
                    states
                        .data_map
                        .get::<wlr_layer::LayerSurfaceData>()
                        .unwrap()
                        .lock()
                        .unwrap()
                        .initial_configure_sent
                }) {
                    entry.layer.layer_surface().send_configure();
                }
                if !mapped {
                    map.unmap_layer(&entry.layer);
                }
            }
        }
        entry.mapped = mapped;
        let overview = entry.layer.namespace() == "knave-shell-overview";
        if mapped && overview {
            let previous = self
                .pending_overview_panes
                .take()
                .map(|panes| std::mem::replace(&mut self.overview_panes, panes));
            self.overview_panes_committed(was_mapped, previous);
        }
        if !mapped && overview {
            let entry = &mut self.shell_surfaces[index];
            self.overview_panes.clear();
            self.pending_overview_panes = None;
            // A late unmap can acknowledge an earlier hide after Super reopened it.
            let expected_hide = std::mem::take(&mut entry.hide_pending);
            reopen_overview = was_mapped && expected_hide && self.overview_reopen_pending;
            if was_mapped && !expected_hide && self.overview_visible {
                self.overview_visible = false;
                self.desktop_state_dirty = true;
            }
        }
        if was_mapped && !mapped {
            self.dismiss_layer_popups(surface);
        }
        if reopen_overview {
            self.set_overview_visible(true);
        }
        if mapped != was_mapped || self.workspace_usable_area(workspace) != old_area {
            self.relayout_active_workspace();
        } else {
            self.refresh_pointer(0);
        }
        if !self.keyboard.is_grabbed()
            && let Some(focus) = self.exclusive_layer_focus()
            && self.keyboard.current_focus().as_ref() != Some(&focus)
        {
            self.release_pointer_buttons();
            self.focus_layer(focus);
        } else if was_mapped
            && !mapped
            && self.keyboard.current_focus() == Some(KeyboardFocus::Wayland(surface.clone()))
        {
            self.restore_active_workspace_focus();
        }
        self.request_repaint();
        true
    }

    fn dismiss_layer_popups(&mut self, surface: &WlSurface) {
        for (popup, _) in smithay::desktop::PopupManager::popups_for_surface(surface) {
            let _ = smithay::desktop::PopupManager::dismiss_popup(surface, &popup);
        }
        if self
            .keyboard
            .grab_start_data()
            .is_some_and(|start| start.focus == Some(KeyboardFocus::Wayland(surface.clone())))
        {
            self.keyboard.clone().unset_grab(self);
            self.release_pointer_buttons();
        }
    }

    /// Close surfaces that belong to removed outputs and move the ones the
    /// compositor placed there to `fallback`.
    pub(crate) fn evacuate_layers(&mut self, removed: &[Output], fallback: &Output) {
        for entry in std::mem::take(&mut self.shell_surfaces) {
            let mut entry = entry;
            if entry
                .panel_output
                .as_ref()
                .is_some_and(|output| removed.contains(output))
            {
                entry.panel_output = None;
            }
            if !removed.contains(&entry.output) {
                self.shell_surfaces.push(entry);
                continue;
            }
            layer_map_for_output(&entry.output).unmap_layer(&entry.layer);
            if entry.pinned {
                entry.layer.layer_surface().send_close();
                let surface = entry.layer.wl_surface().clone();
                self.dismiss_layer_popups(&surface);
                continue;
            }
            let mut map = layer_map_for_output(fallback);
            if let Err(error) = map.map_layer(&entry.layer) {
                tracing::warn!(%error, output = fallback.name(), "could not move layer surface");
            } else if !entry.mapped {
                map.unmap_layer(&entry.layer);
            }
            drop(map);
            entry.output = fallback.clone();
            self.shell_surfaces.push(entry);
        }
    }

    pub fn arrange_layers(&mut self) {
        for output in self.space.outputs() {
            layer_map_for_output(output).arrange();
        }
    }

    pub(crate) fn place_panel(
        &mut self,
        panel: ShellPanel,
        output: &str,
    ) -> Result<(), &'static str> {
        let output = self
            .space
            .outputs()
            .find(|candidate| candidate.name() == output)
            .cloned()
            .ok_or("panel output is unavailable")?;
        let namespace = match panel {
            ShellPanel::QuickSettings => "knave-shell-quick-settings",
            ShellPanel::Notifications => knave_desktop_api::notifications::CENTER_LAYER_NAMESPACE,
        };
        let entry = self
            .shell_surfaces
            .iter_mut()
            .find(|entry| entry.layer.namespace() == namespace)
            .ok_or("panel surface is unavailable")?;
        // Toggling a panel that is already open closes it on its current output.
        if entry.mapped
            && entry.layer.cached_state().keyboard_interactivity == KeyboardInteractivity::Exclusive
        {
            return Ok(());
        }
        entry.panel_output = Some(output.clone());
        if entry.mapped || entry.output == output {
            return Ok(());
        }
        layer_map_for_output(&entry.output).unmap_layer(&entry.layer);
        {
            let mut target = layer_map_for_output(&output);
            target
                .map_layer(&entry.layer)
                .expect("panel was removed from its previous layer map");
            target.unmap_layer(&entry.layer);
        }
        entry.output = output;
        self.refresh_pointer(0);
        self.request_repaint();
        Ok(())
    }

    pub fn usable_area(&self) -> Rectangle<i32, Logical> {
        let mut area = self.workspace_usable_area(self.active_workspace);
        area.loc += self.workspace_output_geometry(self.active_workspace).loc;
        area
    }

    pub(crate) fn workspace_usable_area(&self, workspace: usize) -> Rectangle<i32, Logical> {
        let mut area = self
            .output_for_workspace(workspace)
            .map(|output| layer_map_for_output(output).non_exclusive_zone())
            .unwrap_or_else(|| Rectangle::from_size(self.output_size));
        area.size.w = area.size.w.max(1);
        area.size.h = area.size.h.max(1);
        area
    }

    pub(crate) fn overview_output(&self) -> Option<&Output> {
        self.shell_surfaces
            .iter()
            .find(|entry| entry.layer.namespace() == "knave-shell-overview")
            .map(|entry| &entry.output)
    }

    pub(crate) fn overview_geometry(&self) -> Rectangle<i32, Logical> {
        if self.outputs_extended()
            && let Some(geometry) = self
                .overview_output()
                .and_then(|output| self.space.output_geometry(output))
        {
            return geometry;
        }
        self.workspace_output_geometry(self.active_workspace)
    }

    pub(crate) fn overview_workspace(&self) -> usize {
        self.overview_output()
            .map_or(self.active_workspace, |output| {
                self.workspace_on_output(output)
            })
    }

    pub(crate) fn place_overview_on_focused_output(&mut self) {
        if !self.outputs_extended() {
            return;
        }
        let Some(output) = self.output_for_workspace(self.active_workspace).cloned() else {
            return;
        };
        self.place_overview_on_output(output);
    }

    pub(crate) fn place_overview_on_output(&mut self, output: Output) {
        let Some(entry) = self
            .shell_surfaces
            .iter_mut()
            .find(|entry| entry.layer.namespace() == "knave-shell-overview" && !entry.mapped)
        else {
            return;
        };
        if entry.output == output {
            return;
        }

        layer_map_for_output(&entry.output).unmap_layer(&entry.layer);
        // Arrange the hidden surface to send its new configure before it draws
        // again. The first attached buffer maps it through layer_commit.
        let mut target = layer_map_for_output(&output);
        if let Err(error) = target.map_layer(&entry.layer) {
            tracing::warn!(%error, output = output.name(), "could not place Overview");
            return;
        }
        target.unmap_layer(&entry.layer);
        drop(target);
        entry.output = output;
        self.overview_panes.clear();
        self.pending_overview_panes = None;
        self.desktop_state_dirty = true;
    }

    pub(crate) fn overview_mapped(&self) -> bool {
        self.shell_surfaces
            .iter()
            .any(|entry| entry.mapped && entry.layer.namespace() == "knave-shell-overview")
    }

    pub(crate) fn notification_banner_allowed(&self, output: &Output) -> bool {
        let outputs: Vec<Output> = if let Some(layout) = &self.output_layout {
            layout.outputs().to_vec()
        } else {
            self.space.outputs().cloned().collect()
        };
        let names: Vec<String> = outputs
            .iter()
            .filter(|candidate| !self.is_output_disabled_by_lid(candidate))
            .map(Output::name)
            .collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let focused = self
            .output_for_workspace(self.active_workspace)
            .map(Output::name);
        let target = output.name();
        self.config
            .notifications
            .resolve_banner_outputs(&refs, focused.as_deref(), self.outputs_mirrored())
            .into_iter()
            .any(|allowed| allowed == target)
    }

    pub fn layer_surface_visible(&self, surface: &WlSurface) -> bool {
        let hidden = |entry: &ShellSurface| {
            (entry.layer.namespace() == knave_desktop_api::notifications::BANNER_LAYER_NAMESPACE
                && !self.notification_banner_allowed(&entry.output))
                || (self.workspace_has_fullscreen(self.workspace_on_output(&entry.output))
                    && (entry.layer.layer() == Layer::Top
                        || entry.layer.namespace() == "knave-shell-bar"))
        };

        // Rendering and hit-testing call this while iterating a locked LayerMap.
        // Check root surfaces before asking LayerMap about descendants so that
        // the common path never tries to lock that same map recursively.
        if let Some(entry) = self
            .shell_surfaces
            .iter()
            .find(|entry| entry.mapped && entry.layer.wl_surface() == surface)
        {
            return !hidden(entry);
        }

        self.shell_surfaces.iter().any(|entry| {
            entry.mapped
                && !hidden(entry)
                && layer_map_for_output(&entry.output)
                    .layer_for_surface(surface, WindowSurfaceType::ALL)
                    .is_some()
        })
    }

    pub fn exclusive_layer_focus(&self) -> Option<KeyboardFocus> {
        if !self.host_focused {
            return None;
        }
        for kind in [Layer::Overlay, Layer::Top] {
            if let Some(entry) = self.shell_surfaces.iter().rev().find(|e| {
                e.mapped
                    && (!self.outputs_mirrored()
                        || self
                            .output_layout
                            .as_ref()
                            .is_some_and(|pair| &e.output == pair.primary()))
                    && self.layer_surface_visible(e.layer.wl_surface())
                    && e.layer.layer() == kind
                    && e.layer.cached_state().keyboard_interactivity
                        == KeyboardInteractivity::Exclusive
            }) {
                return Some(KeyboardFocus::Wayland(entry.layer.wl_surface().clone()));
            }
        }
        None
    }

    pub fn layer_under_pointer(
        &self,
        upper: bool,
    ) -> Option<(WlSurface, Point<f64, Logical>, Option<KeyboardFocus>)> {
        self.layer_at(self.pointer_location, upper)
    }

    pub(crate) fn layer_at(
        &self,
        location: Point<f64, Logical>,
        upper: bool,
    ) -> Option<(WlSurface, Point<f64, Logical>, Option<KeyboardFocus>)> {
        let kinds = if upper {
            [Layer::Overlay, Layer::Top]
        } else {
            [Layer::Bottom, Layer::Background]
        };
        for kind in kinds {
            for output in self.space.outputs() {
                let Some(output_geometry) = self.space.output_geometry(output) else {
                    continue;
                };
                if self.outputs_mirrored()
                    && self
                        .output_layout
                        .as_ref()
                        .is_some_and(|pair| output != pair.primary())
                {
                    continue;
                }
                if self.outputs_extended() && !output_geometry.to_f64().contains(location) {
                    continue;
                }
                let map = layer_map_for_output(output);
                for layer in map.layers_on(kind).rev() {
                    if !self.layer_surface_visible(layer.wl_surface()) {
                        continue;
                    }
                    let origin = (output_geometry.loc + map.layer_geometry(layer)?.loc).to_f64();
                    if let Some((surface, offset)) =
                        layer.surface_under(location - origin, WindowSurfaceType::ALL)
                    {
                        let keyboard = layer
                            .can_receive_keyboard_focus()
                            .then(|| KeyboardFocus::Wayland(layer.wl_surface().clone()));
                        return Some((surface, origin + offset.to_f64(), keyboard));
                    }
                }
            }
        }
        None
    }

    pub fn focus_layer(&mut self, focus: KeyboardFocus) {
        if self.keyboard.current_focus().as_ref() != Some(&focus) {
            for window in self.space.elements() {
                Self::set_activated(window, false);
            }
            self.keyboard
                .clone()
                .set_focus(self, Some(focus), SERIAL_COUNTER.next_serial());
        }
    }
}

#[cfg(test)]
#[path = "layer_tests.rs"]
mod tests;
