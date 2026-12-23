//! The nested Winit backend and the one-frame render path.

use smithay::{
    backend::{
        input::{
            AbsolutePositionEvent, Axis, AxisSource, Event, InputEvent, KeyState, PointerAxisEvent,
            PointerButtonEvent, TouchEvent,
        },
        renderer::{
            damage::OutputDamageTracker,
            element::texture::{TextureBuffer, TextureRenderElement},
            gles::{GlesRenderer, GlesTexture},
        },
        winit::{self, WinitEvent},
    },
    desktop::{Space, Window},
    input::pointer::{AxisFrame, ButtonEvent},
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::calloop::EventLoop,
    utils::{Logical, Physical, Size, Transform},
};

use crate::state::Villain;
use std::time::Instant;

const SLOW_FRAME_US: u128 = 16_000;
const SLOW_FRAME_STAGE_US: u128 = 8_000;

pub struct Winit {
    backend: winit::WinitGraphicsBackend<GlesRenderer>,
    output: Output,
    damage: OutputDamageTracker,
    mirror_cache: Option<TextureBuffer<GlesTexture>>,
    redraw_requested: bool,
}

impl Winit {
    pub(crate) fn clear_mirror_cache(&mut self) {
        self.mirror_cache = None;
    }

    pub fn request_redraw(&mut self) {
        if !self.redraw_requested {
            self.backend.window().request_redraw();
            self.redraw_requested = true;
        }
    }

    pub(crate) fn renderer(&mut self) -> &mut GlesRenderer {
        self.backend.renderer()
    }

    pub(crate) fn set_scale(
        &mut self,
        scale: f64,
        outputs: Option<&crate::output_layout::OutputLayout>,
        space: &mut Space<Window>,
    ) -> Size<i32, Logical> {
        self.resize(self.backend.window_size(), scale, outputs, space)
    }

    fn resize(
        &mut self,
        size: Size<i32, Physical>,
        scale: f64,
        outputs: Option<&crate::output_layout::OutputLayout>,
        space: &mut Space<Window>,
    ) -> Size<i32, Logical> {
        let transform = if outputs.is_some() {
            Transform::Normal
        } else {
            Transform::Flipped180
        };
        let mut primary = size;
        if let Some(outputs) = outputs {
            let total_weight = 4 + (outputs.outputs().len() as i64 - 1) * 3;
            primary.w = ((i64::from(size.w) * 4 / total_weight) as i32).max(1);
            let remaining = size.w - primary.w;
            let additional = outputs.outputs().len() - 1;
            let mut x = output_logical_size(primary, scale).w;
            for (index, output) in outputs.outputs().iter().skip(1).enumerate() {
                let start = remaining * index as i32 / additional as i32;
                let end = remaining * (index + 1) as i32 / additional as i32;
                let size = ((end - start).max(1), (size.h * 3 / 4).max(1)).into();
                update_nested_output(output, size, scale, transform, (x, 0));
                space.map_output(output, (x, 0));
                x += output_logical_size(size, scale).w;
            }
            self.damage = OutputDamageTracker::new(size, scale, Transform::Flipped180);
        }
        update_nested_output(&self.output, primary, scale, transform, (0, 0));
        output_logical_size(primary, scale)
    }
}

fn update_nested_output(
    output: &Output,
    size: Size<i32, Physical>,
    scale: f64,
    transform: Transform,
    location: (i32, i32),
) {
    let mode = Mode {
        size,
        refresh: 60_000,
    };
    output.change_current_state(
        Some(mode),
        Some(transform),
        Some(Scale::Fractional(scale)),
        Some(location.into()),
    );
    if output.preferred_mode().is_none() {
        output.set_preferred(mode);
    }
}

fn nested_output(state: &Villain, name: &str) -> Output {
    let output = Output::new(
        name.into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Villain".into(),
            model: "Nested Winit output".into(),
            serial_number: String::new(),
        },
    );
    output.create_global::<Villain>(&state.display_handle);
    output
}

