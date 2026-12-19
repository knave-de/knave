use super::*;
use smithay::backend::{
    egl::{EGLContext, EGLDisplay, native::EGLSurfacelessDisplay},
    renderer::ExportMem,
};

fn pixels(renderer: &mut GlesRenderer, texture: &mut GlesTexture) -> Vec<u8> {
    let size = texture.size();
    let framebuffer = renderer.bind(texture).unwrap();
    let mapping = renderer
        .copy_framebuffer(&framebuffer, Rectangle::from_size(size), Fourcc::Abgr8888)
        .unwrap();
    renderer.map_texture(&mapping).unwrap().to_vec()
}
fn sample(pixels: &[u8], x: usize, y: usize, width: usize) -> [u8; 4] {
    pixels[(y * width + x) * 4..(y * width + x + 1) * 4]
        .try_into()
        .unwrap()
}
#[test]
fn adjacent_radii_fit_small_windows_proportionally() {
    let r = normalized_radii(
        Corners {
            top_left: 80,
            top_right: 40,
            bottom_right: 10,
            bottom_left: 20,
        },
        (60, 50).into(),
    );
    assert_eq!(r, [40.0, 20.0, 5.0, 10.0]);
}

#[test]
fn focused_outline_adds_one_pixel_offset_and_two_pixel_edge() {
    let body = Rectangle::new((10, 20).into(), (80, 40).into());
    let (outline, radii, widths) = focus_outline_geometry(body, [3.0; 4]);
    assert_eq!(outline, Rectangle::new((7, 17).into(), (86, 46).into()));
    assert_eq!(radii, [6.0; 4]);
    assert_eq!(
        widths,
        Edges {
            top: 2,
            right: 2,
            bottom: 2,
            left: 2,
        }
    );
}

#[test]
fn focused_outline_precedes_lower_stacking_elements() {
    let mut window_elements = vec!["window chrome"];
    append_outline_before_lower(&mut window_elements, Some("focus outline"), ["wallpaper"]);
    assert_eq!(
        window_elements,
        ["window chrome", "focus outline", "wallpaper"]
    );
}

