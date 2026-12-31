//! Render-only workspace surfaces inside shell-owned overview panes.

use smithay::{
    backend::renderer::{
        element::{
            Id, Kind,
            memory::MemoryRenderBufferRenderElement,
            solid::SolidColorRenderElement,
            utils::{CropRenderElement, Relocate, RelocateRenderElement},
        },
        gles::GlesRenderer,
        utils::CommitCounter,
    },
    utils::{Logical, Physical, Point, Rectangle, Scale},
};

use crate::{
    cursor::CursorRenderElement,
    overview_motion::{PaneFrame, RevealFrame},
    state::Villain,
};
use knave_desktop_api::OverviewPane;
use std::{ops::RangeInclusive, time::Instant};

const SLOW_OVERVIEW_STAGE_US: u128 = 8_000;
const SLOW_OVERVIEW_TOTAL_US: u128 = 16_000;

fn log_slow_stage(stage: &'static str, started: Option<Instant>, elements: usize) {
    let Some(started) = started else {
        return;
    };
    let elapsed_us = started.elapsed().as_micros();
    if elapsed_us >= SLOW_OVERVIEW_STAGE_US {
        tracing::debug!(
            target: "villain::perf",
            event = "slow_overview_stage",
            stage,
            elapsed_us,
            elements,
            "overview composition stage exceeded timing threshold"
        );
    }
}

fn log_slow_total(path: &'static str, started: Option<Instant>, elements: usize) {
    let Some(started) = started else {
        return;
    };
    let elapsed_us = started.elapsed().as_micros();
    if elapsed_us >= SLOW_OVERVIEW_TOTAL_US {
        tracing::debug!(
            target: "villain::perf",
            event = "slow_overview_elements",
            path,
            elapsed_us,
            elements,
            "overview element generation exceeded timing threshold"
        );
    }
}

smithay::backend::renderer::element::render_elements! {
    pub OverviewRenderElement<=GlesRenderer>;
    Night=smithay::backend::renderer::gles::element::TextureShaderElement,
    Color=crate::color_pipeline::SharedShaderElement,
    Mirror=smithay::backend::renderer::element::texture::TextureRenderElement<smithay::backend::renderer::gles::GlesTexture>,
    Cursor=CursorRenderElement,
    Overlay=smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement<GlesRenderer>,
    ClippedOverlay=CropRenderElement<smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement<GlesRenderer>>,
    Window=crate::capture_window::WindowElement,
    Scene=crate::appearance::render::EffectElement,
    Swipe=CropRenderElement<RelocateRenderElement<crate::appearance::render::EffectElement>>,
    Screenshot=MemoryRenderBufferRenderElement<GlesRenderer>,
    ScreenshotOverlay=SolidColorRenderElement,
}

/// Workspace indices whose overview panes follow client content every frame:
/// the selected workspace, which Shell draws as the largest pane, and its
/// immediate neighbors without wrapping. Other panes are cached snapshots.
pub(crate) fn live_workspace_range(
    panes: &[OverviewPane],
    workspace_count: usize,
) -> Option<RangeInclusive<usize>> {
    let selected = panes
        .iter()
        .filter(|pane| (1..=workspace_count).contains(&(pane.workspace.0 as usize)))
        // The first maximum wins, so equal-sized panes pick deterministically.
        .rev()
        .max_by_key(|pane| u64::from(pane.width) * u64::from(pane.height))?
        .workspace
        .0 as usize
        - 1;
    Some(selected.saturating_sub(1)..=(selected + 1).min(workspace_count - 1))
}

/// The largest pane of a live workspace; its scene is shared by the workspace's
/// smaller panes. `panes` must be sorted largest first.
fn largest_live_pane(
    panes: &[OverviewPane],
    live: Option<&RangeInclusive<usize>>,
    workspace: usize,
) -> Option<Rectangle<i32, Logical>> {
    if !live?.contains(&workspace) {
        return None;
    }
    let pane = panes
        .iter()
        .find(|pane| pane.workspace.0 as usize == workspace + 1)?;
    Some(Rectangle::new(
        (pane.x, pane.y).into(),
        (
            i32::try_from(pane.width).ok()?,
            i32::try_from(pane.height).ok()?,
        )
            .into(),
    ))
}