/// Convert a physical output extent to the compositor's integer logical grid.
/// Scale may be fractional even though Smithay's typed geometry Scale is integer.
pub(crate) fn output_logical_size(size: Size<i32, Physical>, scale: f64) -> Size<i32, Logical> {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    (
        (f64::from(size.w) / scale).round() as i32,
        (f64::from(size.h) / scale).round() as i32,
    )
        .into()
}

/// Frees Mesa's GLSL builtin-function library, about 5 MiB of heap that Mesa
/// otherwise keeps for the context's lifetime. Call after compiling shaders;
/// a later compile rebuilds it on demand.
pub(crate) fn release_shader_compiler(
    renderer: &mut smithay::backend::renderer::gles::GlesRenderer,
) {
    if let Err(error) = renderer.with_context(|gl| unsafe { gl.ReleaseShaderCompiler() }) {
        tracing::debug!(%error, "could not release the shader compiler");
        return;
    }
    crate::heap::trim();
}

/// Start a nested output and connect its events to the compositor loop.
pub fn init_winit(
    event_loop: &mut EventLoop<Villain>,
    state: &mut Villain,
) -> Result<(), Box<dyn std::error::Error>> {
    let (mut backend, winit_source) = winit::init()?;
    release_shader_compiler(backend.renderer());
    let output_scale = state.config.output_scale;
    // Villain renders the cursor into its nested output. Winit only supplies
    // host pointer events and hides the host cursor while it is over this window.
    backend.window().set_cursor_visible(false);
    let output = nested_output(state, "villain-output");
    state.space.map_output(&output, (0, 0));
    let nested_count =
        if std::env::var_os("VILLAIN_TEST_THREE_OUTPUTS").is_some_and(|flag| flag == "1") {
            3
        } else if std::env::var_os("VILLAIN_TEST_TWO_OUTPUTS").is_some_and(|flag| flag == "1") {
            2
        } else {
            1
        };
    if nested_count > 1 {
        let outputs = std::iter::once(output.clone())
            .chain(
                (2..=nested_count)
                    .map(|index| nested_output(state, &format!("villain-output-{index}"))),
            )
            .collect();
        let mut layout = crate::output_layout::OutputLayout::from_outputs(outputs)
            .with_workspace_config(&state.config)?;
        if !state.config.output.mirror {
            state.active_workspace = layout.initial_workspace();
        }
        layout.set_mirror(state.config.output.mirror, state.active_workspace);
        state.output_layout = Some(layout);
        state.trim_dynamic_workspaces();
    }
    let damage = OutputDamageTracker::from_output(&output);
    let mut winit = Winit {
        backend,
        output,
        damage,
        mirror_cache: None,
        redraw_requested: false,
    };
    state.output_size =
        winit.set_scale(output_scale, state.output_layout.as_ref(), &mut state.space);
    state.winit = Some(winit);
    state.ensure_touch();
    event_loop
        .handle()
        .insert_source(winit_source, move |event, _, state| match event {
            WinitEvent::Resized { size, .. } => {
                state.cancel_swipe(0);
                state.cancel_workspace_motion();
                state.overview_panes.clear();
                state.pending_overview_panes = None;
                state.output_size = state.winit.as_mut().unwrap().resize(
                    size,
                    state.config.output_scale,
                    state.output_layout.as_ref(),
                    &mut state.space,
                );
                state.relayout_active_workspace();
                crate::screenshot::cancel(state, true);
                state.request_repaint();
            }
            WinitEvent::Input(InputEvent::Keyboard { event }) => {
                state.activity();
                crate::keybinds::handle_keyboard_event(state, event);
            }
            WinitEvent::Input(_) if state.session_lock.active => {}
            WinitEvent::Input(InputEvent::PointerMotionAbsolute { event }) => {
                state.activity();
                let mut location = (
                    event.x() / state.config.output_scale,
                    event.y() / state.config.output_scale,
                )
                    .into();
                if state.outputs_mirrored() {
                    location = state.clamp_to_outputs(location);
                }
                state.handle_absolute_pointer_motion(location, event.time());
            }
            WinitEvent::Input(InputEvent::PointerButton { event }) => {
                state.activity();
                if crate::screenshot::pointer_button(
                    state,
                    event.button_code(),
                    event.state() == smithay::backend::input::ButtonState::Pressed,
                    event.time().millis(),
                ) {
                    return;
                }
                if event.state() == smithay::backend::input::ButtonState::Pressed {
                    state.focus_output_at_pointer();
                }
                if state.handle_compositor_button(
                    event.button_code(),
                    event.state(),
                    event.time().millis(),
                ) {
                    return;
                }
                state.refresh_pointer_and_focus(event.time().millis());
                let pointer = state.pointer.clone();
                pointer.button(
                    state,
                    &ButtonEvent {
                        serial: smithay::utils::SERIAL_COUNTER.next_serial(),
                        time: event.time(),
                        button: event.button_code(),
                        state: event.state(),
                    },
                );
                pointer.frame(state);
                state.update_interaction_cursor();
            }
            WinitEvent::Input(InputEvent::PointerAxis { event }) => {
                state.activity();
                state.finish_workspace_motion();
                if state.screenshot.intercepting_pointer() {
                    return;
                }
                let mut frame = AxisFrame::new(event.time()).source(event.source());
                for axis in [Axis::Horizontal, Axis::Vertical] {
                    let amount = event
                        .amount(axis)
                        .unwrap_or_else(|| event.amount_v120(axis).unwrap_or(0.0) * 15.0 / 120.0);
                    frame = frame
                        .value(axis, amount)
                        .relative_direction(axis, event.relative_direction(axis));
                    if let Some(steps) = event.amount_v120(axis) {
                        frame = frame.v120(axis, steps as i32);
                    }
                    if event.source() == AxisSource::Finger && event.amount(axis) == Some(0.0) {
                        frame = frame.stop(axis);
                    }
                }
                let pointer = state.pointer.clone();
                pointer.axis(state, frame);
                pointer.frame(state);
            }
            WinitEvent::Input(InputEvent::TouchDown { event }) => {
                state.activity();
                let location = (
                    event.x() / state.config.output_scale,
                    event.y() / state.config.output_scale,
                )
                    .into();
                state.handle_touch_down(event.slot(), location, event.time());
                state.handle_touch_frame();
            }
            WinitEvent::Input(InputEvent::TouchMotion { event }) => {
                state.activity();
                let location = (
                    event.x() / state.config.output_scale,
                    event.y() / state.config.output_scale,
                )
                    .into();
                state.handle_touch_motion(event.slot(), location, event.time());
                state.handle_touch_frame();
            }
            WinitEvent::Input(InputEvent::TouchUp { event }) => {
                state.activity();
                state.handle_touch_up(event.slot(), event.time());
                state.handle_touch_frame();
            }
            WinitEvent::Input(InputEvent::TouchCancel { .. }) => {
                state.activity();
                state.handle_touch_cancel();
            }
            WinitEvent::Focus(focused) => {
                state.host_focused = focused;
                if !focused {
                    state.cancel_swipe(0);
                    state.cancel_workspace_motion();
                    state.cancel_touch();
                    state.cancel_tablet_tools();
                    crate::screenshot::cancel(state, false);
                    state.screenshot.clear_intercepted_buttons();
                    state.release_pointer_buttons();
                    let keyboard = state.keyboard.clone();
                    for code in keyboard.pressed_keys() {
                        keyboard.input::<(), _>(
                            state,
                            code,
                            KeyState::Released,
                            smithay::utils::SERIAL_COUNTER.next_serial(),
                            smithay::backend::input::InputTime::now(),
                            |_, _, _| smithay::input::keyboard::FilterResult::Forward,
                        );
                    }
                    state.suppressed_keys.clear();
                    state.pending_modifier = None;
                }
                if focused {
                    state.refresh_pointer_surface(0);
                    state.restore_active_workspace_focus();
                } else {
                    state.refresh_pointer(0);
                }
            }
            WinitEvent::Redraw => {
                state.request_repaint();
                render_frame(state);
            }
            WinitEvent::CloseRequested => state.loop_signal.stop(),
            _ => {}
        })?;

    Ok(())
}

