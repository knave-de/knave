//! Event-driven effects composition. One bounded LRU owns finished scene textures.
pub(crate) use paint::normalized_radii;
#[path = "paint.rs"]
mod paint;
#[path = "retire.rs"]
mod retire;
#[path = "titlebar.rs"]
mod titlebar;
use crate::{focus::KeyboardFocus, state::Villain};
use knave_config::{
    WindowAppearance,
    appearance::{Corners, Edges, ViewEffects, rgba},
};
use paint::*;
use retire::{RetireOnDrop, TextureRetirement};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, Offscreen, Texture,
            damage::OutputDamageTracker,
            element::{
                AsRenderElements, Element, Id, Kind,
                memory::MemoryRenderBufferRenderElement,
                solid::SolidColorRenderElement,
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
                texture::{TextureBuffer, TextureRenderElement},
                utils::{CropRenderElement, Relocate, RelocateRenderElement},
            },
            gles::{
                GlesError, GlesFrame, GlesPixelProgram, GlesRenderer, GlesTexProgram, GlesTexture,
                Uniform, UniformName, UniformType,
                element::{PixelShaderElement, TextureShaderElement},
            },
            utils::CommitCounter,
        },
    },
    desktop::{PopupManager, layer_map_for_output},
    utils::{Logical, Physical, Rectangle, Scale, Size, Transform},
    wayland::{seat::WaylandFocus, shell::wlr_layer::Layer},
};
use std::{collections::VecDeque, ops::RangeInclusive, sync::Arc, time::Instant};

smithay::backend::renderer::element::render_elements! {
    pub EffectElement<=GlesRenderer>;
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
    Solid=SolidColorRenderElement,
    Memory=MemoryRenderBufferRenderElement<GlesRenderer>,
    CroppedSurface=CropRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>,
    Shape=PixelShaderElement,
    Texture=TextureRenderElement<GlesTexture>,
    Filter=TextureShaderElement,
    Pane=PaneShader,
}

#[derive(Debug)]
pub(crate) enum EffectError {
    TargetTooLarge,
    Renderer(GlesError),
    Damage(smithay::backend::renderer::damage::Error<GlesError>),
}
impl std::fmt::Display for EffectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TargetTooLarge => f.write_str("effect target exceeds 36 Mi pixels"),
            Self::Renderer(error) => write!(f, "effect renderer failed: {error}"),
            Self::Damage(error) => write!(f, "effect composition failed: {error}"),
        }
    }
}
impl std::error::Error for EffectError {}

type Geometry = Rectangle<i32, Logical>;
type SourceKey = (
    Id,
    CommitCounter,
    Rectangle<i32, Physical>,
    u32,
    Rectangle<f64, smithay::utils::Buffer>,
    Transform,
);
#[derive(PartialEq)]
struct SceneKey {
    workspace: usize,
    layers: SceneLayers,
    size: Size<i32, Logical>,
    scale: u64,
    appearance: WindowAppearance,
    theme_focused_shadows: Vec<knave_config::appearance::Shadow>,
    theme_focused_outline: Option<knave_config::appearance::EdgeColors>,
    sources: Vec<SourceKey>,
    windows: Vec<(Geometry, bool, bool, bool, bool)>,
}
struct CachedScene {
    key: SceneKey,
    pixels: i64,
    /// Lets overview panes sample the composed scene without copying it.
    source: GlesTexture,
    texture: TextureBuffer<GlesTexture>,
    _retire: RetireOnDrop,
}
#[derive(Default)]
pub(crate) struct EffectsRenderer {
    programs: Option<(GlesPixelProgram, GlesTexProgram)>,
    titlebars: Option<titlebar::Titlebars>,
    scenes: VecDeque<CachedScene>,
    panes: VecDeque<CachedPane>,
    pane_refresh_budget: usize,
    /// Workspaces whose overview panes track client content every frame.
    overview_live: Option<RangeInclusive<usize>>,
    /// A pane fell back to stale or placeholder content for lack of budget.
    pane_deferred: bool,
    retired: TextureRetirement,
}
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum SceneLayers {
    None,
    Wallpaper,
    Preview,
    All,
}
impl SceneLayers {
    fn includes(self, layer: Layer, namespace: &str) -> bool {
        self == Self::All
            || (matches!(self, Self::Wallpaper | Self::Preview)
                && layer == Layer::Background
                && namespace == "knave-shell-wallpaper")
    }
}
struct CachedPane {
    workspace: usize,
    geometry: Geometry,
    target: Size<i32, Physical>,
    corner_radius: u16,
    sources: Vec<SourceKey>,
    /// Present for snapshot panes, which ignore client commits and refresh only
    /// when this layout changes or the workspace is demoted from the live set.
    snapshot: Option<SnapshotLayout>,
    shader: PaneShader,
    /// Retained so motion can redraw the cached content at a new rectangle or
    /// opacity without composing the workspace again.
    content: GlesTexture,
    crop: Rectangle<i32, Physical>,
    scale: f64,
    radii: [f32; 4],
    shader_geometry: Geometry,
    shader_alpha: f32,
    _retire: RetireOnDrop,
}