impl Villain {
    /// Whether a workspace has an overview pane that tracks live content, so
    /// its clients need frame callbacks and their commits need repaints.
    pub(crate) fn overview_workspace_live(&self, workspace: usize) -> bool {
        self.overview_panes
            .iter()
            .any(|pane| pane.workspace.0 as usize == workspace + 1)
            && live_workspace_range(&self.overview_panes, self.workspaces.len())
                .is_some_and(|live| live.contains(&workspace))
    }
}

/// Overview pane textures are cached only for as long as the overview (or a
/// reopen that already has its panes queued) can show them.
fn begin_overview_frame(state: &mut Villain, renderer: &mut GlesRenderer) {
    if state.overview_panes.is_empty()
        && state.pending_overview_panes.is_none()
        && !state.overview_motion.active()
    {
        state.appearance_renderer.release_overview_cache();
    }
    if state.gestures.transition.is_none() && !state.workspace_motion.active() {
        state
            .appearance_renderer
            .release_idle_workspace_scenes(state.visible_workspaces());
    }
    state.appearance_renderer.release_retired(renderer);
    state.appearance_renderer.begin_overview_frame();
}

pub fn elements(
    state: &mut Villain,
    renderer: &mut GlesRenderer,
    cursor: Vec<CursorRenderElement>,
) -> Result<Vec<OverviewRenderElement>, crate::appearance::render::EffectError> {
    begin_overview_frame(state, renderer);
    let profile = tracing::enabled!(target: "villain::perf", tracing::Level::DEBUG);
    let total_started = profile.then(Instant::now);
    if state.screenshot.selecting() {
        let stage_started = profile.then(Instant::now);
        let result = screenshot_elements(state, renderer, cursor, Point::from((0, 0)));
        log_slow_stage(
            "screenshot",
            stage_started,
            result.as_ref().map_or(0, Vec::len),
        );
        log_slow_total(
            "screenshot",
            total_started,
            result.as_ref().map_or(0, Vec::len),
        );
        return result;
    }
    let stage_started = profile.then(Instant::now);
    let mut result: Vec<_> = cursor
        .into_iter()
        .map(OverviewRenderElement::Cursor)
        .collect();
    result.extend(
        state
            .cursor
            .drag_icon_elements(renderer, state.pointer_location, state.config.output_scale)
            .into_iter()
            .map(OverviewRenderElement::Cursor),
    );
    let mut ime_popups = std::mem::take(&mut state.input_method.popups);
    result.extend(crate::input_method::InputMethodState::render_popups(
        &mut ime_popups,
        renderer,
        Point::from((0, 0)),
        state.output_size,
        state.config.output_scale,
        |surface| state.ime_parent_origin(surface),
    ));
    state.input_method.popups = ime_popups;
    let cursor_len = result.len();
    log_slow_stage("cursor_elements", stage_started, cursor_len);
    let stage_started = profile.then(Instant::now);
    let overview = overview_elements(state, renderer, Point::from((0, 0)));
    let overview = match overview {
        Ok(overview) => overview,
        Err(error) => {
            log_slow_stage("overview", stage_started, result.len());
            return Err(error);
        }
    };
    result.extend(overview);
    log_slow_stage("overview", stage_started, result.len());
    let primary = state
        .output_layout
        .as_ref()
        .map(|outputs| outputs.primary().clone())
        .or_else(|| state.space.outputs().next().cloned());
    if let Some(output) = primary {
        result.extend(output_scene_elements(
            state,
            renderer,
            &output,
            Point::from((0, 0)),
            state.outputs_extended(),
        )?);
    } else {
        let mut effects = std::mem::take(&mut state.appearance_renderer);
        let stage_started = profile.then(Instant::now);
        let workspace = state
            .visible_workspaces()
            .next()
            .unwrap_or(state.active_workspace);
        let scene = effects.scene(
            state,
            renderer,
            workspace,
            crate::appearance::render::SceneLayers::All,
            state.config.output_scale,
        );
        state.appearance_renderer = effects;
        let scene = match scene {
            Ok(scene) => scene,
            Err(error) => {
                log_slow_stage("active_workspace_scene", stage_started, result.len());
                return Err(error);
            }
        };
        log_slow_stage("active_workspace_scene", stage_started, scene.len());
        result.extend(scene.into_iter().map(OverviewRenderElement::Scene));
    }
    log_slow_total("normal", total_started, result.len());
    Ok(result)
}