#[test]
#[ignore = "requires EGL_MESA_platform_surfaceless and a GLES renderer"]
fn gpu_pixels_prove_borders_rounding_opacity_directional_shadows_and_blur() {
    // Surfaceless EGL owns this display and context for the duration of the test.
    let display = unsafe { EGLDisplay::new(EGLSurfacelessDisplay).unwrap() };
    let context = EGLContext::new(&display).unwrap();
    let mut renderer = unsafe { GlesRenderer::new(context).unwrap() };
    let mut effects = EffectsRenderer::default();
    effects.ensure_programs(&mut renderer).unwrap();
    let (shape_program, texture_program) = effects.programs.as_ref().unwrap();
    let rect = Rectangle::from_size((64, 64).into());
    let colors = knave_config::appearance::EdgeColors {
        top: "#ff0000ff".into(),
        right: "#00ff00ff".into(),
        bottom: "#0000ffff".into(),
        left: "#ffff00ff".into(),
    };
    let border_element = border(
        shape_program,
        rect,
        Edges {
            top: 4,
            right: 6,
            bottom: 8,
            left: 10,
        },
        [12.0, 4.0, 16.0, 0.0],
        &colors,
    );
    let mut texture =
        render_texture(&mut renderer, rect.size, &[border_element], [0.0; 4]).unwrap();
    let data = pixels(&mut renderer, &mut texture);
    assert_eq!(
        sample(&data, 32, 32, 64),
        [0, 0, 0, 0],
        "border must not cover client content"
    );
    // Smithay exports the offscreen pixels in logical top-to-bottom order.
    assert_eq!(sample(&data, 32, 1, 64), [255, 0, 0, 255]);
    assert_eq!(sample(&data, 62, 32, 64), [0, 255, 0, 255]);
    assert_eq!(sample(&data, 32, 62, 64), [0, 0, 255, 255]);
    assert_eq!(sample(&data, 1, 32, 64), [255, 255, 0, 255]);
    assert_eq!(
        sample(&data, 0, 0, 64)[3],
        0,
        "rounded corner must be clear"
    );
    let client = Rectangle::new((20, 40).into(), (24, 20).into());
    let titlebar = Rectangle::new((20, 6).into(), (24, 34).into());
    let frame = crate::appearance::outer_rect(
        client,
        Some(titlebar),
        Edges {
            top: 2,
            right: 2,
            bottom: 2,
            left: 2,
        },
    );
    assert_eq!(frame, Rectangle::new((18, 4).into(), (28, 58).into()));
    let frame_border = border(
        shape_program,
        frame,
        Edges {
            top: 2,
            right: 2,
            bottom: 2,
            left: 2,
        },
        [0.0; 4],
        &colors,
    );
    let mut texture =
        render_texture(&mut renderer, (64, 64).into(), &[frame_border], [0.0; 4]).unwrap();
    let data = pixels(&mut renderer, &mut texture);
    assert_eq!(
        sample(&data, 32, 4, 64),
        [255, 0, 0, 255],
        "the top border must surround the titlebar instead of crossing its lower edge"
    );
    assert_eq!(sample(&data, 32, 7, 64)[3], 0);
    let bar_buffer = smithay::backend::renderer::element::solid::SolidColorBuffer::new(
        (200, 34),
        [1.0, 0.0, 0.0, 1.0],
    );
    let bar_source =
        SolidColorRenderElement::from_buffer(&bar_buffer, (0, 0), 1.0, 1.0, Kind::Unspecified);
    let client_buffer = smithay::backend::renderer::element::solid::SolidColorBuffer::new(
        (200, 66),
        [0.0, 1.0, 0.0, 1.0],
    );
    let client_source =
        SolidColorRenderElement::from_buffer(&client_buffer, (0, 0), 1.0, 1.0, Kind::Unspecified);
    let bar_texture =
        render_texture(&mut renderer, (200, 34).into(), &[bar_source], [0.0; 4]).unwrap();
    let client_texture =
        render_texture(&mut renderer, (200, 66).into(), &[client_source], [0.0; 4]).unwrap();
    let frame_radii = [50.0; 4];
    let bar = filtered_with_mask(
        &renderer,
        bar_texture,
        texture_program,
        (0, 0).into(),
        frame_radii,
        1.0,
        (0.0, 0.0),
        0.0,
        [0.0, 0.0, 200.0, 100.0],
    );
    let client = filtered_with_mask(
        &renderer,
        client_texture,
        texture_program,
        (0, 34).into(),
        frame_radii,
        1.0,
        (0.0, 0.0),
        0.0,
        [0.0, -34.0, 200.0, 100.0],
    );
    let mut texture =
        render_texture(&mut renderer, (200, 100).into(), &[bar, client], [0.0; 4]).unwrap();
    let data = pixels(&mut renderer, &mut texture);
    assert_eq!(
        sample(&data, 0, 34, 200)[3],
        0,
        "rounded input/render contour continues below titlebar"
    );
    assert!(
        sample(&data, 4, 34, 200)[1] > 200,
        "client pixels remain visible just inside the curved seam"
    );
    let source =
        render_texture::<EffectElement>(&mut renderer, rect.size, &[], [1.0, 0.0, 0.0, 1.0])
            .unwrap();
    let rounded = filtered(
        &renderer,
        source,
        texture_program,
        (0, 0).into(),
        [16.0, 0.0, 0.0, 0.0],
        0.5,
        (0.0, 0.0),
        0.0,
    );
    let mut texture = render_texture(&mut renderer, rect.size, &[rounded], [0.0; 4]).unwrap();
    let data = pixels(&mut renderer, &mut texture);
    assert!((127..=129).contains(&sample(&data, 32, 32, 64)[3]));
    assert_eq!(sample(&data, 0, 0, 64)[3], 0);
    assert!((127..=129).contains(&sample(&data, 63, 0, 64)[3]));
    let shadow = knave_config::appearance::Shadow {
        enabled: true,
        color: "#ff0000ff".into(),
        blur_radius: 4,
        ..Default::default()
    };
    let body = Rectangle::new((16, 16).into(), (32, 32).into());
    let shadow = shadow_element(shape_program, body, [0.0; 4], 1, &shadow);
    let mut texture = render_texture(&mut renderer, rect.size, &[shadow], [0.0; 4]).unwrap();
    let data = pixels(&mut renderer, &mut texture);
    assert!(
        sample(&data, 49, 32, 64)[3] > 100,
        "right shadow must be visible"
    );
    assert_eq!(
        sample(&data, 14, 32, 64)[3],
        0,
        "right shadow cannot paint left edge"
    );
    assert_eq!(
        sample(&data, 32, 32, 64)[3],
        0,
        "shadow cannot cover client content"
    );
    let solid = smithay::backend::renderer::element::solid::SolidColorBuffer::new(
        (32, 64),
        [1.0, 1.0, 1.0, 1.0],
    );
    let element = smithay::backend::renderer::element::solid::SolidColorRenderElement::from_buffer(
        &solid,
        (0, 0),
        1.0,
        1.0,
        Kind::Unspecified,
    );
    let source =
        render_texture(&mut renderer, rect.size, &[element], [0.0, 0.0, 0.0, 1.0]).unwrap();
    let blurred = filtered(
        &renderer,
        source,
        texture_program,
        (0, 0).into(),
        [0.0; 4],
        1.0,
        (1.0, 0.0),
        12.0,
    );
    let mut texture = render_texture(&mut renderer, rect.size, &[blurred], [0.0; 4]).unwrap();
    let data = pixels(&mut renderer, &mut texture);
    let near_edge = sample(&data, 34, 32, 64)[0];
    assert!(
        near_edge > 0 && near_edge < 255,
        "blur must mix actual backdrop pixels: {near_edge}"
    );
    assert_eq!(
        sample(&data, 60, 32, 64)[0],
        0,
        "blur must not spread without bound"
    );
}