impl CachedPane {
    fn update_shader(
        &mut self,
        renderer: &mut GlesRenderer,
        program: &GlesTexProgram,
        display: Geometry,
        alpha: f32,
    ) {
        if self.shader_geometry == display && self.shader_alpha.to_bits() == alpha.to_bits() {
            return;
        }
        self.shader = PaneShader(Arc::new(texture_shader_at_scale(
            renderer,
            self.content.clone(),
            program,
            display,
            self.crop,
            self.scale,
            self.radii,
            alpha,
            self.crop,
        )));
        self.shader_geometry = display;
        self.shader_alpha = alpha;
    }
}
type SnapshotLayout = (
    Size<i32, Logical>,
    Vec<(
        Option<knave_desktop_api::WindowId>,
        Geometry,
        Geometry,
        [bool; 4],
    )>,
);
fn snapshot_layout(state: &Villain, workspace: usize) -> SnapshotLayout {
    (
        state.workspace_output_geometry(workspace).size,
        state
            .workspace_layout(workspace)
            .into_iter()
            .map(|(window, rect, fullscreen, maximized, tiled, visible)| {
                (
                    state.window_id(&window),
                    rect,
                    window.geometry(),
                    [fullscreen, maximized, tiled, visible],
                )
            })
            .collect(),
    )
}
/// Scene scale that lands a workspace of `source` logical size on a pane of
/// `target` physical pixels without a larger intermediate. Never above the
/// output scale, so enlarged panes keep output-resolution sources.
/// The centered texel rectangle of `texture` that covers `target`, matching
/// the Zoom placement used for composed pane content.
pub(super) fn cover_crop(
    texture: Size<i32, smithay::utils::Buffer>,
    target: Size<i32, Physical>,
) -> Rectangle<i32, Physical> {
    if texture.w <= 0 || texture.h <= 0 || target.w <= 0 || target.h <= 0 {
        return Rectangle::from_size((texture.w.max(0), texture.h.max(0)).into());
    }
    let zoom = f64::max(
        f64::from(target.w) / f64::from(texture.w),
        f64::from(target.h) / f64::from(texture.h),
    );
    let w = ((f64::from(target.w) / zoom).round() as i32).clamp(1, texture.w);
    let h = ((f64::from(target.h) / zoom).round() as i32).clamp(1, texture.h);
    Rectangle::new(
        ((texture.w - w) / 2, (texture.h - h) / 2).into(),
        (w, h).into(),
    )
}

pub(super) fn thumbnail_scale(
    output_scale: f64,
    source: Size<i32, Logical>,
    target: Size<i32, Physical>,
) -> f64 {
    let source = physical_rect(Rectangle::from_size(source), output_scale).size;
    if source.w <= 0 || source.h <= 0 || target.w <= 0 || target.h <= 0 {
        return output_scale;
    }
    // Matches the Zoom (cover) behavior used to place the scene in its pane.
    let zoom = f64::max(
        f64::from(target.w) / f64::from(source.w),
        f64::from(target.h) / f64::from(source.h),
    );
    output_scale * zoom.min(1.0)
}
const MAX_PIXELS: i64 = 36 * 1024 * 1024;
const SLOW_SCENE_STAGE_US: u128 = 8_000;
const SLOW_SCENE_TOTAL_US: u128 = 16_000;

fn log_slow_scene_stage(stage: &'static str, started: Option<Instant>, windows: usize) {
    let Some(started) = started else {
        return;
    };
    let elapsed_us = started.elapsed().as_micros();
    if elapsed_us >= SLOW_SCENE_STAGE_US {
        tracing::debug!(
            target: "villain::perf",
            event = "slow_base_scene_stage",
            stage,
            elapsed_us,
            windows,
            "base scene stage exceeded timing threshold"
        );
    }
}

fn log_slow_scene_total(path: &'static str, started: Option<Instant>, windows: usize) {
    let Some(started) = started else {
        return;
    };
    let elapsed_us = started.elapsed().as_micros();
    if elapsed_us >= SLOW_SCENE_TOTAL_US {
        tracing::debug!(
            target: "villain::perf",
            event = "slow_base_scene",
            path,
            elapsed_us,
            windows,
            "base scene generation exceeded timing threshold"
        );
    }
}

fn focus_outline(
    program: &GlesPixelProgram,
    body: Geometry,
    radii: [f32; 4],
    color: &knave_config::appearance::EdgeColors,
) -> PixelShaderElement {
    let (outline, outline_radii, widths) = focus_outline_geometry(body, radii);
    border(program, outline, widths, outline_radii, color)
}

fn focus_outline_geometry(body: Geometry, radii: [f32; 4]) -> (Geometry, [f32; 4], Edges) {
    const OFFSET: i32 = 1;
    const WIDTH: i32 = 2;
    let expansion = OFFSET + WIDTH;
    let outline = Rectangle::new(
        (body.loc.x - expansion, body.loc.y - expansion).into(),
        (body.size.w + expansion * 2, body.size.h + expansion * 2).into(),
    );
    let outline_radii = radii.map(|radius| radius + expansion as f32);
    let widths = Edges {
        top: WIDTH as u16,
        right: WIDTH as u16,
        bottom: WIDTH as u16,
        left: WIDTH as u16,
    };
    (outline, outline_radii, widths)
}

fn append_outline_before_lower<E>(
    window_elements: &mut Vec<E>,
    outline: Option<E>,
    lower_elements: impl IntoIterator<Item = E>,
) {
    window_elements.extend(outline);
    window_elements.extend(lower_elements);
}

fn physical_window_crop(rect: Geometry, scale: f64) -> Rectangle<i32, Physical> {
    rect.to_physical_precise_round(scale)
}

// Clip root/subsurface content even when visual effects are disabled. Resize
// configures are asynchronous, and clients may keep buffers larger than a tile.
fn window_elements(
    window: &smithay::desktop::Window,
    renderer: &mut GlesRenderer,
    rect: Geometry,
    clip: bool,
    scale: f64,
) -> Vec<EffectElement> {
    if !clip {
        let elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> = window.render_elements(
            renderer,
            (rect.loc - window.geometry().loc).to_physical_precise_round(scale),
            Scale::from(scale),
            1.0,
        );
        return elements.into_iter().map(EffectElement::Surface).collect();
    }
    let Some(root) = window.wl_surface() else {
        return Vec::new();
    };
    let mut elements = Vec::new();
    // Menus and tooltips are separate surface trees and keep their own bounds.
    for (popup, location) in PopupManager::popups_for_surface(&root) {
        let popup_elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
            render_elements_from_surface_tree(
                renderer,
                popup.wl_surface(),
                (rect.loc + location - popup.geometry().loc).to_physical_precise_round(scale),
                Scale::from(scale),
                1.0,
                Kind::Unspecified,
            );
        elements.extend(popup_elements.into_iter().map(EffectElement::Surface));
    }
    let root_elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
        render_elements_from_surface_tree(
            renderer,
            &root,
            (rect.loc - window.geometry().loc).to_physical_precise_round(scale),
            Scale::from(scale),
            1.0,
            Kind::Unspecified,
        );
    elements.extend(root_elements.into_iter().filter_map(|element| {
        CropRenderElement::from_element(element, scale, physical_window_crop(rect, scale))
            .map(EffectElement::CroppedSurface)
    }));
    elements
}