fn output_transition_scenes(
    state: &Villain,
    output: &smithay::output::Output,
    now: Instant,
) -> Vec<(usize, f64)> {
    if let Some(transition) = state.gestures.transition.as_ref()
        && transition.matches_output(output)
    {
        let width = state
            .space
            .output_geometry(output)
            .map_or(state.output_size.w, |geometry| geometry.size.w);
        let incoming = transition.offset + f64::from(transition.direction.incoming_offset(width));
        vec![
            (transition.source, transition.offset),
            (transition.target, incoming),
        ]
    } else if state.workspace_motion.matches_output(output) {
        state.workspace_motion.scenes(now)
    } else {
        Vec::new()
    }
}

pub(crate) fn output_scene_elements(
    state: &mut Villain,
    renderer: &mut GlesRenderer,
    output: &smithay::output::Output,
    fb_origin: Point<i32, Logical>,
    clip_output: bool,
) -> Result<Vec<OverviewRenderElement>, crate::appearance::render::EffectError> {
    use smithay::{backend::renderer::element::AsRenderElements, desktop::layer_map_for_output};
    let profile = tracing::enabled!(target: "villain::perf", tracing::Level::DEBUG);
    let scale = state.output_scale_for(output);
    let geometry = state
        .space
        .output_geometry(output)
        .unwrap_or_else(|| Rectangle::from_size(state.output_size));
    let offset = geometry.loc - fb_origin;
    let output_bounds = Rectangle::new(offset, geometry.size);
    let physical_clip = output_bounds.to_physical_precise_round(scale);
    // The Overview zoom draws this output's wallpaper and workspace itself.
    if state.overview_motion.reveal_covers(output, Instant::now()) {
        return Ok(Vec::new());
    }
    let scenes = output_transition_scenes(state, output, Instant::now());
    if !scenes.is_empty() {
        let mut result = Vec::new();
        let stage_started = profile.then(Instant::now);
        // Keep shell UI stationary, above the two clipped workspace scenes.
        {
            let map = layer_map_for_output(output);
            for layer in map
                .layers()
                .filter(|layer| layer.namespace() != "knave-shell-wallpaper")
            {
                if !state.layer_surface_visible(layer.wl_surface()) {
                    continue;
                }
                if let Some(layer_geometry) = map.layer_geometry(layer) {
                    let elements: Vec<
                        smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement<
                            GlesRenderer,
                        >,
                    > = layer.render_elements(
                        renderer,
                        (layer_geometry.loc + offset).to_physical_precise_round(scale),
                        Scale::from(scale),
                        1.0,
                    );
                    if clip_output {
                        result.splice(
                            0..0,
                            elements.into_iter().filter_map(|element| {
                                CropRenderElement::from_element(element, scale, physical_clip)
                                    .map(OverviewRenderElement::ClippedOverlay)
                            }),
                        );
                    } else {
                        result.splice(
                            0..0,
                            elements.into_iter().map(OverviewRenderElement::Overlay),
                        );
                    }
                }
            }
        }
        log_slow_stage("transition_overlays", stage_started, result.len());
        let mut effects = std::mem::take(&mut state.appearance_renderer);
        let scenes = (|| {
            for (workspace, x) in scenes {
                let stage_started = profile.then(Instant::now);
                let x = x.round() as i32;
                let clip = Rectangle::new((offset.x + x, offset.y).into(), geometry.size);
                let Some(clip) = clip.intersection(output_bounds) else {
                    continue;
                };
                let scene = effects.scene(
                    state,
                    renderer,
                    workspace,
                    crate::appearance::render::SceneLayers::Wallpaper,
                    scale,
                );
                let scene = match scene {
                    Ok(scene) => scene,
                    Err(error) => {
                        log_slow_stage("transition_background_scene", stage_started, 0);
                        return Err(error);
                    }
                };
                let before = result.len();
                let physical_origin = Point::<i32, Logical>::from((offset.x + x, offset.y))
                    .to_physical_precise_round(scale);
                let physical_scene_clip = clip.to_physical_precise_round(scale);
                result.extend(scene.into_iter().filter_map(|element| {
                    let shifted = RelocateRenderElement::from_element(
                        element,
                        physical_origin,
                        Relocate::Relative,
                    );
                    CropRenderElement::from_element(shifted, scale, physical_scene_clip)
                        .map(OverviewRenderElement::Swipe)
                }));
                log_slow_stage(
                    "transition_background_scene",
                    stage_started,
                    result.len().saturating_sub(before),
                );
            }
            Ok(result)
        })();
        state.appearance_renderer = effects;
        return scenes;
    }
    let stage_started = profile.then(Instant::now);
    let scene = output_scene(state, renderer, output)?;
    log_slow_stage("active_workspace_scene", stage_started, scene.len());
    if clip_output {
        let physical_offset = offset.to_physical_precise_round(scale);
        Ok(scene
            .into_iter()
            .filter_map(|element| {
                let positioned = RelocateRenderElement::from_element(
                    element,
                    physical_offset,
                    Relocate::Relative,
                );
                CropRenderElement::from_element(positioned, scale, physical_clip)
                    .map(OverviewRenderElement::Swipe)
            })
            .collect())
    } else {
        Ok(scene
            .into_iter()
            .map(OverviewRenderElement::Scene)
            .collect())
    }
}