#[test]
fn overview_wallpaper_selection_keeps_capture_and_other_shell_layers_excluded() {
    for layer in [Layer::Background, Layer::Bottom, Layer::Top, Layer::Overlay] {
        for namespace in [
            "knave-shell-wallpaper",
            "knave-shell-bar",
            "knave-shell-overview",
            "other",
        ] {
            assert!(!SceneLayers::None.includes(layer, namespace));
            assert!(SceneLayers::All.includes(layer, namespace));
            assert_eq!(
                SceneLayers::Wallpaper.includes(layer, namespace),
                layer == Layer::Background && namespace == "knave-shell-wallpaper"
            );
        }
    }
}

#[test]
fn overview_cover_fills_a_wide_card_instead_of_letterboxing() {
    use smithay::backend::renderer::element::{
        solid::SolidColorRenderElement,
        utils::{ConstrainAlign, ConstrainScaleBehavior, constrain_render_elements},
    };
    let source = Rectangle::from_size((1280, 800).into());
    let card = Rectangle::from_size((1036, 580).into());
    let element = SolidColorRenderElement::new(
        Id::new(),
        source,
        CommitCounter::default(),
        [1.0; 4],
        Kind::Unspecified,
    );
    let scaled: Vec<_> = constrain_render_elements(
        vec![element],
        (0, 0),
        card,
        source,
        ConstrainScaleBehavior::Zoom,
        ConstrainAlign::CENTER,
        Scale::from(1.0),
    )
    .collect();
    assert_eq!(scaled.len(), 1);
    assert_eq!(scaled[0].geometry(Scale::from(1.0)), card);
}

#[test]
fn window_crops_follow_fractional_output_scale() {
    let logical: Geometry = Rectangle::from_size((853, 480).into());
    for (output_scale, expected) in [(1.25, (1066, 600)), (1.5, (1280, 720))] {
        assert_eq!(
            physical_window_crop(logical, output_scale),
            Rectangle::from_size(expected.into()),
        );
    }
}

