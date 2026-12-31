//! Output-wide color temperature, shared by nested and DRM outputs.
use crate::{appearance::render::EffectError, overview_render::OverviewRenderElement};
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
    utils::{Logical, Physical, Rectangle, Scale, Size, Transform},
};

const MAX_PIXELS: i64 = 36 * 1024 * 1024;

type Key = (
    smithay::backend::renderer::element::Id,
    smithay::backend::renderer::utils::CommitCounter,
    Rectangle<i32, Physical>,
    u32,
);

/// Persistent per-output offscreen target so animated frames never allocate and
/// free a full-resolution GEM buffer every frame (especially costly when Mesa
/// Iris runs with `bo_reuse=0`).
struct NightSlot {
    texture: GlesTexture,
    pixels: Size<i32, Physical>,
    output_scale: f64,
    tracker: OutputDamageTracker,
    damage_valid: bool,
    buffer: Option<TextureBuffer<GlesTexture>>,
    keys: Vec<Key>,
    temperature: u16,
    size: Size<i32, Logical>,
}

#[derive(Default)]
pub struct NightLight {
    pub temperature: Option<u16>,
    program: Option<GlesTexProgram>,
    // One reusable offscreen target and frame cache per rendered output.
    cache: Vec<Option<NightSlot>>,
}