/// Overview shell surface, workspace previews, and dimmer for the overview
/// target output. `origin` is the global logical location of the
/// framebuffer's top-left corner, so the combined nested framebuffer passes
/// the global origin and a single-output capture passes that output's origin.
/// Returns nothing when the overview is unmapped.
pub(crate) fn overview_elements(
    state: &mut Villain,
    renderer: &mut GlesRenderer,
    origin: Point<i32, Logical>,
) -> Result<Vec<OverviewRenderElement>, crate::appearance::render::EffectError> {
    use smithay::{backend::renderer::element::AsRenderElements, desktop::layer_map_for_output};
    let now = Instant::now();
    if let Some(frame) = state.overview_motion.reveal_frame(now) {
        return reveal_elements(state, renderer, frame, origin);
    }
    let mut result = Vec::new();
    if !state.overview_mapped() {
        return Ok(result);
    }
    let Some(output) = state.overview_output().cloned() else {
        return Ok(result);
    };
    let profile = tracing::enabled!(target: "villain::perf", tracing::Level::DEBUG);
    let scale = state.output_scale_for(&output);
    let target = state.overview_geometry();
    // Layer and pane coordinates are output-relative; translate them into the
    // framebuffer and clip previews so they cannot bleed onto another output.
    let offset = target.loc - origin;
    let physical_offset = offset.to_physical_precise_round(scale);
    let physical_clip = Rectangle::new(offset, target.size).to_physical_precise_round(scale);
    let stage_started = profile.then(Instant::now);
    {
        let map = layer_map_for_output(&output);
        for layer in map
            .layers()
            .filter(|layer| layer.namespace() == "knave-shell-overview")
        {
            if !state.layer_surface_visible(layer.wl_surface()) {
                continue;
            }
            if let Some(geometry) = map.layer_geometry(layer) {
                let elements: Vec<
                    smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement<
                        GlesRenderer,
                    >,
                > = layer.render_elements(
                    renderer,
                    (geometry.loc + offset).to_physical_precise_round(scale),
                    Scale::from(scale),
                    1.0,
                );
                result.extend(elements.into_iter().filter_map(|element| {
                    CropRenderElement::from_element(element, scale, physical_clip)
                        .map(OverviewRenderElement::ClippedOverlay)
                }));
            }
        }
    }
    log_slow_stage("overview_shell_layers", stage_started, result.len());
    let mut overview_panes = state.overview_panes.clone();
    overview_panes
        .sort_by_key(|pane| std::cmp::Reverse(u64::from(pane.width) * u64::from(pane.height)));
    let live = live_workspace_range(&overview_panes, state.workspaces.len());
    if state.appearance_renderer.set_overview_live(live.clone()) {
        use smithay::backend::renderer::Renderer;
        if let Err(error) = renderer.cleanup_texture_cache() {
            tracing::debug!(%error, "overview texture cleanup will retry on the next render");
        }
    }
    let sliding = state.overview_motion.slide_frames(&output, now);
    let in_motion = sliding.is_some();
    let mut frames =
        sliding.unwrap_or_else(|| state.overview_panes.iter().map(pane_frame).collect());
    frames.sort_by(|a, b| {
        (b.rect.size.w * b.rect.size.h).total_cmp(&(a.rect.size.w * a.rect.size.h))
    });
    for frame in &frames {
        if frame.alpha <= 0.0 || state.workspace_preview_scene(frame.workspace).is_none() {
            continue;
        }
        let mut effects = std::mem::take(&mut state.appearance_renderer);
        let stage_started = profile.then(Instant::now);
        let element = effects.overview_pane_at(
            state,
            renderer,
            frame.workspace,
            frame.size,
            frame.corner_radius,
            logical_rect(frame.rect),
            frame.alpha as f32,
            in_motion,
            largest_live_pane(&overview_panes, live.as_ref(), frame.workspace),
        );
        state.appearance_renderer = effects;
        let element = match element {
            Ok(element) => element,
            Err(error) => {
                log_slow_stage("overview_pane", stage_started, result.len());
                return Err(error);
            }
        };
        log_slow_stage("overview_pane", stage_started, result.len() + 1);
        let positioned =
            RelocateRenderElement::from_element(element, physical_offset, Relocate::Relative);
        result.extend(
            CropRenderElement::from_element(positioned, scale, physical_clip)
                .map(OverviewRenderElement::Swipe),
        );
    }
    // Panes past this frame's render budget show stale content until redrawn.
    if state.appearance_renderer.take_pane_deferred() {
        state.request_repaint();
    }
    result.push(OverviewRenderElement::ScreenshotOverlay(
        SolidColorRenderElement::new(
            state.overview_backdrop_id.clone(),
            physical_clip,
            CommitCounter::default(),
            [0.0, 0.0, 0.0, 0.5],
            Kind::Unspecified,
        ),
    ));
    Ok(result)
}