impl EffectsRenderer {
    /// Deletes textures dropped by earlier frames; see [`TextureRetirement`].
    pub(crate) fn release_retired(&self, renderer: &mut GlesRenderer) {
        self.retired.release(renderer);
    }
    pub(crate) fn retired_pending(&self) -> bool {
        self.retired.pending()
    }
    pub(crate) fn begin_overview_frame(&mut self) {
        // Bounds pane renders per frame; panes past it are redrawn next frame.
        self.pane_refresh_budget = 17;
    }
    /// Overview thumbnails and their preview scenes are only reusable while the
    /// overview is up; keep their textures from lingering in GPU memory after it
    /// closes.
    pub(crate) fn release_overview_cache(&mut self) -> bool {
        let released_panes = !self.panes.is_empty();
        let scene_count = self.scenes.len();
        self.panes.clear();
        self.overview_live = None;
        self.scenes
            .retain(|entry| entry.key.layers != SceneLayers::Preview);
        released_panes || self.scenes.len() != scene_count
    }

    pub(crate) fn release_idle_workspace_scenes(
        &mut self,
        visible: impl Iterator<Item = usize> + Clone,
    ) -> bool {
        let scene_count = self.scenes.len();
        self.scenes.retain(|entry| match entry.key.layers {
            SceneLayers::None | SceneLayers::Preview => true,
            SceneLayers::Wallpaper => false,
            SceneLayers::All => visible.clone().any(|index| index == entry.key.workspace),
        });
        self.scenes.len() != scene_count
    }
    pub(crate) fn clear(&mut self) {
        self.scenes.clear();
        self.panes.clear();
        self.overview_live = None;
    }

    /// Applies the live overview set. Demoted workspaces lose their live pane
    /// textures and preview scene, so their thumbnails are re-rendered once as
    /// snapshots; preview scenes outside the live set are never retained.
    pub(crate) fn set_overview_live(&mut self, live: Option<RangeInclusive<usize>>) -> bool {
        let contains = |range: &Option<RangeInclusive<usize>>, workspace: usize| {
            range
                .as_ref()
                .is_some_and(|range| range.contains(&workspace))
        };
        let previous = std::mem::replace(&mut self.overview_live, live);
        let pane_count = self.panes.len();
        let scene_count = self.scenes.len();
        let live = &self.overview_live;
        self.panes
            .retain(|pane| !contains(&previous, pane.workspace) || contains(live, pane.workspace));
        self.scenes.retain(|entry| {
            entry.key.layers != SceneLayers::Preview || contains(live, entry.key.workspace)
        });
        self.panes.len() != pane_count || self.scenes.len() != scene_count
    }

    pub(crate) fn take_pane_deferred(&mut self) -> bool {
        std::mem::take(&mut self.pane_deferred)
    }

    fn cached_pane_element(
        &mut self,
        index: usize,
        renderer: &mut GlesRenderer,
        display: Geometry,
        alpha: f32,
    ) -> Result<EffectElement, EffectError> {
        self.ensure_programs(renderer)
            .map_err(EffectError::Renderer)?;
        let mut cached = self.panes.remove(index).expect("pane cache index");
        let program = &self.programs.as_ref().expect("compiled pane shader").1;
        cached.update_shader(renderer, program, display, alpha);
        let element = EffectElement::Pane(cached.shader.clone());
        self.panes.push_back(cached);
        Ok(element)
    }

