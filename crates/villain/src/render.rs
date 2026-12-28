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
    utils::{Logical, Physical, Point, Rectangle, Size, Transform},
};

use crate::state::Villain;
use std::time::Instant;

const SLOW_FRAME_US: u128 = 16_000;
const SLOW_FRAME_STAGE_US: u128 = 8_000;

#[derive(Clone, Copy, Debug)]
struct NestedSlot {
    host_phys: Rectangle<i32, Physical>,
    logical: Rectangle<i32, Logical>,
    transform: knave_config::OutputTransform,
    scale: f64,
}

impl NestedSlot {
    fn host_logical(self, host_scale: f64) -> Rectangle<i32, Logical> {
        Rectangle::new(
            (
                (f64::from(self.host_phys.loc.x) / host_scale).round() as i32,
                (f64::from(self.host_phys.loc.y) / host_scale).round() as i32,
            )
                .into(),
            output_logical_size(self.host_phys.size, host_scale),
        )
    }

    fn map_host_to_logical(self, host: Point<f64, Physical>) -> Point<f64, Logical> {
        let w = f64::from(self.host_phys.size.w.max(1));
        let h = f64::from(self.host_phys.size.h.max(1));
        let u = ((host.x - f64::from(self.host_phys.loc.x)) / w).clamp(0.0, 1.0);
        let v = ((host.y - f64::from(self.host_phys.loc.y)) / h).clamp(0.0, 1.0);
        let lw = f64::from(self.logical.size.w.max(1));
        let lh = f64::from(self.logical.size.h.max(1));
        let x = f64::from(self.logical.loc.x) + (u * lw).clamp(0.0, (lw - 1.0).max(0.0));
        let y = f64::from(self.logical.loc.y) + (v * lh).clamp(0.0, (lh - 1.0).max(0.0));
        (x, y).into()
    }
}

pub struct Winit {
    backend: winit::WinitGraphicsBackend<GlesRenderer>,
    output: Output,
    damage: OutputDamageTracker,
    mirror_cache: Option<TextureBuffer<GlesTexture>>,
    offscreen_caches: Vec<TextureBuffer<GlesTexture>>,
    slots: Vec<NestedSlot>,
    host_scale: f64,
    redraw_requested: bool,
}