fn pane_frame(pane: &knave_desktop_api::OverviewPane) -> PaneFrame {
    PaneFrame {
        workspace: (pane.workspace.0 as usize).saturating_sub(1),
        size: (
            i32::try_from(pane.width).unwrap_or(i32::MAX),
            i32::try_from(pane.height).unwrap_or(i32::MAX),
        )
            .into(),
        corner_radius: pane.corner_radius,
        rect: crate::overview_motion::pane_rect(pane),
        alpha: 1.0,
    }
}

fn logical_rect(rect: Rectangle<f64, Logical>) -> Rectangle<i32, Logical> {
    Rectangle::new(
        (rect.loc.x.round() as i32, rect.loc.y.round() as i32).into(),
        (
            (rect.size.w.round() as i32).max(1),
            (rect.size.h.round() as i32).max(1),
        )
            .into(),
    )
}

/// Desktop-to-Overview zoom on one output, front to back: stationary shell
/// layers with the bar crossfading against Overview's own, the active
/// workspace scaling between the output and its pane, the Overview layer and
/// secondary panes fading in, the dimmer, then the wallpaper.
fn reveal_elements(
    state: &mut Villain,
    renderer: &mut GlesRenderer,
    frame: RevealFrame,
    origin: Point<i32, Logical>,
) -> Result<Vec<OverviewRenderElement>, crate::appearance::render::EffectError> {
    use smithay::{
        backend::renderer::element::AsRenderElements, desktop::layer_map_for_output,
        wayland::shell::wlr_layer::Layer,
    };
    let output = frame.output;
    let progress = frame.progress;
    let scale = state.output_scale_for(&output);
    let Some(geometry) = state.space.output_geometry(&output) else {
        return Ok(Vec::new());
    };
    let offset = geometry.loc - origin;
    let physical_offset = offset.to_physical_precise_round(scale);
    let physical_clip = Rectangle::new(offset, geometry.size).to_physical_precise_round(scale);
    let layer_elements = |state: &Villain,
                          renderer: &mut GlesRenderer,
                          front: bool,
                          alpha: &dyn Fn(&str) -> f32| {
        let map = layer_map_for_output(&output);
        let mut elements = Vec::new();
        // Layers iterate bottom to top; render elements are front to back.
        for layer in map.layers() {
            let namespace = layer.namespace();
            let upper = matches!(layer.layer(), Layer::Top | Layer::Overlay);
            let alpha = alpha(namespace);
            if upper != front || alpha <= 0.0 || !state.layer_surface_visible(layer.wl_surface()) {
                continue;
            }
            let Some(layer_geometry) = map.layer_geometry(layer) else {
                continue;
            };
            let surface: Vec<
                smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement<
                    GlesRenderer,
                >,
            > = layer.render_elements(
                renderer,
                (layer_geometry.loc + offset).to_physical_precise_round(scale),
                Scale::from(scale),
                alpha,
            );
            elements.splice(
                0..0,
                surface.into_iter().filter_map(|element| {
                    CropRenderElement::from_element(element, scale, physical_clip)
                        .map(OverviewRenderElement::ClippedOverlay)
                }),
            );
        }
        elements
    };
    let shown = progress as f32;
    let mut result = layer_elements(state, renderer, true, &|namespace| match namespace {
        "knave-shell-bar" => 1.0 - shown,
        "knave-shell-overview" => 0.0,
        _ => 1.0,
    });

    let main = frame.pane.as_ref().map(crate::overview_motion::pane_rect);
    let full =
        Rectangle::from_size((f64::from(geometry.size.w), f64::from(geometry.size.h)).into());
    let mut overview_panes = state.overview_panes.clone();
    overview_panes
        .sort_by_key(|pane| std::cmp::Reverse(u64::from(pane.width) * u64::from(pane.height)));
    let live = live_workspace_range(&overview_panes, state.workspaces.len());
    if !overview_panes.is_empty() && state.appearance_renderer.set_overview_live(live.clone()) {
        use smithay::backend::renderer::Renderer;
        if let Err(error) = renderer.cleanup_texture_cache() {
            tracing::debug!(%error, "overview texture cleanup will retry on the next render");
        }
    }
    let mut effects = std::mem::take(&mut state.appearance_renderer);
    let panes = (|| {
        let mut panes = Vec::new();
        let workspace = state.workspace_on_output(&output);
        let display = main.map_or(full, |main| {
            crate::overview_motion::lerp_rect(full, main, progress)
        });
        // Zoom the texture the settled card uses, so neither end of the
        // motion renders a texture of its own.
        let (size, radius) = frame.pane.as_ref().map_or((geometry.size, 0), |pane| {
            (
                (
                    i32::try_from(pane.width).unwrap_or(i32::MAX),
                    i32::try_from(pane.height).unwrap_or(i32::MAX),
                )
                    .into(),
                pane.corner_radius,
            )
        });
        let main = effects.overview_pane_at(
            state,
            renderer,
            workspace,
            size,
            radius,
            logical_rect(display),
            1.0,
            true,
            largest_live_pane(&overview_panes, live.as_ref(), workspace),
        )?;
        if state.overview_mapped() {
            let mut secondary: Vec<_> = state
                .overview_panes
                .iter()
                .filter(|pane| Some(*pane) != frame.pane.as_ref())
                .map(pane_frame)
                .collect();
            secondary.sort_by(|a, b| {
                (b.rect.size.w * b.rect.size.h).total_cmp(&(a.rect.size.w * a.rect.size.h))
            });
            for pane in secondary {
                if state.workspace_preview_scene(pane.workspace).is_none() {
                    continue;
                }
                panes.push(effects.overview_pane_at(
                    state,
                    renderer,
                    pane.workspace,
                    pane.size,
                    pane.corner_radius,
                    logical_rect(pane.rect),
                    shown,
                    true,
                    largest_live_pane(&overview_panes, live.as_ref(), pane.workspace),
                )?);
            }
        }
        Ok((main, panes))
    })();
    state.appearance_renderer = effects;
    let (main, secondary) = panes?;
    let place = |element| {
        let positioned =
            RelocateRenderElement::from_element(element, physical_offset, Relocate::Relative);
        CropRenderElement::from_element(positioned, scale, physical_clip)
            .map(OverviewRenderElement::Swipe)
    };
    // The zooming workspace stays above Overview's controls until it lands in its card.
    result.extend(place(main));
    result.extend(layer_elements(state, renderer, true, &|namespace| {
        if namespace == "knave-shell-overview" {
            shown
        } else {
            0.0
        }
    }));
    result.extend(secondary.into_iter().filter_map(place));
    result.push(OverviewRenderElement::ScreenshotOverlay(
        SolidColorRenderElement::new(
            state.overview_backdrop_id.clone(),
            physical_clip,
            CommitCounter::default(),
            [0.0, 0.0, 0.0, 0.5 * shown],
            Kind::Unspecified,
        ),
    ));
    result.extend(layer_elements(state, renderer, false, &|_| 1.0));
    Ok(result)
}