fn render_frame(state: &mut Villain) {
    let Some(mut winit) = state.winit.take() else {
        return;
    };
    winit.redraw_requested = false;
    if !state.repaint_needed {
        state.winit = Some(winit);
        return;
    }
    state.repaint_needed = false;

    let profile = tracing::enabled!(target: "villain::perf", tracing::Level::DEBUG);
    let frame_started = profile.then(Instant::now);
    let mut bind_us = 0;
    let mut elements_us = 0;
    let mut cursor_us = 0;
    let mut overview_us = 0;
    let mut night_light_us = 0;
    let mut output_us = 0;
    let mut submit_us = 0;

    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let stage_started = profile.then(Instant::now);
        let age = winit.backend.buffer_age().unwrap_or(0);
        let host_size = output_logical_size(winit.backend.window_size(), state.config.output_scale);
        let (renderer, mut framebuffer) = winit.backend.bind()?;
        if state.outputs_mirrored() {
            let scale = state.config.output_scale;
            let primary_size = state.output_size;
            let primary_phys = primary_size.to_physical_precise_round(scale);
            let texture = if state.session_lock.active {
                let elements = state
                    .session_lock
                    .elements(renderer, &winit.output, (0, 0), scale);
                crate::appearance::render::render_night_texture(
                    renderer,
                    primary_phys,
                    scale,
                    &elements,
                )?
            } else {
                let now = state.start_time.elapsed();
                let cursor_elements =
                    state
                        .cursor
                        .render_elements(renderer, state.pointer_location, now, scale);
                let primary_elements =
                    crate::overview_render::elements(state, renderer, cursor_elements)?;
                if state.appearance_renderer.retired_pending() {
                    state.request_repaint();
                }
                let primary_elements =
                    state
                        .night_light
                        .apply(0, renderer, primary_size, scale, primary_elements)?;
                crate::appearance::render::render_night_texture(
                    renderer,
                    primary_phys,
                    scale,
                    &primary_elements,
                )?
            };
            let buffer = TextureBuffer::from_texture(renderer, texture, 1, Transform::Normal, None);
            winit.mirror_cache = Some(buffer);
            let buffer = winit.mirror_cache.as_ref().unwrap();
            let src = smithay::utils::Rectangle::from_size(
                (f64::from(primary_phys.w), f64::from(primary_phys.h)).into(),
            );
            let mut mirror_elements = vec![TextureRenderElement::from_texture_buffer(
                (0.0, 0.0),
                buffer,
                Some(1.0),
                Some(src),
                Some(primary_size),
                smithay::backend::renderer::element::Kind::Unspecified,
            )];
            let geometries = state
                .output_layout
                .iter()
                .flat_map(|layout| layout.outputs().iter().skip(1))
                .filter_map(|output| state.space.output_geometry(output));
            for geometry in geometries {
                let fit = crate::output_layout::mirror_fit(primary_size, geometry);
                mirror_elements.push(TextureRenderElement::from_texture_buffer(
                    (f64::from(fit.loc.x), f64::from(fit.loc.y)),
                    buffer,
                    Some(1.0),
                    Some(src),
                    Some(fit.size),
                    smithay::backend::renderer::element::Kind::Unspecified,
                ));
            }
            let result = winit.damage.render_output(
                renderer,
                &mut framebuffer,
                0,
                &mirror_elements,
                [0.0, 0.0, 0.0, 1.0],
            )?;
            let damage = result.damage.cloned();
            drop(framebuffer);
            if let Some(damage) = damage {
                winit.backend.submit(Some(&damage))?;
                if state.session_lock.active {
                    for output in state.space.outputs() {
                        state.session_lock.presented(output);
                    }
                    state.ipc_server.poll_lock_waiters();
                }
            }
            state.schedule_frame_callbacks(&winit.output);
            if !state.session_lock.active {
                let delay = state
                    .cursor
                    .next_animation_delay(state.start_time.elapsed());
                state.schedule_cursor_frame(delay);
            }
            return Ok(());
        }
        if state.session_lock.active {
            let scale = state.config.output_scale;
            let mut elements = Vec::new();
            for output in state.space.outputs() {
                if let Some(rect) = state.space.output_geometry(output) {
                    let loc = rect.to_physical_precise_round(scale).loc;
                    elements.extend(state.session_lock.elements(
                        renderer,
                        output,
                        (loc.x, loc.y),
                        scale,
                    ));
                }
            }
            let result = winit.damage.render_output(
                renderer,
                &mut framebuffer,
                0,
                &elements,
                [0., 0., 0., 1.],
            )?;
            let damage = result.damage.cloned();
            drop(framebuffer);
            if let Some(damage) = damage {
                winit.backend.submit(Some(&damage))?;
                for output in state.space.outputs() {
                    state.session_lock.presented(output);
                }
                state.ipc_server.poll_lock_waiters();
            }
            state.schedule_frame_callbacks(&winit.output);
            return Ok(());
        }
        if let Some(started) = stage_started {
            bind_us = started.elapsed().as_micros();
        }
        let now = state.start_time.elapsed();
        let stage_started = profile.then(Instant::now);
        let cursor_elements = state.cursor.render_elements(
            renderer,
            state.pointer_location,
            now,
            state.config.output_scale,
        );
        if let Some(started) = stage_started {
            cursor_us = started.elapsed().as_micros();
        }
        let stage_started = profile.then(Instant::now);
        let mut elements = crate::overview_render::elements(state, renderer, cursor_elements)?;
        // One more frame deletes this frame's retired textures once it has flipped.
        if state.appearance_renderer.retired_pending() {
            state.request_repaint();
        }
        // A region selection already draws every output's frozen frame.
        if let Some(outputs) = &state.output_layout
            && !outputs.is_mirrored()
            && !state.screenshot.selecting()
        {
            let remaining = outputs.outputs()[1..].to_vec();
            for output in &remaining {
                elements.extend(crate::overview_render::output_scene_elements(
                    state,
                    renderer,
                    output,
                    smithay::utils::Point::from((0, 0)),
                    true,
                )?);
            }
        }
        if let Some(started) = stage_started {
            overview_us = started.elapsed().as_micros();
        }
        elements_us = cursor_us + overview_us;
        let stage_started = profile.then(Instant::now);
        let elements =
            state
                .night_light
                .apply(0, renderer, host_size, state.config.output_scale, elements)?;
        if let Some(started) = stage_started {
            night_light_us = started.elapsed().as_micros();
        }
        let stage_started = profile.then(Instant::now);
        let result = winit.damage.render_output(
            renderer,
            &mut framebuffer,
            age,
            &elements,
            [0.0, 0.0, 0.0, 1.0],
        )?;
        if let Some(started) = stage_started {
            output_us = started.elapsed().as_micros();
        }
        let damage = result.damage.cloned();
        drop(framebuffer);
        let stage_started = profile.then(Instant::now);
        if let Some(damage) = damage {
            winit.backend.submit(Some(&damage))?;
        }
        if let Some(started) = stage_started {
            submit_us = started.elapsed().as_micros();
        }
        state.schedule_frame_callbacks(&winit.output);
        let delay = state.cursor.next_animation_delay(now);
        state.schedule_cursor_frame(delay);
        Ok(())
    })();
    if let Some(started) = frame_started {
        let frame_us = started.elapsed().as_micros();
        let slow_frame = frame_us >= SLOW_FRAME_US;
        let slow_stage = [
            bind_us,
            elements_us,
            cursor_us,
            overview_us,
            night_light_us,
            output_us,
            submit_us,
        ]
        .into_iter()
        .any(|duration| duration >= SLOW_FRAME_STAGE_US);
        if slow_frame || slow_stage {
            tracing::debug!(
                target: "villain::perf",
                event = "slow_render_frame",
                frame_us,
                bind_us,
                elements_us,
                cursor_us,
                overview_us,
                night_light_us,
                output_us,
                submit_us,
                success = result.is_ok(),
                "render frame exceeded timing threshold"
            );
        }
    }
    if let Err(error) = result {
        state.cancel_swipe(0);
        state.cancel_workspace_motion();
        tracing::error!(%error, "Winit render failed");
        state.repaint_needed = true;
    }
    state.winit = Some(winit);
}
