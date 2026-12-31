//! GLES linear/FP16 color-management and tone-mapping render pass.
//!
//! Uses an FP16 (`Abgr16161616f`) intermediate render target when supported by
//! the GLES driver, falling back cleanly to `Abgr8888` when unavailable. When an
//! output is SDR sRGB and no visible surface declares a non-sRGB description,
//! the pipeline returns the original elements untouched (zero overhead).

use std::{collections::HashMap, sync::Arc};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, Offscreen,
            damage::OutputDamageTracker,
            element::{
                Element, Kind,
                texture::{TextureBuffer, TextureRenderElement},
            },
            gles::{
                GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName, UniformType,
                element::TextureShaderElement,
            },
        },
    },
    output::Output,
    utils::{Logical, Physical, Rectangle, Scale, Size, Transform},
};

use crate::{
    appearance::render::EffectError,
    color_management::{
        ColorDescription, gamut_matrix_col_major, resolve_color_management_enabled,
        surface_color_description,
    },
    overview_render::OverviewRenderElement,
    state::Villain,
};

const MAX_PIXELS: i64 = 36 * 1024 * 1024;

type Key = (
    smithay::backend::renderer::element::Id,
    smithay::backend::renderer::utils::CommitCounter,
    Rectangle<i32, Physical>,
    u32,
);

/// Persistent per-output intermediate target so HDR / wide-gamut frames reuse
/// one texture with partial damage tracking instead of allocating a new FP16
/// buffer every frame (16-66 MiB/frame at 1080p-4K).
struct ColorSlot {
    texture: GlesTexture,
    pixels: Size<i32, Physical>,
    output_scale: f64,
    tracker: OutputDamageTracker,
    damage_valid: bool,
    buffer: Option<TextureBuffer<GlesTexture>>,
    keys: Vec<Key>,
    size: Size<i32, Logical>,
}

#[derive(Default)]
pub(crate) struct ColorPipeline {
    program: Option<GlesTexProgram>,
    fp16_supported: Option<bool>,
    slots: HashMap<String, ColorSlot>,
}

impl ColorPipeline {
    fn ensure_program(
        &mut self,
        renderer: &mut GlesRenderer,
    ) -> Result<&GlesTexProgram, EffectError> {
        if self.program.is_none() {
            let compiled = renderer
                .compile_custom_texture_shader(
                    include_str!("color_manage.glsl"),
                    &[
                        UniformName::new("src_tf", UniformType::_1i),
                        UniformName::new("dst_tf", UniformType::_1i),
                        UniformName::new("src_power", UniformType::_1f),
                        UniformName::new("dst_power", UniformType::_1f),
                        UniformName::new("color_matrix", UniformType::Matrix3x3),
                        UniformName::new("src_ref_nits", UniformType::_1f),
                        UniformName::new("src_max_nits", UniformType::_1f),
                        UniformName::new("dst_ref_nits", UniformType::_1f),
                        UniformName::new("dst_max_nits", UniformType::_1f),
                    ],
                )
                .map_err(EffectError::Renderer)?;
            crate::render::release_shader_compiler(renderer);
            self.program = Some(compiled);
        }
        Ok(self.program.as_ref().unwrap())
    }