pub(crate) fn output_scene(
    state: &mut Villain,
    renderer: &mut GlesRenderer,
    output: &smithay::output::Output,
) -> Result<Vec<crate::appearance::render::EffectElement>, crate::appearance::render::EffectError> {
    if state.overview_motion.reveal_covers(output, Instant::now()) {
        return Ok(Vec::new());
    }
    let workspace = state.workspace_on_output(output);
    let mut effects = std::mem::take(&mut state.appearance_renderer);
    let elements = effects.scene(
        state,
        renderer,
        workspace,
        crate::appearance::render::SceneLayers::All,
        state.output_scale_for(output),
    );
    state.appearance_renderer = effects;
    elements
}

/// Elements for one output's own framebuffer, in output-local physical
/// coordinates. Paired DRM outputs scan out separately, unlike the combined
/// nested framebuffer built by [`elements`].
pub(crate) fn output_elements(
    state: &mut Villain,
    renderer: &mut GlesRenderer,
    output: &smithay::output::Output,
    cursor: Vec<CursorRenderElement>,
) -> Result<Vec<OverviewRenderElement>, crate::appearance::render::EffectError> {
    begin_overview_frame(state, renderer);
    let origin = state
        .space
        .output_geometry(output)
        .map(|geometry| geometry.loc)
        .unwrap_or_default();
    let scale = state.output_scale_for(output);
    if state.screenshot.selecting() {
        return screenshot_elements(
            state,
            renderer,
            cursor,
            origin.to_physical_precise_round(scale),
        );
    }
    let mut result: Vec<_> = cursor
        .into_iter()
        .map(OverviewRenderElement::Cursor)
        .collect();
    result.extend(
        state
            .cursor
            .drag_icon_elements(renderer, state.pointer_location - origin.to_f64(), scale)
            .into_iter()
            .map(OverviewRenderElement::Cursor),
    );
    let output_size = state
        .space
        .output_geometry(output)
        .map(|geo| geo.size)
        .unwrap_or(state.output_size);
    let mut ime_popups = std::mem::take(&mut state.input_method.popups);
    result.extend(crate::input_method::InputMethodState::render_popups(
        &mut ime_popups,
        renderer,
        origin,
        output_size,
        scale,
        |surface| state.ime_parent_origin(surface),
    ));
    state.input_method.popups = ime_popups;
    if state.overview_render_output() == Some(output) {
        result.extend(overview_elements(state, renderer, origin)?);
    }
    result.extend(output_scene_elements(
        state, renderer, output, origin, false,
    )?);
    Ok(result)
}