impl Winit {
    pub(crate) fn clear_mirror_cache(&mut self) {
        self.mirror_cache = None;
        self.offscreen_caches.clear();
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

    pub(crate) fn set_layout(
        &mut self,
        scale: f64,
        config: &knave_config::OutputConfig,
        workspace_outputs: Option<&crate::output_layout::OutputLayout>,
        space: &mut Space<Window>,
    ) -> Size<i32, Logical> {
        self.resize(
            self.backend.window_size(),
            scale,
            config,
            workspace_outputs,
            space,
        )
    }

    fn needs_offscreen(&self) -> bool {
        self.slots.iter().any(|slot| {
            slot.transform != knave_config::OutputTransform::Normal
                || (slot.scale - self.host_scale).abs() > f64::EPSILON
                || slot.logical.loc != slot.host_logical(self.host_scale).loc
        })
    }

    fn host_to_logical(&self, host: Point<f64, Physical>, mirrored: bool) -> Point<f64, Logical> {
        if !self.needs_offscreen() {
            return (host.x / self.host_scale, host.y / self.host_scale).into();
        }
        let candidates = if mirrored {
            &self.slots[..1.min(self.slots.len())]
        } else {
            &self.slots[..]
        };
        let slot = candidates
            .iter()
            .find(|slot| slot.host_phys.to_f64().contains(host))
            .or_else(|| {
                candidates.iter().min_by(|a, b| {
                    let dist = |r: Rectangle<i32, Physical>| {
                        let cx = host.x.clamp(
                            f64::from(r.loc.x),
                            f64::from(r.loc.x + r.size.w - 1).max(f64::from(r.loc.x)),
                        );
                        let cy = host.y.clamp(
                            f64::from(r.loc.y),
                            f64::from(r.loc.y + r.size.h - 1).max(f64::from(r.loc.y)),
                        );
                        (cx - host.x).powi(2) + (cy - host.y).powi(2)
                    };
                    dist(a.host_phys).total_cmp(&dist(b.host_phys))
                })
            });
        match slot {
            Some(slot) => slot.map_host_to_logical(host),
            None => (host.x / self.host_scale, host.y / self.host_scale).into(),
        }
    }

    fn resize(
        &mut self,
        size: Size<i32, Physical>,
        scale: f64,
        config: &knave_config::OutputConfig,
        workspace_outputs: Option<&crate::output_layout::OutputLayout>,
        space: &mut Space<Window>,
    ) -> Size<i32, Logical> {
        self.clear_mirror_cache();
        self.host_scale = crate::output_pair::normalize_scale(scale);
        self.slots.clear();

        let host_slots: Vec<(Output, Rectangle<i32, Physical>)> =
            if let Some(layout) = workspace_outputs {
                let monitors = layout.outputs();
                let count = monitors.len();
                let total_weight = 4 + (count as i32 - 1) * 3;
                let mut slots = Vec::with_capacity(count);
                let mut cursor = 0;
                for (index, output) in monitors.iter().enumerate() {
                    let weight_before = if index == 0 {
                        0
                    } else {
                        4 + (index as i32 - 1) * 3
                    };
                    let weight = if index == 0 { 4 } else { 3 };
                    let length = match config.layout {
                        knave_config::OutputLayout::Horizontal => size.w,
                        knave_config::OutputLayout::Vertical => size.h,
                    };
                    let start = (i64::from(length) * i64::from(weight_before)
                        / i64::from(total_weight)) as i32;
                    let end = if index + 1 == count {
                        length
                    } else {
                        (i64::from(length) * i64::from(weight_before + weight)
                            / i64::from(total_weight)) as i32
                    };
                    let segment = (end - start).max(1);
                    let host_rect = match config.layout {
                        knave_config::OutputLayout::Horizontal => Rectangle::new(
                            (cursor, 0).into(),
                            (
                                segment,
                                if index == 0 {
                                    size.h
                                } else {
                                    (size.h * 3 / 4).max(1)
                                },
                            )
                                .into(),
                        ),
                        knave_config::OutputLayout::Vertical => Rectangle::new(
                            (0, cursor).into(),
                            (
                                if index == 0 {
                                    size.w
                                } else {
                                    (size.w * 3 / 4).max(1)
                                },
                                segment,
                            )
                                .into(),
                        ),
                    };
                    slots.push((output.clone(), host_rect));
                    cursor += segment;
                }
                slots
            } else {
                vec![(self.output.clone(), Rectangle::from_size(size))]
            };

        let mut cursor = Point::<i32, Logical>::from((0, 0));
        let mut primary_logical = output_logical_size(size, self.host_scale);
        for (index, (output, host_phys)) in host_slots.iter().enumerate() {
            let entry = config.resolved_display(&output.name());
            let out_scale = crate::output_pair::normalize_scale(entry.scale.unwrap_or(scale));
            let out_transform = entry.transform.unwrap_or_default();
            let sm_transform = crate::output_pair::smithay_transform(out_transform);
            let mode_size = host_phys.size;
            let logical_size =
                output_logical_size(sm_transform.transform_size(mode_size), out_scale);
            let location = match entry.position {
                Some([x, y]) => Point::from((x, y)),
                None => {
                    let loc = cursor;
                    match config.layout {
                        knave_config::OutputLayout::Horizontal => cursor.x += logical_size.w,
                        knave_config::OutputLayout::Vertical => cursor.y += logical_size.h,
                    }
                    loc
                }
            };
            let output_transform = if workspace_outputs.is_none()
                && out_transform == knave_config::OutputTransform::Normal
                && (out_scale - self.host_scale).abs() <= f64::EPSILON
                && location == Point::from((0, 0))
            {
                Transform::Flipped180
            } else {
                sm_transform
            };
            update_nested_output(
                output,
                mode_size,
                out_scale,
                output_transform,
                (location.x, location.y),
            );
            space.map_output(output, location);
            self.slots.push(NestedSlot {
                host_phys: *host_phys,
                logical: Rectangle::new(location, logical_size),
                transform: out_transform,
                scale: out_scale,
            });
            if index == 0 {
                primary_logical = logical_size;
            }
        }
        self.damage = OutputDamageTracker::new(size, self.host_scale, Transform::Flipped180);
        primary_logical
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
    let output_count =
        if std::env::var_os("VILLAIN_TEST_THREE_OUTPUTS").is_some_and(|flag| flag == "1") {
            3
        } else if std::env::var_os("VILLAIN_TEST_TWO_OUTPUTS").is_some_and(|flag| flag == "1") {
            2
        } else {
            1
        };
    if output_count > 1 {
        let mut nested_outputs = vec![output.clone()];
        for index in 2..=output_count {
            nested_outputs.push(nested_output(state, &format!("villain-output-{index}")));
        }
        let mut layout = crate::output_layout::OutputLayout::from_outputs(nested_outputs)
            .with_workspace_config(&state.config)?;
        layout.set_mirror(state.config.output.mirror, state.active_workspace);
        state.output_layout = Some(layout);
    }
    let damage = OutputDamageTracker::from_output(&output);
    let mut winit = Winit {
        backend,
        output,
        damage,
        mirror_cache: None,
        offscreen_caches: Vec::new(),
        slots: Vec::new(),
        host_scale: output_scale,
        redraw_requested: false,
    };
    let output_config = state.config.output.clone();
    state.output_size = winit.set_layout(
        output_scale,
        &output_config,
        state.output_layout.as_ref(),
        &mut state.space,
    );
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
                let output_config = state.config.output.clone();
                state.output_size = state.winit.as_mut().unwrap().resize(
                    size,
                    state.config.output_scale,
                    &output_config,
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
                let mut location = state
                    .winit
                    .as_ref()
                    .map(|winit| {
                        winit.host_to_logical(
                            (event.x(), event.y()).into(),
                            state.outputs_mirrored(),
                        )
                    })
                    .unwrap_or_else(|| {
                        (
                            event.x() / state.config.output_scale,
                            event.y() / state.config.output_scale,
                        )
                            .into()
                    });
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
                let location = state
                    .winit
                    .as_ref()
                    .map(|winit| {
                        winit.host_to_logical(
                            (event.x(), event.y()).into(),
                            state.outputs_mirrored(),
                        )
                    })
                    .unwrap_or_else(|| {
                        (
                            event.x() / state.config.output_scale,
                            event.y() / state.config.output_scale,
                        )
                            .into()
                    });
                state.handle_touch_down(event.slot(), location, event.time());
                state.handle_touch_frame();
            }
            WinitEvent::Input(InputEvent::TouchMotion { event }) => {
                state.activity();
                let location = state
                    .winit
                    .as_ref()
                    .map(|winit| {
                        winit.host_to_logical(
                            (event.x(), event.y()).into(),
                            state.outputs_mirrored(),
                        )
                    })
                    .unwrap_or_else(|| {
                        (
                            event.x() / state.config.output_scale,
                            event.y() / state.config.output_scale,
                        )
                            .into()
                    });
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
        let needs_offscreen = winit.needs_offscreen();
        let (renderer, mut framebuffer) = winit.backend.bind()?;
        if state.outputs_mirrored() {
            let host_scale = winit.host_scale;
            let primary_slot = winit.slots.first().copied();
            let scale = state.output_scale_for(&winit.output);
            let primary_origin = state
                .space
                .output_geometry(&winit.output)
                .map(|g| g.loc.to_f64())
                .unwrap_or_default();
            let primary_size = state.output_size;
            let primary_phys = primary_size.to_physical_precise_round(scale);
            let mut lock_presented = false;
            let texture = if state.session_lock.active {
                let elements = state
                    .session_lock
                    .elements(renderer, &winit.output, (0, 0), scale);
                lock_presented = !elements.is_empty();
                crate::appearance::render::render_night_texture(
                    renderer,
                    primary_phys,
                    scale,
                    &elements,
                )?
            } else {
                let now = state.start_time.elapsed();
                let cursor_elements = state.cursor.render_elements(
                    renderer,
                    state.pointer_location - primary_origin,
                    now,
                    scale,
                );
                let primary_elements =
                    crate::overview_render::elements(state, renderer, cursor_elements)?;
                if state.appearance_renderer.retired_pending() {
                    state.request_repaint();
                }
                let primary_elements = state.apply_color_management(
                    renderer,
                    &winit.output,
                    false,
                    primary_size,
                    scale,
                    primary_elements,
                )?;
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
            let primary_transform = primary_slot
                .map(|slot| crate::output_pair::smithay_transform(slot.transform))
                .unwrap_or(Transform::Normal);
            let primary_dest = primary_slot
                .map(|slot| slot.host_logical(host_scale))
                .unwrap_or_else(|| smithay::utils::Rectangle::from_size(primary_size));
            winit.offscreen_caches.clear();
            let primary_buf =
                TextureBuffer::from_texture(renderer, texture.clone(), 1, primary_transform, None);
            winit.mirror_cache = Some(primary_buf);
            let primary_buf = winit.mirror_cache.as_ref().unwrap();
            let mut mirror_elements = vec![TextureRenderElement::from_texture_buffer(
                (f64::from(primary_dest.loc.x), f64::from(primary_dest.loc.y)),
                primary_buf,
                Some(1.0),
                None,
                Some(primary_dest.size),
                smithay::backend::renderer::element::Kind::Unspecified,
            )];
            for slot in winit.slots.iter().skip(1) {
                let target_dest = slot.host_logical(host_scale);
                let fit = crate::output_pair::mirror_fit(primary_size, target_dest);
                let transform = crate::output_pair::smithay_transform(slot.transform);
                let mirror_buf =
                    TextureBuffer::from_texture(renderer, texture.clone(), 1, transform, None);
                winit.offscreen_caches.push(mirror_buf);
                mirror_elements.push(TextureRenderElement::from_texture_buffer(
                    (f64::from(fit.loc.x), f64::from(fit.loc.y)),
                    winit.offscreen_caches.last().unwrap(),
                    Some(1.0),
                    None,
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
                if state.session_lock.active && lock_presented {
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
        if !state.session_lock.active && needs_offscreen && !state.screenshot.selecting() {
            let now = state.start_time.elapsed();
            let outputs: Vec<Output> = state
                .output_layout
                .as_ref()
                .map(|layout| layout.outputs().to_vec())
                .unwrap_or_else(|| vec![winit.output.clone()]);
            winit.offscreen_caches.clear();
            let mut placements = Vec::with_capacity(outputs.len());
            for (index, output) in outputs.iter().enumerate() {
                let Some(slot) = winit.slots.get(index).copied() else {
                    continue;
                };
                let origin = slot.logical.loc.to_f64();
                let cursor_elements = state.cursor.render_elements(
                    renderer,
                    state.pointer_location - origin,
                    now,
                    slot.scale,
                );
                let elements = crate::overview_render::output_elements(
                    state,
                    renderer,
                    output,
                    cursor_elements,
                )?;
                if state.appearance_renderer.retired_pending() {
                    state.request_repaint();
                }
                let elements = state.apply_color_management(
                    renderer,
                    output,
                    false,
                    slot.logical.size,
                    slot.scale,
                    elements,
                )?;
                let elements = state.night_light.apply(
                    index,
                    renderer,
                    slot.logical.size,
                    slot.scale,
                    elements,
                )?;
                let phys = slot.logical.size.to_physical_precise_round(slot.scale);
                let texture = crate::appearance::render::render_night_texture(
                    renderer, phys, slot.scale, &elements,
                )?;
                let sm_transform = crate::output_pair::smithay_transform(slot.transform);
                winit.offscreen_caches.push(TextureBuffer::from_texture(
                    renderer,
                    texture,
                    1,
                    sm_transform,
                    None,
                ));
                let dest = slot.host_logical(winit.host_scale);
                placements.push(dest);
            }
            let composite: Vec<_> = winit
                .offscreen_caches
                .iter()
                .zip(placements)
                .map(|(buffer, dest)| {
                    TextureRenderElement::from_texture_buffer(
                        (f64::from(dest.loc.x), f64::from(dest.loc.y)),
                        buffer,
                        Some(1.0),
                        None,
                        Some(dest.size),
                        smithay::backend::renderer::element::Kind::Unspecified,
                    )
                })
                .collect();
            let result = winit.damage.render_output(
                renderer,
                &mut framebuffer,
                0,
                &composite,
                [0.0, 0.0, 0.0, 1.0],
            )?;
            let damage = result.damage.cloned();
            drop(framebuffer);
            if let Some(damage) = damage {
                winit.backend.submit(Some(&damage))?;
            }
            for output in &outputs {
                state.schedule_frame_callbacks(output);
            }
            let delay = state.cursor.next_animation_delay(now);
            state.schedule_cursor_frame(delay);
            return Ok(());
        }
        if state.session_lock.active {
            let scale = state.config.output_scale;
            let mut elements = Vec::new();
            let mut presented_outputs = Vec::new();
            for output in state.space.outputs() {
                if let Some(rect) = state.space.output_geometry(output) {
                    let loc = rect.to_physical_precise_round(scale).loc;
                    let output_elements =
                        state
                            .session_lock
                            .elements(renderer, output, (loc.x, loc.y), scale);
                    if !output_elements.is_empty() {
                        presented_outputs.push(output.clone());
                    }
                    elements.extend(output_elements);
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
                for output in &presented_outputs {
                    state.session_lock.presented(output);
                }
                if !presented_outputs.is_empty() {
                    state.ipc_server.poll_lock_waiters();
                }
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
            let secondary_outputs: Vec<_> = outputs.outputs().iter().skip(1).cloned().collect();
            for secondary in &secondary_outputs {
                elements.extend(crate::overview_render::output_scene_elements(
                    state,
                    renderer,
                    secondary,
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
        let elements = state.apply_color_management(
            renderer,
            &winit.output,
            false,
            host_size,
            state.config.output_scale,
            elements,
        )?;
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