    fn create_intermediate(
        &mut self,
        renderer: &mut GlesRenderer,
        size: Size<i32, Physical>,
    ) -> Result<GlesTexture, EffectError> {
        if self.fp16_supported != Some(false) {
            match Offscreen::<GlesTexture>::create_buffer(
                renderer,
                Fourcc::Abgr16161616f,
                (size.w, size.h).into(),
            ) {
                Ok(tex) => {
                    if self.fp16_supported.is_none() {
                        tracing::info!(
                            "color management pipeline using FP16 (RGBA16F) intermediate target"
                        );
                        self.fp16_supported = Some(true);
                    }
                    return Ok(tex);
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "FP16 intermediate target unavailable; falling back to 8-bit color management pass"
                    );
                    self.fp16_supported = Some(false);
                }
            }
        }
        Offscreen::<GlesTexture>::create_buffer(renderer, Fourcc::Abgr8888, (size.w, size.h).into())
            .map_err(EffectError::Renderer)
    }

    /// Transform `elements` into `output_desc` through a persistent per-output
    /// FP16/linear intermediate buffer when the output is HDR or the active
    /// workspace carries a non-sRGB surface description.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply(
        &mut self,
        output_name: &str,
        renderer: &mut GlesRenderer,
        output_desc: &ColorDescription,
        source_desc: Option<&ColorDescription>,
        size: Size<i32, Logical>,
        output_scale: f64,
        elements: Vec<OverviewRenderElement>,
    ) -> Result<Vec<OverviewRenderElement>, EffectError> {
        let needs_transform = output_desc.is_hdr()
            || source_desc.is_some_and(|src| {
                src.primaries != output_desc.primaries
                    || src.transfer != output_desc.transfer
                    || (src.luminances.reference - output_desc.luminances.reference).abs() > 1.0
                    || src.luminances.max > output_desc.luminances.max * 1.02
            });
        if !needs_transform {
            // Release intermediate VRAM immediately once color transform is unused.
            self.slots.remove(output_name);
            return Ok(elements);
        }
        let pixels: Size<i32, Physical> = size.to_physical_precise_round(output_scale);
        if pixels.w <= 0 || pixels.h <= 0 || i64::from(pixels.w) * i64::from(pixels.h) > MAX_PIXELS
        {
            return Err(EffectError::TargetTooLarge);
        }
        let keys: Vec<Key> = elements
            .iter()
            .map(|e| {
                (
                    e.id().clone(),
                    e.current_commit(),
                    e.geometry(Scale::from(output_scale)),
                    e.alpha().to_bits(),
                )
            })
            .collect();
        let target_matches = self.slots.get(output_name).is_some_and(|entry| {
            entry.pixels == pixels && entry.output_scale.to_bits() == output_scale.to_bits()
        });
        if !target_matches {
            self.slots.remove(output_name);
            let texture = self.create_intermediate(renderer, pixels)?;
            self.slots.insert(
                output_name.to_owned(),
                ColorSlot {
                    texture,
                    pixels,
                    output_scale,
                    tracker: OutputDamageTracker::new(pixels, output_scale, Transform::Normal),
                    damage_valid: false,
                    buffer: None,
                    keys: Vec::new(),
                    size,
                },
            );
        }
        let entry = self
            .slots
            .get_mut(output_name)
            .expect("color slot initialized above");
        let scene_hit = entry.damage_valid && entry.keys == keys && entry.size == size;
        if !scene_hit || entry.buffer.is_none() {
            let age = usize::from(entry.damage_valid);
            // Invalidate before rendering so a failed frame cannot leave stale pixels valid.
            entry.damage_valid = false;
            entry.buffer = None;
            {
                let mut framebuffer = renderer
                    .bind(&mut entry.texture)
                    .map_err(EffectError::Renderer)?;
                entry
                    .tracker
                    .render_output(
                        renderer,
                        &mut framebuffer,
                        age,
                        &elements,
                        [0.0, 0.0, 0.0, 1.0],
                    )
                    .map_err(EffectError::Damage)?;
            }
            entry.damage_valid = true;
            entry.keys = keys;
            entry.size = size;
            entry.buffer = Some(TextureBuffer::from_texture(
                renderer,
                entry.texture.clone(),
                1,
                Transform::Normal,
                None,
            ));
        }
        // Clone the reusable buffer handle before ensuring the shader program (borrow split).
        let buffer = entry.buffer.clone().expect("color buffer initialized");
        let program = self.ensure_program(renderer)?.clone();
        // Untagged desktop surfaces are SDR sRGB; anchor their white at the
        // output's configured SDR reference luminance when driving an HDR display.
        let srgb_fallback = ColorDescription::srgb(1);
        let src = source_desc.unwrap_or(&srgb_fallback);
        let src_ref_nits = if source_desc.is_some() {
            src.luminances.reference
        } else {
            output_desc.luminances.reference
        };
        let src_max_nits = if source_desc.is_some() {
            src.luminances.max
        } else {
            output_desc.luminances.reference
        };
        let matrix = gamut_matrix_col_major(src.primaries, output_desc.primaries);
        let inner = TextureRenderElement::from_texture_buffer(
            (0.0, 0.0),
            &buffer,
            Some(1.0),
            Some(Rectangle::from_size(
                (f64::from(pixels.w), f64::from(pixels.h)).into(),
            )),
            Some(size),
            Kind::Unspecified,
        );
        let element = TextureShaderElement::new(
            inner,
            program,
            vec![
                Uniform::new("src_tf", src.transfer.shader_id()),
                Uniform::new("dst_tf", output_desc.transfer.shader_id()),
                Uniform::new("src_power", src.transfer.power_exponent()),
                Uniform::new("dst_power", output_desc.transfer.power_exponent()),
                Uniform::new(
                    "color_matrix",
                    smithay::backend::renderer::gles::UniformValue::Matrix3x3 {
                        matrices: vec![matrix],
                        transpose: false,
                    },
                ),
                Uniform::new("src_ref_nits", src_ref_nits as f32),
                Uniform::new("src_max_nits", src_max_nits as f32),
                Uniform::new("dst_ref_nits", output_desc.luminances.reference as f32),
                Uniform::new("dst_max_nits", output_desc.luminances.max as f32),
            ],
        );
        Ok(vec![OverviewRenderElement::Night(element)])
    }
}

impl Villain {
    /// Returns the active non-default source `ColorDescription` for the primary
    /// visible surface on `output`, if any.
    pub(crate) fn active_source_color_description(
        &self,
        output: &Output,
    ) -> Option<Arc<ColorDescription>> {
        if self.session_lock.active {
            return None;
        }
        let workspace = self.workspace_on_output(output);
        if let Some(fullscreen) = self.fullscreen_window_on_output(output)
            && let Some(surface) = fullscreen.toplevel().map(|t| t.wl_surface().clone())
            && let Some(desc) = surface_color_description(&surface)
            && !desc.is_default_srgb()
        {
            return Some(desc);
        }
        self.workspace_visible_windows(workspace)
            .into_iter()
            .find_map(|window| {
                let surface = window.toplevel()?.wl_surface().clone();
                let desc = surface_color_description(&surface)?;
                (!desc.is_default_srgb()).then_some(desc)
            })
    }

    /// Run Villain's color-management shader pass when enabled for `output`.
    ///
    /// Callers pass `hdr_active` explicitly because `Tty::render` temporarily
    /// takes `state.tty` out of `Villain` during frame submission.
    pub(crate) fn apply_color_management(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
        hdr_active: bool,
        size: Size<i32, Logical>,
        scale: f64,
        elements: Vec<OverviewRenderElement>,
    ) -> Result<Vec<OverviewRenderElement>, EffectError> {
        let output_name = output.name();
        if !resolve_color_management_enabled(&self.config.output.display, &output_name) {
            self.color_pipeline.slots.remove(&output_name);
            return Ok(elements);
        }
        let output_desc = self.output_color_description_for_hdr(output, hdr_active);
        let source_desc = self.active_source_color_description(output);
        self.color_pipeline.apply(
            &output_name,
            renderer,
            &output_desc,
            source_desc.as_deref(),
            size,
            scale,
            elements,
        )
    }
}