/// Draw every frozen output at its layout position. Coordinates are layout
/// physical pixels offset by the framebuffer's `origin`.
fn screenshot_elements(
    state: &Villain,
    renderer: &mut GlesRenderer,
    cursor: Vec<CursorRenderElement>,
    origin: Point<i32, Physical>,
) -> Result<Vec<OverviewRenderElement>, crate::appearance::render::EffectError> {
    // Render elements are front-to-back; keep the frozen images behind the tint and cursor.
    let mut result: Vec<_> = cursor
        .into_iter()
        .map(OverviewRenderElement::Cursor)
        .collect();
    let shift = |mut rect: Rectangle<i32, Physical>| {
        rect.loc -= origin;
        rect
    };
    let selection = state.screenshot.selection_rect().map(shift);
    let mut images = Vec::new();
    for output in state.screenshot.overlay_outputs() {
        let rect = shift(output.rect);
        let frame = rect.size;
        images.push(
            MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                rect.loc.to_f64(),
                output.background,
                None,
                // The buffer has scale 1, so its logical source is the full frame.
                Some(Rectangle::from_size(
                    (f64::from(frame.w), f64::from(frame.h)).into(),
                )),
                Some(output.logical_size),
                Kind::Unspecified,
            )
            .map_err(crate::appearance::render::EffectError::Renderer)?,
        );
        if selection.is_some() {
            let shade = [0.0, 0.0, 0.0, 0.38];
            let rects = crate::screenshot::shade_rects(rect, selection);
            for (id, rect) in output.shade_ids.iter().zip(rects) {
                if let Some(element) = solid(id.clone(), rect, shade) {
                    result.push(OverviewRenderElement::ScreenshotOverlay(element));
                }
            }
        } else if let Some(element) =
            solid(output.shade_ids[0].clone(), rect, [0.0, 0.0, 0.0, 0.12])
        {
            result.push(OverviewRenderElement::ScreenshotOverlay(element));
        }
    }
    if let (Some(selection), Some(border_ids)) = (selection, state.screenshot.border_ids()) {
        let border = [0.25, 0.78, 1.0, 1.0];
        let thickness = 2.min(selection.size.w).min(selection.size.h);
        for (id, rect) in border_ids.iter().zip([
            Rectangle::new(selection.loc, (selection.size.w, thickness).into()),
            Rectangle::new(
                (
                    selection.loc.x,
                    selection.loc.y + selection.size.h - thickness,
                )
                    .into(),
                (selection.size.w, thickness).into(),
            ),
            Rectangle::new(selection.loc, (thickness, selection.size.h).into()),
            Rectangle::new(
                (
                    selection.loc.x + selection.size.w - thickness,
                    selection.loc.y,
                )
                    .into(),
                (thickness, selection.size.h).into(),
            ),
        ]) {
            if let Some(element) = solid(id.clone(), rect, border) {
                result.push(OverviewRenderElement::ScreenshotOverlay(element));
            }
        }
    }
    result.extend(images.into_iter().map(OverviewRenderElement::Screenshot));
    Ok(result)
}