impl NightLight {
    pub fn set(&mut self, temperature: Option<u16>) -> Result<(), &'static str> {
        if temperature.is_some_and(|v| !(2500..=6500).contains(&v)) {
            return Err("Night Light temperature must be 2500–6500 K");
        }
        self.temperature = temperature;
        if temperature.is_none() {
            // Release offscreen targets immediately when Night Light is turned off.
            self.cache.clear();
        }
        Ok(())
    }

    /// `slot` selects the output's reusable offscreen target.
    pub fn apply(
        &mut self,
        slot: usize,
        renderer: &mut GlesRenderer,
        size: Size<i32, Logical>,
        output_scale: f64,
        elements: Vec<OverviewRenderElement>,
    ) -> Result<Vec<OverviewRenderElement>, EffectError> {
        let Some(temperature) = self.temperature else {
            return Ok(elements);
        };
        let pixels: Size<i32, Physical> = size.to_physical_precise_round(output_scale);
        if pixels.w <= 0 || pixels.h <= 0 || i64::from(pixels.w) * i64::from(pixels.h) > MAX_PIXELS
        {
            return Err(EffectError::TargetTooLarge);
        }
        let keys: Vec<_> = elements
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

        if self.cache.len() <= slot {
            self.cache.resize_with(slot + 1, || None);
        }
        let slot_entry = &mut self.cache[slot];
        let target_matches = slot_entry.as_ref().is_some_and(|entry| {
            entry.pixels == pixels && entry.output_scale.to_bits() == output_scale.to_bits()
        });
        if !target_matches {
            // Drop any previous target before allocating the replacement.
            *slot_entry = None;
            let texture = Offscreen::<GlesTexture>::create_buffer(
                renderer,
                Fourcc::Abgr8888,
                (pixels.w, pixels.h).into(),
            )
            .map_err(EffectError::Renderer)?;
            *slot_entry = Some(NightSlot {
                texture,
                pixels,
                output_scale,
                tracker: OutputDamageTracker::new(pixels, output_scale, Transform::Normal),
                damage_valid: false,
                buffer: None,
                keys: Vec::new(),
                temperature,
                size,
            });
        }

        let entry = slot_entry.as_mut().unwrap();
        let scene_hit = entry.damage_valid && entry.keys == keys && entry.size == size;
        if !scene_hit {
            let age = usize::from(entry.damage_valid);
            // Invalidate before rendering so a failed frame cannot leave stale
            // pixels marked valid for the next frame's partial damage.
            entry.damage_valid = false;
            entry.buffer = None;
            {
                let mut framebuffer = renderer
                    .bind(&mut entry.texture)
                    .map_err(EffectError::Renderer)?;
                // No CPU wait: later sampling of this texture runs on the same
                // GLES context, so GPU ordering holds without blocking input.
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
            entry.temperature = temperature;
            entry.buffer = Some(TextureBuffer::from_texture(
                renderer,
                entry.texture.clone(),
                1,
                Transform::Normal,
                None,
            ));
        } else if entry.temperature != temperature || entry.buffer.is_none() {
            // Temperature changed without scene damage: keep the rendered target
            // and only replace the TextureBuffer handle so output damage repaints.
            entry.temperature = temperature;
            entry.buffer = Some(TextureBuffer::from_texture(
                renderer,
                entry.texture.clone(),
                1,
                Transform::Normal,
                None,
            ));
        }

        if self.program.is_none() {
            self.program = Some(
                renderer
                    .compile_custom_texture_shader(
                        include_str!("night_light.glsl"),
                        &[UniformName::new("gains", UniformType::_3f)],
                    )
                    .map_err(EffectError::Renderer)?,
            );
            crate::render::release_shader_compiler(renderer);
        }
        let buffer = entry.buffer.as_ref().unwrap();
        // The cached frame is output-resolution; sample all of it 1:1.
        let inner = TextureRenderElement::from_texture_buffer(
            (0.0, 0.0),
            buffer,
            Some(1.0),
            Some(Rectangle::from_size(
                (f64::from(pixels.w), f64::from(pixels.h)).into(),
            )),
            Some(size),
            Kind::Unspecified,
        );
        let [r, g, b] = gains(temperature);
        let element = TextureShaderElement::new(
            inner,
            self.program.as_ref().unwrap().clone(),
            vec![Uniform::new("gains", (r, g, b))],
        );
        Ok(vec![OverviewRenderElement::Night(element)])
    }
}
pub fn gains(k: u16) -> [f32; 3] {
    fn raw(k: f32) -> [f32; 3] {
        let t = k / 100.0;
        [
            1.0,
            ((99.4708 * t.ln() - 161.11957) / 255.0).clamp(0.0, 1.0),
            if t <= 19.0 {
                0.0
            } else {
                ((138.51773 * (t - 10.0).ln() - 305.0448) / 255.0).clamp(0.0, 1.0)
            },
        ]
    }
    let base = raw(6500.0);
    let c = raw(f32::from(k.clamp(2500, 6500)));
    [1.0, (c[1] / base[1]).min(1.0), (c[2] / base[2]).min(1.0)]
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::render::EffectElement;
    use smithay::backend::{
        egl::{EGLContext, EGLDisplay, native::EGLSurfacelessDisplay},
        renderer::{
            ExportMem, Texture, element::solid::SolidColorRenderElement, utils::CommitCounter,
        },
    };

    fn sample_rgba(
        renderer: &mut GlesRenderer,
        texture: &mut GlesTexture,
        x: usize,
        y: usize,
    ) -> [u8; 4] {
        let size = texture.size();
        let fb = renderer.bind(texture).unwrap();
        let mapping = renderer
            .copy_framebuffer(&fb, Rectangle::from_size(size), Fourcc::Abgr8888)
            .unwrap();
        let data = renderer.map_texture(&mapping).unwrap();
        let idx = (y * size.w as usize + x) * 4;
        data[idx..idx + 4].try_into().unwrap()
    }

    fn assert_close(actual: [u8; 4], expected: [f32; 3]) {
        for (c, &channel) in expected.iter().enumerate() {
            let want = (channel * 255.0).round() as i32;
            let got = i32::from(actual[c]);
            assert!(
                (got - want).abs() <= 2,
                "channel {c}: got {got}, want {want} (actual={actual:?}, expected={expected:?})"
            );
        }
        assert_eq!(actual[3], 255);
    }

    #[test]
    fn neutral_and_warm_are_bounded() {
        assert_eq!(gains(6500), [1.0; 3]);
        let warm = gains(2500);
        assert!(warm[0] > warm[1] && warm[1] > warm[2]);
        for k in 2500..=6500 {
            assert!(
                gains(k)
                    .iter()
                    .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
            )
        }
        assert!(NightLight::default().set(Some(0)).is_err());
    }

    #[test]
    fn disabling_releases_cached_targets() {
        let mut night = NightLight::default();
        assert!(night.set(Some(4500)).is_ok());
        assert!(night.set(None).is_ok());
        assert!(night.cache.iter().all(Option::is_none));
    }

    #[test]
    #[ignore = "requires EGL_MESA_platform_surfaceless and a GLES renderer"]
    fn gpu_reuses_target_tracks_partial_damage_and_retints_without_realloc() {
        let display = unsafe { EGLDisplay::new(EGLSurfacelessDisplay).unwrap() };
        let context = EGLContext::new(&display).unwrap();
        let mut renderer = unsafe { GlesRenderer::new(context).unwrap() };

        let mut night = NightLight::default();
        night.set(Some(4500)).unwrap();

        let size: Size<i32, Logical> = (64, 64).into();
        let phys: Size<i32, Physical> = (64, 64).into();
        let left_id = smithay::backend::renderer::element::Id::new();
        let right_id = smithay::backend::renderer::element::Id::new();
        let left_el = || {
            OverviewRenderElement::Scene(EffectElement::Solid(SolidColorRenderElement::new(
                left_id.clone(),
                Rectangle::new((0, 0).into(), (32, 64).into()),
                CommitCounter::default(),
                [1.0, 1.0, 1.0, 1.0],
                Kind::Unspecified,
            )))
        };
        let right_el = |color: [f32; 4], commit: CommitCounter| {
            OverviewRenderElement::Scene(EffectElement::Solid(SolidColorRenderElement::new(
                right_id.clone(),
                Rectangle::new((32, 0).into(), (32, 64).into()),
                commit,
                color,
                Kind::Unspecified,
            )))
        };
        let mut c = CommitCounter::default();

        // Frame 1: initial full render.
        let out1 = night
            .apply(
                0,
                &mut renderer,
                size,
                1.0,
                vec![right_el([1.0, 1.0, 1.0, 1.0], c), left_el()],
            )
            .unwrap();
        let tex_id_1 = night.cache[0].as_ref().unwrap().texture.tex_id();
        let id_1 = out1[0].id().clone();
        let mut frame1 =
            crate::appearance::render::render_night_texture(&mut renderer, phys, 1.0, &out1)
                .unwrap();
        let g4500 = gains(4500);
        assert_close(sample_rgba(&mut renderer, &mut frame1, 4, 4), g4500);
        assert_close(sample_rgba(&mut renderer, &mut frame1, 48, 32), g4500);

        // Frame 2: partial update on right half must reuse the same GL texture.
        c.increment();
        let out2 = night
            .apply(
                0,
                &mut renderer,
                size,
                1.0,
                vec![right_el([0.0, 0.0, 1.0, 1.0], c), left_el()],
            )
            .unwrap();
        let tex_id_2 = night.cache[0].as_ref().unwrap().texture.tex_id();
        assert_eq!(
            tex_id_2, tex_id_1,
            "Night Light must reuse offscreen texture across frames"
        );
        assert_ne!(
            out2[0].id(),
            &id_1,
            "updated frame must emit a new TextureBuffer id"
        );
        let mut frame2 =
            crate::appearance::render::render_night_texture(&mut renderer, phys, 1.0, &out2)
                .unwrap();
        assert_close(sample_rgba(&mut renderer, &mut frame2, 4, 4), g4500);
        assert_close(
            sample_rgba(&mut renderer, &mut frame2, 48, 32),
            [0.0, 0.0, g4500[2]],
        );

        // Frame 3: removing right element must clear uncovered region via damage age=1.
        let out3 = night
            .apply(0, &mut renderer, size, 1.0, vec![left_el()])
            .unwrap();
        assert_eq!(night.cache[0].as_ref().unwrap().texture.tex_id(), tex_id_1);
        let mut frame3 =
            crate::appearance::render::render_night_texture(&mut renderer, phys, 1.0, &out3)
                .unwrap();
        assert_close(sample_rgba(&mut renderer, &mut frame3, 4, 4), g4500);
        assert_close(
            sample_rgba(&mut renderer, &mut frame3, 48, 32),
            [0.0, 0.0, 0.0],
        );

        // Frame 4: temperature change without scene change reuses texture and retints.
        let id_3 = out3[0].id().clone();
        night.set(Some(2500)).unwrap();
        let out4 = night
            .apply(0, &mut renderer, size, 1.0, vec![left_el()])
            .unwrap();
        assert_eq!(night.cache[0].as_ref().unwrap().texture.tex_id(), tex_id_1);
        assert_ne!(
            out4[0].id(),
            &id_3,
            "retint must emit a new TextureBuffer id"
        );
        let mut frame4 =
            crate::appearance::render::render_night_texture(&mut renderer, phys, 1.0, &out4)
                .unwrap();
        assert_close(sample_rgba(&mut renderer, &mut frame4, 4, 4), gains(2500));

        // Frame 5: resize replaces the target cleanly.
        let small: Size<i32, Logical> = (32, 32).into();
        let small_phys: Size<i32, Physical> = (32, 32).into();
        let out5 = night
            .apply(0, &mut renderer, small, 1.0, vec![left_el()])
            .unwrap();
        assert_eq!(night.cache[0].as_ref().unwrap().pixels, small_phys);
        let mut frame5 =
            crate::appearance::render::render_night_texture(&mut renderer, small_phys, 1.0, &out5)
                .unwrap();
        assert_close(sample_rgba(&mut renderer, &mut frame5, 4, 4), gains(2500));

        // Frame 6: third output (slot 2) grows dynamically without panicking.
        let out6 = night
            .apply(2, &mut renderer, small, 1.0, vec![left_el()])
            .unwrap();
        assert_eq!(night.cache.len(), 3);
        let mut frame6 =
            crate::appearance::render::render_night_texture(&mut renderer, small_phys, 1.0, &out6)
                .unwrap();
        assert_close(sample_rgba(&mut renderer, &mut frame6, 4, 4), gains(2500));

        // Disabling drops all cached targets immediately.
        night.set(None).unwrap();
        assert!(night.cache.is_empty());
    }
}