    pub(crate) fn remove_titlebar(&mut self, window_id: knave_desktop_api::WindowId) {
        if let Some(titlebars) = &mut self.titlebars {
            titlebars.remove_window(window_id);
        }
    }
    pub(crate) fn scene(
        &mut self,
        state: &Villain,
        renderer: &mut GlesRenderer,
        workspace: usize,
        layers: SceneLayers,
        target_scale: f64,
    ) -> Result<Vec<EffectElement>, EffectError> {
        let mut elements = self.base_scene(state, renderer, workspace, layers, target_scale)?;
        if workspace == state.active_workspace
            && layers == SceneLayers::All
            && let Some(drag) = &state.interaction
            && drag.moved
            && let crate::window_grab::Operation::Tile {
                geometry,
                destination,
                ..
            } = &drag.operation
        {
            let target = destination.as_ref().and_then(|target| {
                state
                    .tiled_slots()
                    .into_iter()
                    .find(|(w, _)| w == target)
                    .map(|(_, rect)| rect)
            });
            for (index, rect) in [Some(*geometry), target].into_iter().enumerate() {
                if let Some(rect) = rect {
                    elements.insert(
                        0,
                        EffectElement::Solid(SolidColorRenderElement::new(
                            state.drag_marker_ids[index].clone(),
                            Rectangle::new(
                                rect.loc - state.workspace_output_geometry(workspace).loc,
                                rect.size,
                            )
                            .to_physical_precise_round(target_scale),
                            CommitCounter::default(),
                            if index == 0 {
                                [0.04, 0.07, 0.12, 0.18]
                            } else {
                                [0.06, 0.20, 0.32, 0.32]
                            },
                            Kind::Unspecified,
                        )),
                    );
                }
            }
        }
        Ok(elements)
    }
    fn base_scene(
        &mut self,
        state: &Villain,
        renderer: &mut GlesRenderer,
        workspace: usize,
        layers: SceneLayers,
        target_scale: f64,
    ) -> Result<Vec<EffectElement>, EffectError> {
        let profile = tracing::enabled!(target: "villain::perf", tracing::Level::DEBUG);
        let total_started = profile.then(Instant::now);
        let stage_started = profile.then(Instant::now);
        let output = state.workspace_output_geometry(workspace);
        let size = output.size;
        let focused = state.keyboard.current_focus();
        // Only the overview's target output hides its windows and bar beneath
        // the overview; other outputs keep compositing normally.
        let overview = layers == SceneLayers::All
            && state.overview_mapped()
            && state
                .overview_output()
                .is_some_and(|target| state.output_for_workspace(workspace) == Some(target));
        let mut windows: Vec<_> = state
            .workspace_layout(workspace)
            .into_iter()
            .filter(|entry| entry.5 && !overview)
            .map(|mut entry| {
                entry.1.loc -= output.loc;
                entry
            })
            .collect();
        let window_count = windows.len();
        if workspace == state.active_workspace
            && layers == SceneLayers::All
            && let Some(drag) = &state.interaction
            && drag.moved
            && let crate::window_grab::Operation::Tile {
                window, geometry, ..
            } = &drag.operation
            && let Some(index) = windows.iter().position(|entry| entry.0 == *window)
        {
            let mut lifted = windows.remove(index);
            lifted.1 = Rectangle::new(geometry.loc + drag.delta - output.loc, geometry.size);
            windows.push(lifted);
        }
        let any_effect = windows
            .iter()
            .any(|(window, _, fullscreen, maximized, tiled, _)| {
                let a = &state.config.appearance;
                let view = if *fullscreen {
                    ViewEffects::NONE
                } else if *maximized {
                    a.views.maximized
                } else if *tiled {
                    a.views.tiled
                } else {
                    a.views.floating
                };
                (view.borders && a.border.width != Edges::default())
                    || (view.radius && a.border.radius != Corners::default())
                    || [&a.focused, &a.unfocused].into_iter().any(|style| {
                        (view.opacity && style.opacity != 100)
                            || (view.blur && style.blur.enabled && style.blur.radius > 0)
                            || (view.shadows
                                && [
                                    &style.shadows.top,
                                    &style.shadows.right,
                                    &style.shadows.bottom,
                                    &style.shadows.left,
                                ]
                                .iter()
                                .any(|s| s.enabled))
                    })
                    || (view.shadows
                        && !state.config.theme_focused_shadows.is_empty()
                        && KeyboardFocus::for_window(window) == focused)
                    || (view.borders
                        && !*fullscreen
                        && state.config.theme_focused_outline.is_some()
                        && KeyboardFocus::for_window(window) == focused)
            });
        log_slow_scene_stage("workspace_layout", stage_started, window_count);
        // Both paths place sources at the caller's scale. Effects compose into
        // output-resolution targets so the finished scene is never resampled.
        let render_scale = target_scale;
        let mut key = SceneKey {
            workspace,
            layers,
            size,
            scale: target_scale.to_bits(),
            appearance: state.config.appearance.clone(),
            theme_focused_shadows: state.config.theme_focused_shadows.clone(),
            theme_focused_outline: state.config.theme_focused_outline.clone(),
            sources: Vec::new(),
            windows: Vec::new(),
        };
        let mut lower = Vec::<EffectElement>::new();
        let mut upper = Vec::<EffectElement>::new();
        let layers_started = profile.then(Instant::now);
        if let Some(output) = state.output_for_workspace(workspace) {
            let map = layer_map_for_output(output);
            for layer in map.layers() {
                if (overview
                    && matches!(
                        layer.namespace(),
                        "knave-shell-overview" | "knave-shell-bar"
                    ))
                    || !layers.includes(layer.layer(), layer.namespace())
                    || !state.layer_surface_visible(layer.wl_surface())
                {
                    continue;
                }
                let Some(geometry) = map.layer_geometry(layer) else {
                    continue;
                };
                let elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> = layer
                    .render_elements(
                        renderer,
                        geometry.loc.to_physical_precise_round(render_scale),
                        Scale::from(render_scale),
                        1.0,
                    );
                let target = if matches!(layer.layer(), Layer::Top | Layer::Overlay) {
                    &mut upper
                } else {
                    &mut lower
                };
                key.sources.extend(
                    elements
                        .iter()
                        .map(|element| source_key(element, render_scale)),
                );
                target.splice(0..0, elements.into_iter().map(EffectElement::Surface));
            }
        }
        log_slow_scene_stage("layer_elements", layers_started, window_count);
        let mut sources = Vec::new();
        let windows_started = profile.then(Instant::now);
        for (window, rect, fullscreen, maximized, tiled, _) in &windows {
            let is_focused = KeyboardFocus::for_window(window) == focused;
            let titlebar = crate::workspaces::titlebar_rect(
                window,
                *rect,
                *fullscreen,
                state.config.titlebar.enabled,
            );
            key.windows
                .push((*rect, *fullscreen, *maximized, *tiled, is_focused));
            let elements = window_elements(
                window,
                renderer,
                *rect,
                *tiled || *fullscreen || *maximized,
                render_scale,
            );
            key.sources.extend(
                elements
                    .iter()
                    .map(|element| source_key(element, render_scale)),
            );
            let bar = if let (Some(bar_rect), Some(window_id)) = (titlebar, state.window_id(window))
            {
                let hovered = if workspace == state.active_workspace
                    && bar_rect
                        .to_f64()
                        .contains(state.pointer_location - output.loc.to_f64())
                {
                    let distance = f64::from(bar_rect.loc.x + bar_rect.size.w + output.loc.x)
                        - state.pointer_location.x;
                    crate::appearance::TitlebarControl::from_right_distance(distance)
                        .map(|control| control.right_slot() as u8)
                } else {
                    None
                };
                if let Some((buffer, buffer_size)) = self
                    .titlebars
                    .get_or_insert_with(titlebar::Titlebars::default)
                    .buffer(
                        window_id,
                        window,
                        physical_rect(bar_rect, render_scale).size,
                        render_scale,
                        titlebar::TitlebarState {
                            focused: is_focused,
                            palette: state.config.decoration_palette,
                            hovered,
                            maximized: *maximized,
                        },
                    )
                {
                    // The buffer is rasterized at physical size: sample all of it
                    // into the logical bar so it lands 1:1 on physical_rect(bar).
                    // Smithay defaults src to the logical size, so pass it explicitly.
                    let element = MemoryRenderBufferRenderElement::from_buffer(
                        renderer,
                        (
                            f64::from(bar_rect.loc.x) * render_scale,
                            f64::from(bar_rect.loc.y) * render_scale,
                        ),
                        buffer,
                        None,
                        Some(Rectangle::from_size(
                            (f64::from(buffer_size.w), f64::from(buffer_size.h)).into(),
                        )),
                        Some(bar_rect.size),
                        Kind::Unspecified,
                    )
                    .map_err(EffectError::Renderer)?;
                    key.sources.push(source_key(&element, render_scale));
                    Some(EffectElement::Memory(element))
                } else {
                    None
                }
            } else {
                None
            };
            sources.push((elements, bar));
        }
        log_slow_scene_stage("window_elements", windows_started, window_count);
        // Include override-redirect X11 surfaces without adding decorations.
        let mut unmanaged = Vec::new();
        if layers == SceneLayers::All && !overview {
            for window in state.space.elements() {
                if (state.output_pair.is_some()
                    && state.workspace_for_window(window) != Some(workspace))
                    || windows.iter().any(|entry| entry.0 == *window)
                {
                    continue;
                }
                let Some(loc) = state.space.element_location(window) else {
                    continue;
                };
                let elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> = window
                    .render_elements(
                        renderer,
                        (loc - output.loc - window.geometry().loc)
                            .to_physical_precise_round(render_scale),
                        Scale::from(render_scale),
                        1.0,
                    );
                key.sources.extend(
                    elements
                        .iter()
                        .map(|element| source_key(element, render_scale)),
                );
                unmanaged.splice(0..0, elements.into_iter().map(EffectElement::Surface));
            }
        }
        if !any_effect {
            self.scenes
                .retain(|entry| entry.key.workspace != workspace || entry.key.layers != layers);
            for (mut source, bar) in sources {
                if let Some(bar) = bar {
                    source.insert(0, bar);
                }
                lower.splice(0..0, source);
            }
            unmanaged.extend(lower);
            upper.extend(unmanaged);
            log_slow_scene_total("direct", total_started, window_count);
            return Ok(upper);
        }
        let scene_rect = Rectangle::from_size(size);
        let target = physical_rect(scene_rect, render_scale).size;
        let target_pixels = i64::from(target.w) * i64::from(target.h);
        if target.w <= 0 || target.h <= 0 || target_pixels > MAX_PIXELS {
            return Err(EffectError::TargetTooLarge);
        }
        let full_target = Rectangle::from_size(target);
        if let Some(index) = self.scenes.iter().position(|entry| entry.key == key) {
            let entry = self.scenes.remove(index).expect("cache index exists");
            let element =
                scaled_texture_element(&entry.texture, scene_rect, full_target, render_scale, 1.0);
            self.scenes.push_back(entry);
            return Ok(vec![EffectElement::Texture(element)]);
        }
        let effects_started = profile.then(Instant::now);
        let compile_started = profile.then(Instant::now);
        self.ensure_programs(renderer)
            .map_err(EffectError::Renderer)?;
        log_slow_scene_stage("effect_programs", compile_started, window_count);
        let (shape_program, texture_program) = self.programs.as_ref().expect("programs compiled");
        let appearance = &state.config.appearance;
        let background = [0.0, 0.0, 0.0, 1.0];
        let mut elements = lower;
        let mut live_pixels = 0_i64;
        for ((window, rect, fullscreen, maximized, tiled, _), (original, bar)) in
            windows.into_iter().zip(sources)
        {
            let view = if fullscreen {
                ViewEffects::NONE
            } else if maximized {
                appearance.views.maximized
            } else if tiled {
                appearance.views.tiled
            } else {
                appearance.views.floating
            };
            let is_focused = KeyboardFocus::for_window(&window) == focused;
            let style = if is_focused {
                &appearance.focused
            } else {
                &appearance.unfocused
            };
            let opacity = if view.opacity {
                f32::from(style.opacity) / 100.0
            } else {
                1.0
            };
            let widths = if view.borders {
                appearance.border.width
            } else {
                Edges::default()
            };
            let titlebar = crate::workspaces::titlebar_rect(
                &window,
                rect,
                fullscreen,
                state.config.titlebar.enabled,
            );
            let frame = crate::appearance::frame_rect(rect, titlebar);
            let outer = crate::appearance::outer_rect(rect, titlebar, widths);
            let radii = normalized_radii(
                if view.radius {
                    appearance.border.radius
                } else {
                    Corners::default()
                },
                outer.size,
            );
            let inset_radii = [
                (radii[0] - f32::from(widths.left.max(widths.top))).max(0.0),
                (radii[1] - f32::from(widths.right.max(widths.top))).max(0.0),
                (radii[2] - f32::from(widths.right.max(widths.bottom))).max(0.0),
                (radii[3] - f32::from(widths.left.max(widths.bottom))).max(0.0),
            ];
            let mask_titlebar = titlebar.is_some_and(|bar| {
                view.radius && inset_radii.into_iter().any(|radius| radius > 0.0) && bar.size.h > 0
            });
            // Flatten retained lower content before another effect window can exceed
            // the scene pixel budget. Transient targets remain bounded independently.
            let pixels =
                |rect: Rectangle<i32, Physical>| i64::from(rect.size.w) * i64::from(rect.size.h);
            let content_target = physical_rect(rect, render_scale);
            let frame_target = physical_rect(frame, render_scale);
            let titlebar_pixels = if mask_titlebar {
                titlebar.map_or(0, |bar| pixels(physical_rect(bar, render_scale)))
            } else {
                0
            };
            let window_pixels = pixels(content_target) * 2 + titlebar_pixels;
            if live_pixels + window_pixels > MAX_PIXELS && live_pixels > 0 {
                let lower_texture = self.retired.hold(render_scaled_texture(
                    renderer,
                    target,
                    render_scale,
                    &elements,
                    background,
                )?);
                let lower_buffer = TextureBuffer::from_texture(
                    renderer,
                    lower_texture,
                    1,
                    Transform::Normal,
                    None,
                );
                elements = vec![EffectElement::Texture(scaled_texture_element(
                    &lower_buffer,
                    scene_rect,
                    full_target,
                    render_scale,
                    1.0,
                ))];
                live_pixels = target_pixels;
            }
            live_pixels += window_pixels;
            let mut window_elements = Vec::new();
            // Root/subsurfaces are clipped as a group. Popups remain outside the window mask.
            if radii.iter().any(|r| *r > 0.0) || opacity != 1.0 {
                if let Some(root) = window.wl_surface() {
                    let root_elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                        render_elements_from_surface_tree(
                            renderer,
                            &root,
                            // Same rounding as the direct path, relative to the target origin.
                            (rect.loc - window.geometry().loc)
                                .to_physical_precise_round(render_scale)
                                - content_target.loc,
                            Scale::from(render_scale),
                            1.0,
                            Kind::Unspecified,
                        );
                    let content = self.retired.hold(render_scaled_texture(
                        renderer,
                        content_target.size,
                        render_scale,
                        &root_elements,
                        [0.0; 4],
                    )?);
                    let mask = if mask_titlebar {
                        Rectangle::new(frame_target.loc - content_target.loc, frame_target.size)
                    } else {
                        Rectangle::from_size(content_target.size)
                    };
                    let content = filtered_at_scale(
                        renderer,
                        content,
                        texture_program,
                        rect,
                        Rectangle::from_size(content_target.size),
                        render_scale,
                        inset_radii,
                        opacity,
                        mask,
                    );
                    window_elements.push(content);
                    for (popup, location) in PopupManager::popups_for_surface(&root) {
                        let location = rect.loc + location - popup.geometry().loc;
                        let popup_elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                            render_elements_from_surface_tree(
                                renderer,
                                popup.wl_surface(),
                                location.to_physical_precise_round(render_scale),
                                Scale::from(render_scale),
                                opacity,
                                Kind::Unspecified,
                            );
                        window_elements
                            .splice(0..0, popup_elements.into_iter().map(EffectElement::Surface));
                    }
                }
            } else {
                window_elements.extend(original);
            }
            if let Some(bar) = bar {
                let bar = if mask_titlebar && let Some(bar_rect) = titlebar {
                    let bar_target = physical_rect(bar_rect, render_scale);
                    let relocated = RelocateRenderElement::from_element(
                        &bar,
                        (-bar_target.loc.x, -bar_target.loc.y),
                        Relocate::Relative,
                    );
                    let texture = self.retired.hold(render_scaled_texture(
                        renderer,
                        bar_target.size,
                        render_scale,
                        &[relocated],
                        [0.0; 4],
                    )?);
                    filtered_at_scale(
                        renderer,
                        texture,
                        texture_program,
                        bar_rect,
                        Rectangle::from_size(bar_target.size),
                        render_scale,
                        inset_radii,
                        1.0,
                        Rectangle::new(frame_target.loc - bar_target.loc, frame_target.size),
                    )
                } else {
                    bar
                };
                window_elements.insert(0, bar);
            }
            if widths != Edges::default() {
                window_elements.push(EffectElement::Shape(border(
                    shape_program,
                    outer,
                    widths,
                    radii,
                    &style.border_color,
                )));
            }
            if view.blur && style.blur.enabled && style.blur.radius > 0 {
                // Capture only lower stacking content; cursor, this window and upper layers are excluded.
                let padding = i32::from(style.blur.radius) * i32::from(style.blur.passes);
                let capture = Rectangle::new(
                    (rect.loc.x - padding, rect.loc.y - padding).into(),
                    (rect.size.w + padding * 2, rect.size.h + padding * 2).into(),
                )
                .intersection(Rectangle::from_size(size));
                if let Some(capture) = capture {
                    let capture = physical_rect(capture, render_scale);
                    let relocated: Vec<_> = elements
                        .iter()
                        .map(|element| {
                            RelocateRenderElement::from_element(
                                element,
                                (-capture.loc.x, -capture.loc.y),
                                Relocate::Relative,
                            )
                        })
                        .collect();
                    let mut backdrop = self.retired.hold(render_scaled_texture(
                        renderer,
                        capture.size,
                        render_scale,
                        &relocated,
                        background,
                    )?);
                    // Blur passes run in backdrop pixels; the radius stays logical on screen.
                    let radius = f32::from(style.blur.radius) * render_scale as f32;
                    for _ in 0..style.blur.passes {
                        for direction in [(1.0, 0.0), (0.0, 1.0)] {
                            let element = filtered(
                                renderer,
                                backdrop,
                                texture_program,
                                (0, 0).into(),
                                [0.0; 4],
                                1.0,
                                direction,
                                radius,
                            );
                            backdrop = self.retired.hold(render_scaled_texture(
                                renderer,
                                capture.size,
                                1.0,
                                &[element],
                                [0.0; 4],
                            )?);
                        }
                    }
                    let source =
                        Rectangle::new(content_target.loc - capture.loc, content_target.size);
                    let mask = if mask_titlebar {
                        Rectangle::new(frame_target.loc - capture.loc, frame_target.size)
                    } else {
                        source
                    };
                    window_elements.push(filtered_at_scale(
                        renderer,
                        backdrop,
                        texture_program,
                        rect,
                        source,
                        render_scale,
                        inset_radii,
                        1.0,
                        mask,
                    ));
                }
            }
            if view.shadows {
                for (side, shadow) in [
                    &style.shadows.top,
                    &style.shadows.right,
                    &style.shadows.bottom,
                    &style.shadows.left,
                ]
                .into_iter()
                .enumerate()
                {
                    if shadow.enabled {
                        window_elements.push(EffectElement::Shape(shadow_element(
                            shape_program,
                            outer,
                            radii,
                            side,
                            shadow,
                        )));
                    }
                }
                if is_focused {
                    for shadow in &state.config.theme_focused_shadows {
                        for side in 0..4 {
                            window_elements.push(EffectElement::Shape(shadow_element(
                                shape_program,
                                outer,
                                radii,
                                side,
                                shadow,
                            )));
                        }
                    }
                }
            }
            let outline = if view.borders
                && !fullscreen
                && is_focused
                && let Some(color) = &state.config.theme_focused_outline
            {
                Some(EffectElement::Shape(focus_outline(
                    shape_program,
                    outer,
                    radii,
                    color,
                )))
            } else {
                None
            };
            append_outline_before_lower(&mut window_elements, outline, elements);
            elements = window_elements;
        }
        unmanaged.extend(elements);
        upper.extend(unmanaged);
        let source = self.retired.hold(render_scaled_texture(
            renderer,
            target,
            render_scale,
            &upper,
            background,
        )?);
        let texture = TextureBuffer::from_texture(
            renderer,
            source.clone(),
            1,
            Transform::Normal,
            Some(vec![Rectangle::from_size((target.w, target.h).into())]),
        );
        let element = scaled_texture_element(&texture, scene_rect, full_target, render_scale, 1.0);
        // Replace stale scene for the same workspace; LRU eviction bounds resident pixels.
        self.scenes
            .retain(|entry| entry.key.workspace != workspace || entry.key.layers != layers);
        while self.scenes.len() >= 10
            || self.scenes.iter().map(|entry| entry.pixels).sum::<i64>() + target_pixels
                > MAX_PIXELS
        {
            self.scenes.pop_front();
        }
        self.scenes.push_back(CachedScene {
            key,
            pixels: target_pixels,
            _retire: RetireOnDrop::new(&source, &self.retired),
            source,
            texture,
        });
        log_slow_scene_stage("effects_composition", effects_started, window_count);
        log_slow_scene_total("effects", total_started, window_count);
        Ok(vec![EffectElement::Texture(element)])
    }
    /// Draw a pane texture rendered at `size` into `display`. Motion keeps one
    /// cached texture per pane while its displayed rectangle changes each frame.
    /// `in_motion` reuses a cached texture even when its windows have since
    /// committed: animation frames wake clients every frame, and re-rendering
    /// every preview on each of them is what made Overview motion stutter.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn overview_pane_at(
        &mut self,
        state: &Villain,
        renderer: &mut GlesRenderer,
        workspace: usize,
        size: Size<i32, Logical>,
        corner_radius: u16,
        display: Geometry,
        alpha: f32,
        in_motion: bool,
        largest_live_pane: Option<Geometry>,
    ) -> Result<EffectElement, EffectError> {
        // Each pane texture has the same pixel dimensions as its destination.
        let scale = state.config.output_scale;
        let geometry = Rectangle::new(display.loc, size);
        // Key the physical target by the settled size so motion at a fractional
        // output scale does not miss the cache as the displayed location moves.
        let target = physical_rect(Rectangle::from_size(size), scale).size;
        let same_pane = |p: &CachedPane| {
            p.workspace == workspace
                && p.geometry.size == size
                && p.target == target
                && p.corner_radius == corner_radius
        };
        // Skip even the scene lookup while the overview is in motion: it would
        // recompose the workspace on every animation frame.
        if in_motion && let Some(index) = self.panes.iter().position(same_pane) {
            return self.cached_pane_element(index, renderer, display, alpha);
        }
        let source = state.workspace_output_geometry(workspace).size;
        // The full preview and its strip card share one scene, sized for the
        // largest pane that samples it.
        let (scene, sources, snapshot) = if let Some(largest) = largest_live_pane {
            let largest = physical_rect(largest, scale).size;
            let (scene, scene_scale) =
                self.pane_scene(state, renderer, workspace, scale, source, largest)?;
            let sources = scene
                .iter()
                .map(|element| source_key(element, scene_scale))
                .collect();
            (Some((scene, scene_scale)), sources, None)
        } else {
            (None, Vec::new(), Some(snapshot_layout(state, workspace)))
        };
        let current = self.panes.iter().position(|p| {
            same_pane(p)
                && match &snapshot {
                    Some(layout) => p.snapshot.as_ref() == Some(layout),
                    None => p.snapshot.is_none() && p.sources == sources,
                }
        });
        if let Some(index) = current {
            return self.cached_pane_element(index, renderer, display, alpha);
        }
        if self.pane_refresh_budget == 0 {
            self.pane_deferred = true;
            if let Some(index) = self.panes.iter().position(same_pane) {
                return self.cached_pane_element(index, renderer, display, alpha);
            }
            let location = display
                .loc
                .to_physical_precise_round(state.config.output_scale);
            let size = display
                .size
                .to_physical_precise_round(state.config.output_scale);
            return Ok(EffectElement::Solid(SolidColorRenderElement::new(
                Id::new(),
                Rectangle::new(location, size),
                CommitCounter::default(),
                [0.0, 0.0, 0.0, alpha],
                Kind::Unspecified,
            )));
        }
        self.pane_refresh_budget = self.pane_refresh_budget.saturating_sub(1);
        let pixels = i64::from(target.w) * i64::from(target.h);
        if pixels <= 0 || pixels > MAX_PIXELS {
            return Err(EffectError::TargetTooLarge);
        }
        self.panes.retain(|p| !same_pane(p));
        while self.panes.len() >= 128
            || self
                .panes
                .iter()
                .map(|p| i64::from(p.target.w) * i64::from(p.target.h))
                .sum::<i64>()
                + pixels
                > MAX_PIXELS
        {
            self.panes.pop_front();
        }
        let (content, crop) = match scene {
            Some((scene, scene_scale)) => {
                self.pane_content(renderer, workspace, scene, source, target, scene_scale)?
            }
            None => {
                let result = self
                    .pane_scene(state, renderer, workspace, scale, source, target)
                    .and_then(|(scene, scene_scale)| {
                        self.pane_content(renderer, workspace, scene, source, target, scene_scale)
                    });
                // The finished snapshot is the only retained copy.
                self.scenes.retain(|entry| {
                    entry.key.workspace != workspace || entry.key.layers != SceneLayers::Preview
                });
                result?
            }
        };
        self.ensure_programs(renderer)
            .map_err(EffectError::Renderer)?;
        // Shade the corners when drawing the pane onto the output. The radius
        // is logical; a cropped scene has a different texel-to-pane ratio.
        let radius = f32::from(corner_radius)
            .min(size.w as f32 / 2.0)
            .min(size.h as f32 / 2.0)
            * crop.size.w as f32
            / target.w.max(1) as f32;
        let radii = [radius; 4];
        let retire = RetireOnDrop::new(&content, &self.retired);
        let shader = PaneShader(Arc::new(texture_shader_at_scale(
            renderer,
            content.clone(),
            &self.programs.as_ref().expect("compiled pane shader").1,
            display,
            crop,
            scale,
            radii,
            alpha,
            crop,
        )));
        let cached = CachedPane {
            workspace,
            geometry,
            target,
            corner_radius,
            sources,
            snapshot,
            shader,
            content,
            crop,
            scale,
            radii,
            shader_geometry: display,
            shader_alpha: alpha,
            _retire: retire,
        };
        let element = EffectElement::Pane(cached.shader.clone());
        self.panes.push_back(cached);
        Ok(element)
    }
    fn pane_scene(
        &mut self,
        state: &Villain,
        renderer: &mut GlesRenderer,
        workspace: usize,
        output_scale: f64,
        source: Size<i32, Logical>,
        target: Size<i32, Physical>,
    ) -> Result<(Vec<EffectElement>, f64), EffectError> {
        let scale = thumbnail_scale(output_scale, source, target);
        match self.scene(state, renderer, workspace, SceneLayers::Preview, scale) {
            // Tiny targets can round window effects down to zero pixels.
            Err(EffectError::TargetTooLarge) if scale != output_scale => self
                .scene(
                    state,
                    renderer,
                    workspace,
                    SceneLayers::Preview,
                    output_scale,
                )
                .map(|scene| (scene, output_scale)),
            result => result.map(|scene| (scene, scale)),
        }
    }

    /// Covers a pane-sized target with a workspace scene composed at
    /// `scene_scale`, returning the texture and the texel rectangle to draw.
    fn pane_content(
        &mut self,
        renderer: &mut GlesRenderer,
        workspace: usize,
        scene: Vec<EffectElement>,
        source: Size<i32, Logical>,
        target: Size<i32, Physical>,
        scene_scale: f64,
    ) -> Result<(GlesTexture, Rectangle<i32, Physical>), EffectError> {
        // An effects scene is one cached texture already at pane scale, so the
        // pane samples it instead of holding a second pane-sized copy.
        if let [EffectElement::Texture(_)] = scene.as_slice()
            && let Some(entry) = self.scenes.back().filter(|entry| {
                entry.key.workspace == workspace
                    && entry.key.layers == SceneLayers::Preview
                    && entry.key.scale == scene_scale.to_bits()
            })
        {
            let texture = entry.source.clone();
            let crop = cover_crop(texture.size(), target);
            return Ok((texture, crop));
        }
        use smithay::backend::renderer::element::utils::{
            ConstrainAlign, ConstrainScaleBehavior, constrain_render_elements,
        };
        let elements: Vec<_> = constrain_render_elements(
            scene,
            (0, 0),
            Rectangle::from_size(target),
            // Preview scenes take their workspace's output size, which differs
            // between nested outputs.
            physical_rect(Rectangle::from_size(source), scene_scale),
            ConstrainScaleBehavior::Zoom,
            ConstrainAlign::CENTER,
            Scale::from(scene_scale),
        )
        .collect();
        let texture = self.retired.hold(render_scaled_texture(
            renderer,
            target,
            scene_scale,
            &elements,
            [0.0, 0.0, 0.0, 1.0],
        )?);
        Ok((texture, Rectangle::from_size(target)))
    }
    fn ensure_programs(&mut self, renderer: &mut GlesRenderer) -> Result<(), GlesError> {
        if self.programs.is_none() {
            let shape = renderer.compile_custom_pixel_shader(
                include_str!("shape.glsl"),
                &[
                    UniformName::new("radii", UniformType::_4f),
                    UniformName::new("widths", UniformType::_4f),
                    UniformName::new("top_color", UniformType::_4f),
                    UniformName::new("right_color", UniformType::_4f),
                    UniformName::new("bottom_color", UniformType::_4f),
                    UniformName::new("left_color", UniformType::_4f),
                    UniformName::new("body", UniformType::_4f),
                    UniformName::new("shadow_data", UniformType::_4f),
                    UniformName::new("shadow_color", UniformType::_4f),
                    UniformName::new("side", UniformType::_1f),
                ],
            )?;
            let texture = renderer.compile_custom_texture_shader(
                include_str!("texture.glsl"),
                &[
                    UniformName::new("extent", UniformType::_2f),
                    UniformName::new("mask_rect", UniformType::_4f),
                    UniformName::new("radii", UniformType::_4f),
                    UniformName::new("direction", UniformType::_2f),
                    UniformName::new("blur_radius", UniformType::_1f),
                    UniformName::new("flip_y", UniformType::_1f),
                ],
            )?;
            self.programs = Some((shape, texture));
            crate::render::release_shader_compiler(renderer);
        }
        Ok(())
    }
}
#[cfg(test)]
#[path = "render_tests.rs"]
mod tests;

pub(crate) fn render_night_texture<
    E: smithay::backend::renderer::element::RenderElement<GlesRenderer>,
>(
    renderer: &mut GlesRenderer,
    size: Size<i32, Physical>,
    scale: f64,
    elements: &[E],
) -> Result<GlesTexture, EffectError> {
    paint::render_scaled_texture(renderer, size, scale, elements, [0.0, 0.0, 0.0, 1.0])
}
