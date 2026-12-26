//! `zwp_text_input_v3` and `zwp_input_method_v2` integration.
//!
//! Smithay routes focus transitions between the focused `wl_surface` and the
//! active seat's text-input/input-method handles automatically. Villain tracks
//! IME popup surfaces so they position relative to the focused window or layer
//! surface and render above normal desktop content.

use smithay::{
    backend::renderer::{
        element::{Kind, surface::render_elements_from_surface_tree},
        gles::GlesRenderer,
    },
    desktop::layer_map_for_output,
    reexports::wayland_server::{DisplayHandle, protocol::wl_surface::WlSurface},
    utils::{Logical, Point, Rectangle},
    wayland::{
        input_method::{InputMethodHandler, InputMethodManagerState, PopupParent, PopupSurface},
        text_input::{TextInputActivation, TextInputManagerState},
    },
};

use crate::{overview_render::OverviewRenderElement, state::Villain};

pub(crate) struct InputMethodState {
    _text_input: TextInputManagerState,
    _input_method: InputMethodManagerState,
    pub(crate) popups: Vec<PopupSurface>,
}

impl InputMethodState {
    pub(crate) fn new(display: &DisplayHandle) -> Self {
        Self {
            _text_input: TextInputManagerState::new::<Villain>(display),
            _input_method: InputMethodManagerState::new::<Villain, _>(
                display,
                crate::security_context::is_untrusted_allowed,
            ),
            popups: Vec::new(),
        }
    }

    pub(crate) fn cleanup_dead(&mut self) {
        self.popups.retain(PopupSurface::alive);
    }

    pub(crate) fn has_surface(&self, surface: &WlSurface) -> bool {
        self.popups
            .iter()
            .any(|popup| popup.alive() && popup.wl_surface() == surface)
    }

    pub(crate) fn render_popups(
        popups: &mut Vec<PopupSurface>,
        renderer: &mut GlesRenderer,
        origin: Point<i32, Logical>,
        output_size: smithay::utils::Size<i32, Logical>,
        scale: f64,
        parent_origin: impl Fn(&WlSurface) -> Option<Point<i32, Logical>>,
    ) -> Vec<OverviewRenderElement> {
        popups.retain(PopupSurface::alive);
        let mut elements = Vec::new();
        for popup in popups.iter() {
            let Some(PopupParent { surface, .. }) = popup.get_parent() else {
                continue;
            };
            let Some(parent_loc) = parent_origin(surface) else {
                continue;
            };
            let rect = popup.text_input_rectangle();
            let loc = parent_loc + rect.loc + Point::from((0, rect.size.h)) - origin;
            // Skip popups completely outside this output's logical bounds.
            if loc.x >= output_size.w || loc.y >= output_size.h {
                continue;
            }
            elements.extend(render_elements_from_surface_tree(
                renderer,
                popup.wl_surface(),
                loc.to_physical_precise_round(scale),
                scale,
                1.0,
                Kind::Unspecified,
            ));
        }
        elements
    }
}

impl TextInputActivation for Villain {}

impl InputMethodHandler for Villain {
    fn new_popup(&mut self, surface: PopupSurface) {
        self.input_method.popups.retain(PopupSurface::alive);
        self.input_method.popups.push(surface);
        self.request_repaint();
    }

    fn dismiss_popup(&mut self, surface: PopupSurface) {
        self.input_method
            .popups
            .retain(|candidate| candidate != &surface);
        self.request_repaint();
    }

    fn popup_repositioned(&mut self, _surface: PopupSurface) {
        self.request_repaint();
    }

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        if let Some(window) = self.window_for_surface(parent)
            && let Some(geometry) = self.space.element_geometry(&window)
        {
            return geometry;
        }
        for entry in &self.shell_surfaces {
            if entry.mapped && entry.layer.wl_surface() == parent {
                let map = layer_map_for_output(&entry.output);
                if let Some(mut geometry) = map.layer_geometry(&entry.layer) {
                    if let Some(output_geo) = self.space.output_geometry(&entry.output) {
                        geometry.loc += output_geo.loc;
                    }
                    return geometry;
                }
            }
        }
        Rectangle::default()
    }
}

impl Villain {
    pub(crate) fn ime_parent_origin(&self, parent: &WlSurface) -> Option<Point<i32, Logical>> {
        if let Some(window) = self.window_for_surface(parent) {
            return self.space.element_geometry(&window).map(|geo| geo.loc);
        }
        for entry in &self.shell_surfaces {
            if entry.mapped && entry.layer.wl_surface() == parent {
                let map = layer_map_for_output(&entry.output);
                let geometry = map.layer_geometry(&entry.layer)?;
                let output_origin = self
                    .space
                    .output_geometry(&entry.output)
                    .map(|geo| geo.loc)
                    .unwrap_or_default();
                return Some(output_origin + geometry.loc);
            }
        }
        None
    }
}