#[test]
#[ignore = "requires EGL_MESA_platform_surfaceless and a GLES renderer"]
fn fractional_scale_effects_keep_physical_pixels() {
    // Surfaceless EGL owns this display and context for the duration of the test.
    let display = unsafe { EGLDisplay::new(EGLSurfacelessDisplay).unwrap() };
    let context = EGLContext::new(&display).unwrap();
    let mut renderer = unsafe { GlesRenderer::new(context).unwrap() };
    let mut effects = EffectsRenderer::default();
    effects.ensure_programs(&mut renderer).unwrap();
    let texture_program = effects.programs.as_ref().unwrap().1.clone();
    let output: Geometry = Rectangle::from_size((120, 80).into());
    let window: Geometry = Rectangle::new((7, 13).into(), (61, 41).into());
    for scale in [1.25, 1.5, 2.0] {
        let target = physical_rect(window, scale);
        // One-pixel stripes survive only if nothing between client pixels and
        // the output target is resampled.
        let stripes: Vec<_> = (0..target.size.w)
            .step_by(2)
            .map(|x| {
                SolidColorRenderElement::new(
                    Id::new(),
                    Rectangle::new((x, 0).into(), (1, target.size.h).into()),
                    CommitCounter::default(),
                    [1.0; 4],
                    Kind::Unspecified,
                )
            })
            .collect();
        let content = render_scaled_texture(
            &mut renderer,
            target.size,
            scale,
            &stripes,
            [0.0, 0.0, 0.0, 1.0],
        )
        .unwrap();
        let element = filtered_at_scale(
            &renderer,
            content,
            &texture_program,
            window,
            Rectangle::from_size(target.size),
            scale,
            [0.0; 4],
            1.0,
            Rectangle::from_size(target.size),
        );
        assert_eq!(
            element.geometry(Scale::from(scale)),
            target,
            "scale {scale}"
        );
        let output_target = physical_rect(output, scale);
        let mut frame = render_scaled_texture(
            &mut renderer,
            output_target.size,
            scale,
            &[element],
            [0.0; 4],
        )
        .unwrap();
        let data = pixels(&mut renderer, &mut frame);
        let width = output_target.size.w as usize;
        let y = (target.loc.y + target.size.h / 2) as usize;
        for x in 0..target.size.w {
            let expected = if x % 2 == 0 { 255 } else { 0 };
            let pixel = sample(&data, (target.loc.x + x) as usize, y, width);
            assert_eq!(
                pixel,
                [expected, expected, expected, 255],
                "x {x} at scale {scale}"
            );
        }
    }
}

#[test]
fn shared_scene_cover_crop_matches_each_pane() {
    // The pane that sized the scene samples all of it.
    assert_eq!(
        cover_crop((1236, 695).into(), (1236, 695).into()),
        Rectangle::from_size((1236, 695).into())
    );
    // A strip card with a different aspect samples a centered band.
    assert_eq!(
        cover_crop((1236, 695).into(), (128, 70).into()),
        Rectangle::new((0, 9).into(), (1236, 676).into())
    );
    assert_eq!(
        cover_crop((1236, 695).into(), (100, 100).into()),
        Rectangle::new((270, 0).into(), (695, 695).into())
    );
}

#[test]
fn snapshot_thumbnails_compose_at_pane_resolution() {
    let output: Size<i32, Logical> = (1920, 1080).into();
    // A 128x72 strip card covers the 16:9 output exactly.
    let scale = thumbnail_scale(1.0, output, (128, 72).into());
    assert!((scale - 128.0 / 1920.0).abs() < 1e-9);
    assert_eq!(
        physical_rect(Rectangle::from_size(output), scale).size,
        (128, 72).into()
    );
    // Cover scaling follows the axis that must fill the card.
    let tall = thumbnail_scale(2.0, output, (128, 128).into());
    assert!((tall - 2.0 * 128.0 / 2160.0).abs() < 1e-9);
    // Panes at or above output resolution keep the output scale.
    assert_eq!(thumbnail_scale(1.5, output, (2880, 1620).into()), 1.5);
    assert_eq!(thumbnail_scale(1.0, output, (4000, 100).into()), 1.0);
    assert_eq!(thumbnail_scale(1.25, (0, 0).into(), (128, 72).into()), 1.25);
}