fn solid(
    id: Id,
    rect: Rectangle<i32, Physical>,
    color: [f32; 4],
) -> Option<SolidColorRenderElement> {
    (rect.size.w > 0 && rect.size.h > 0).then(|| {
        SolidColorRenderElement::new(id, rect, CommitCounter::default(), color, Kind::Unspecified)
    })
}

#[cfg(test)]
mod tests {
    use super::live_workspace_range;
    use knave_desktop_api::{OverviewPane, WorkspaceId};

    fn pane(workspace: u32, width: u32) -> OverviewPane {
        OverviewPane {
            workspace: WorkspaceId(workspace),
            x: 0,
            y: 0,
            width,
            height: width * 9 / 16,
            corner_radius: 12,
        }
    }

    #[test]
    fn live_set_is_largest_pane_and_neighbors_without_wrapping() {
        // Strip thumbnails for every workspace, neighbor previews, and the selected preview.
        let mut panes: Vec<_> = (1..=8).map(|workspace| pane(workspace, 128)).collect();
        panes.extend([pane(4, 900), pane(6, 900), pane(5, 1040)]);
        assert_eq!(live_workspace_range(&panes, 8), Some(3..=5));

        let first: Vec<_> = (1..=8)
            .map(|workspace| pane(workspace, 128))
            .chain([pane(2, 900), pane(1, 1040)])
            .collect();
        assert_eq!(live_workspace_range(&first, 8), Some(0..=1));

        let last: Vec<_> = (1..=8)
            .map(|workspace| pane(workspace, 128))
            .chain([pane(7, 900), pane(8, 1040)])
            .collect();
        assert_eq!(live_workspace_range(&last, 8), Some(6..=7));
        assert_eq!(live_workspace_range(&[pane(1, 1040)], 1), Some(0..=0));
    }

    #[test]
    fn live_set_ignores_stale_workspaces_and_empty_pane_lists() {
        assert_eq!(live_workspace_range(&[], 4), None);
        // A pane naming a removed workspace cannot select the live set.
        assert_eq!(
            live_workspace_range(&[pane(9, 1040), pane(2, 128)], 4),
            Some(0..=2)
        );
        assert_eq!(live_workspace_range(&[pane(1, 1040)], 0), None);
    }
}
