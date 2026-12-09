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

use crate::{cursor::CursorRenderElement, state::Villain};
use std::time::Instant;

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
    Cursor=CursorRenderElement,
    Overlay=smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement<GlesRenderer>,
    ClippedOverlay=CropRenderElement<smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement<GlesRenderer>>,
    Window=crate::capture_window::WindowElement,
    Scene=crate::appearance::render::EffectElement,
    Swipe=CropRenderElement<RelocateRenderElement<crate::appearance::render::EffectElement>>,
    Screenshot=MemoryRenderBufferRenderElement<GlesRenderer>,
    ScreenshotOverlay=SolidColorRenderElement,
}

pub fn elements(
    state: &mut Villain,
    renderer: &mut GlesRenderer,
    cursor: Vec<CursorRenderElement>,
) -> Result<Vec<OverviewRenderElement>, crate::appearance::render::EffectError> {
    state.appearance_renderer.begin_overview_frame();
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
    let cursor_len = result.len();
    log_slow_stage("cursor_elements", stage_started, cursor_len);
    let now = std::time::Instant::now();
    let scenes = if let Some(transition) = state.gestures.transition {
        let incoming = transition.offset
            + f64::from(transition.direction.incoming_offset(state.output_size.w));
        vec![
            (transition.source, transition.offset),
            (transition.target, incoming),
        ]
    } else {
        state.workspace_motion.scenes(now)
    };
    if !scenes.is_empty() {
        use smithay::{
            backend::renderer::element::AsRenderElements, desktop::layer_map_for_output,
        };
        let output_scale = state.config.output_scale;
        let stage_started = profile.then(Instant::now);
        // Keep shell UI stationary, above the two clipped workspace scenes.
        for output in state.space.outputs() {
            let map = layer_map_for_output(output);
            for layer in map
                .layers()
                .filter(|layer| layer.namespace() != "knave-shell-wallpaper")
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
                        geometry.loc.to_physical_precise_round(output_scale),
                        Scale::from(output_scale),
                        1.0,
                    );
                    result.splice(
                        cursor_len..cursor_len,
                        elements.into_iter().map(OverviewRenderElement::Overlay),
                    );
                }
            }
        }
        log_slow_stage("transition_overlays", stage_started, result.len());
        let width = state.output_size.w;
        let bounds = Rectangle::from_size((width, state.output_size.h).into());
        let mut effects = std::mem::take(&mut state.appearance_renderer);
        let scenes = (|| {
            for (workspace, x) in scenes {
                let stage_started = profile.then(Instant::now);
                let x = x.round() as i32;
                let clip = Rectangle::new((x, 0).into(), (width, state.output_size.h).into());
                let Some(clip) = clip.intersection(bounds) else {
                    continue;
                };
                let scene = effects.scene(
                    state,
                    renderer,
                    workspace,
                    crate::appearance::render::SceneLayers::Wallpaper,
                    state.config.output_scale,
                );
                let scene = match scene {
                    Ok(scene) => scene,
                    Err(error) => {
                        log_slow_stage("transition_background_scene", stage_started, 0);
                        return Err(error);
                    }
                };
                let before = result.len();
                result.extend(scene.into_iter().filter_map(|element| {
                    let physical_origin =
                        smithay::utils::Point::<i32, smithay::utils::Logical>::from((x, 0))
                            .to_physical_precise_round(output_scale);
                    let physical_clip = clip.to_physical_precise_round(output_scale);
                    let shifted = RelocateRenderElement::from_element(
                        element,
                        physical_origin,
                        Relocate::Relative,
                    );
                    CropRenderElement::from_element(shifted, output_scale, physical_clip)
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
        log_slow_total(
            "transition",
            total_started,
            scenes.as_ref().map_or(0, Vec::len),
        );
        return scenes;
    }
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
    let scene_len = scene.len();
    log_slow_stage("active_workspace_scene", stage_started, scene_len);
    if state.output_pair.is_some() {
        let scale = state.config.output_scale;
        let clip = state
            .workspace_output_geometry(workspace)
            .to_physical_precise_round(scale);
        result.extend(scene.into_iter().filter_map(|element| {
            let positioned =
                RelocateRenderElement::from_element(element, clip.loc, Relocate::Relative);
            CropRenderElement::from_element(positioned, scale, clip)
                .map(OverviewRenderElement::Swipe)
        }));
    } else {
        result.extend(scene.into_iter().map(OverviewRenderElement::Scene));
    }
    log_slow_total("normal", total_started, result.len());
    Ok(result)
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
    let mut result = Vec::new();
    if !state.overview_mapped() {
        return Ok(result);
    }
    let Some(output) = state.overview_output().cloned() else {
        return Ok(result);
    };
    let profile = tracing::enabled!(target: "villain::perf", tracing::Level::DEBUG);
    let scale = state.config.output_scale;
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
    for pane in &overview_panes {
        if state
            .workspace_preview_scene(pane.workspace.0 as usize - 1)
            .is_none()
        {
            continue;
        }
        let Ok(width) = i32::try_from(pane.width) else {
            continue;
        };
        let Ok(height) = i32::try_from(pane.height) else {
            continue;
        };
        let mut effects = std::mem::take(&mut state.appearance_renderer);
        let stage_started = profile.then(Instant::now);
        let element = effects.overview_pane(
            state,
            renderer,
            pane.workspace.0 as usize - 1,
            Rectangle::new((pane.x, pane.y).into(), (width, height).into()),
            pane.corner_radius,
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

pub(crate) fn output_scene(
    state: &mut Villain,
    renderer: &mut GlesRenderer,
    output: &smithay::output::Output,
) -> Result<Vec<crate::appearance::render::EffectElement>, crate::appearance::render::EffectError> {
    let workspace = state.workspace_on_output(output);
    let mut effects = std::mem::take(&mut state.appearance_renderer);
    let elements = effects.scene(
        state,
        renderer,
        workspace,
        crate::appearance::render::SceneLayers::All,
        state.config.output_scale,
    );
    state.appearance_renderer = effects;
    elements
}

/// Elements for one output's own framebuffer, in output-local physical
/// coordinates. Paired DRM outputs scan out separately, unlike the combined
/// nested framebuffer built by [`elements`]. Workspace transitions are blocked
/// while outputs are paired, so only the settled scene is drawn.
pub(crate) fn output_elements(
    state: &mut Villain,
    renderer: &mut GlesRenderer,
    output: &smithay::output::Output,
    cursor: Vec<CursorRenderElement>,
) -> Result<Vec<OverviewRenderElement>, crate::appearance::render::EffectError> {
    state.appearance_renderer.begin_overview_frame();
    let origin = state
        .space
        .output_geometry(output)
        .map(|geometry| geometry.loc)
        .unwrap_or_default();
    let scale = state.config.output_scale;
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
    if state.overview_output() == Some(output) {
        result.extend(overview_elements(state, renderer, origin)?);
    }
    result.extend(
        output_scene(state, renderer, output)?
            .into_iter()
            .map(OverviewRenderElement::Scene),
    );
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