#[test]
#[ignore = "requires EGL_MESA_platform_surfaceless and a GLES renderer"]
fn demotion_drops_live_textures_and_keeps_snapshots() {
    // Surfaceless EGL owns this display and context for the duration of the test.
    let display = unsafe { EGLDisplay::new(EGLSurfacelessDisplay).unwrap() };
    let context = EGLContext::new(&display).unwrap();
    let mut renderer = unsafe { GlesRenderer::new(context).unwrap() };
    let texture = |renderer: &mut GlesRenderer| {
        let texture =
            Offscreen::<GlesTexture>::create_buffer(renderer, Fourcc::Abgr8888, (4, 4).into())
                .unwrap();
        TextureBuffer::from_texture(renderer, texture, 1, Transform::Normal, None)
    };
    let mut effects = EffectsRenderer::default();
    effects.ensure_programs(&mut renderer).unwrap();
    let program = effects.programs.as_ref().unwrap().1.clone();
    let retired = effects.retired.clone();
    let shader = |renderer: &mut GlesRenderer| {
        let content =
            Offscreen::<GlesTexture>::create_buffer(renderer, Fourcc::Abgr8888, (4, 4).into())
                .unwrap();
        let retire = RetireOnDrop::new(&content, &retired);
        let full = Rectangle::from_size((4, 4).into());
        let shader = PaneShader(Arc::new(texture_shader_at_scale(
            renderer,
            content.clone(),
            &program,
            Rectangle::from_size((4, 4).into()),
            full,
            1.0,
            [0.0; 4],
            1.0,
            full,
        )));
        (shader, retire, content)
    };
    let pane = |workspace, snapshot: bool, (shader, retire, content)| CachedPane {
        workspace,
        geometry: Rectangle::from_size((4, 4).into()),
        target: (4, 4).into(),
        corner_radius: 0,
        sources: Vec::new(),
        snapshot: snapshot.then(|| ((4, 4).into(), Vec::new())),
        shader,
        content,
        crop: Rectangle::from_size((4, 4).into()),
        scale: 1.0,
        radii: [0.0; 4],
        shader_geometry: Rectangle::from_size((4, 4).into()),
        shader_alpha: 1.0,
        _retire: retire,
    };
    let scene = |workspace, texture: TextureBuffer<GlesTexture>, source: GlesTexture| CachedScene {
        key: SceneKey {
            workspace,
            layers: SceneLayers::Preview,
            size: (4, 4).into(),
            scale: 1.0f64.to_bits(),
            appearance: WindowAppearance::default(),
            theme_focused_shadows: Vec::new(),
            theme_focused_outline: None,
            sources: Vec::new(),
            windows: Vec::new(),
        },
        pixels: 16,
        _retire: RetireOnDrop::new(&source, &retired),
        source,
        texture,
    };
    for workspace in 1..=3 {
        effects
            .panes
            .push_back(pane(workspace, false, shader(&mut renderer)));
        effects.scenes.push_back(scene(
            workspace,
            texture(&mut renderer),
            Offscreen::<GlesTexture>::create_buffer(&mut renderer, Fourcc::Abgr8888, (4, 4).into())
                .unwrap(),
        ));
    }
    effects
        .panes
        .push_back(pane(5, true, shader(&mut renderer)));
    assert!(!effects.set_overview_live(Some(1..=3)));
    // Selecting workspace 3 demotes workspace 1 and promotes workspace 4.
    assert!(effects.set_overview_live(Some(2..=4)));
    let panes: Vec<_> = effects.panes.iter().map(|pane| pane.workspace).collect();
    assert_eq!(panes, [2, 3, 5]);
    let scenes: Vec<_> = effects
        .scenes
        .iter()
        .map(|scene| scene.key.workspace)
        .collect();
    assert_eq!(scenes, [2, 3]);
    assert!(!effects.set_overview_live(Some(2..=4)));
    assert!(effects.release_overview_cache());
    assert!(effects.panes.is_empty() && effects.overview_live.is_none());
    // Dropped entries keep their textures until a frame boundary deletes them.
    assert!(effects.retired_pending());
    effects.release_retired(&mut renderer);
    assert!(!effects.retired_pending());
}
