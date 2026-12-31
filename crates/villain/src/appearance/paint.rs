//! GLES effect elements and bounded offscreen targets.
use super::*;
pub(super) fn source_key(element: &impl Element, scale: f64) -> SourceKey {
    (
        element.id().clone(),
        element.current_commit(),
        element.geometry(Scale::from(scale)),
        element.alpha().to_bits(),
        element.src(),
        element.transform(),
    )
}
/// Output pixels covered by logical `rect`, rounded exactly as Smithay places a
/// `TextureRenderElement`, so a target of this size is sampled 1:1 on screen.
pub(super) fn physical_rect(rect: Geometry, scale: f64) -> Rectangle<i32, Physical> {
    let rect = rect.to_f64().to_physical(scale);
    Rectangle::from_extremities(
        rect.loc.to_i32_round(),
        (rect.loc + rect.size.to_point()).to_i32_round(),
    )
}
#[cfg(test)]
pub(super) fn render_texture<
    E: smithay::backend::renderer::element::RenderElement<GlesRenderer>,
>(
    renderer: &mut GlesRenderer,
    size: Size<i32, Logical>,
    elements: &[E],
    clear: [f32; 4],
) -> Result<GlesTexture, EffectError> {
    render_scaled_texture(renderer, (size.w, size.h).into(), 1.0, elements, clear)
}
/// Renders elements positioned for output `scale` into a `size`-pixel target.
pub(super) fn render_scaled_texture<
    E: smithay::backend::renderer::element::RenderElement<GlesRenderer>,
>(
    renderer: &mut GlesRenderer,
    size: Size<i32, Physical>,
    scale: f64,
    elements: &[E],
    clear: [f32; 4],
) -> Result<GlesTexture, EffectError> {
    if size.w <= 0 || size.h <= 0 || i64::from(size.w) * i64::from(size.h) > MAX_PIXELS {
        return Err(EffectError::TargetTooLarge);
    }
    let mut texture = Offscreen::<GlesTexture>::create_buffer(
        renderer,
        Fourcc::Abgr8888,
        (size.w, size.h).into(),
    )
    .map_err(EffectError::Renderer)?;
    let mut framebuffer = renderer.bind(&mut texture).map_err(EffectError::Renderer)?;
    let mut tracker = OutputDamageTracker::new(size, scale, Transform::Normal);
    // No CPU wait: this runs on the compositor event thread every effect
    // frame. Smithay fences the texture write and makes later samplers on this
    // context wait GPU-side, so ordering holds without blocking input or IPC.
    tracker
        .render_output(renderer, &mut framebuffer, 0, elements, clear)
        .map_err(EffectError::Damage)?;
    drop(framebuffer);
    Ok(texture)
}
/// Places texture pixels `source` over logical `destination` at output `scale`.
pub(super) fn scaled_texture_element(
    buffer: &TextureBuffer<GlesTexture>,
    destination: Geometry,
    source: Rectangle<i32, Physical>,
    scale: f64,
    opacity: f32,
) -> TextureRenderElement<GlesTexture> {
    TextureRenderElement::from_texture_buffer(
        destination.loc.to_f64().to_physical(scale),
        buffer,
        Some(opacity),
        // Buffer scale 1 with a normal transform: buffer-logical units are texture pixels.
        Some(Rectangle::new(
            (f64::from(source.loc.x), f64::from(source.loc.y)).into(),
            (f64::from(source.size.w), f64::from(source.size.h)).into(),
        )),
        Some(destination.size),
        Kind::Unspecified,
    )
}
pub(super) fn texture_element(
    buffer: &TextureBuffer<GlesTexture>,
    location: (i32, i32),
    opacity: f32,
) -> TextureRenderElement<GlesTexture> {
    TextureRenderElement::from_texture_buffer(
        (f64::from(location.0), f64::from(location.1)),
        buffer,
        Some(opacity),
        None,
        None,
        Kind::Unspecified,
    )
}
#[allow(clippy::too_many_arguments)]
pub(super) fn filtered(
    renderer: &GlesRenderer,
    texture: GlesTexture,
    program: &GlesTexProgram,
    loc: smithay::utils::Point<i32, Logical>,
    radii: [f32; 4],
    opacity: f32,
    direction: (f32, f32),
    radius: f32,
) -> EffectElement {
    let size = texture.size();
    filtered_with_mask(
        renderer,
        texture,
        program,
        loc,
        radii,
        opacity,
        direction,
        radius,
        [0.0, 0.0, size.w as f32, size.h as f32],
    )
}
#[allow(clippy::too_many_arguments)]
pub(super) fn filtered_with_mask(
    renderer: &GlesRenderer,
    texture: GlesTexture,
    program: &GlesTexProgram,
    loc: smithay::utils::Point<i32, Logical>,
    radii: [f32; 4],
    opacity: f32,
    direction: (f32, f32),
    radius: f32,
    mask_rect: [f32; 4],
) -> EffectElement {
    let size = texture.size();
    let flip = if texture.is_y_inverted() { 1.0 } else { 0.0 };
    let buffer = TextureBuffer::from_texture(renderer, texture, 1, Transform::Normal, None);
    EffectElement::Filter(TextureShaderElement::new(
        texture_element(&buffer, (loc.x, loc.y), opacity),
        program.clone(),
        vec![
            Uniform::new("extent", (size.w as f32, size.h as f32)),
            Uniform::new("radii", radii),
            Uniform::new("mask_rect", mask_rect),
            Uniform::new("direction", direction),
            Uniform::new("blur_radius", radius),
            Uniform::new("flip_y", flip),
        ],
    ))
}
/// Draws a physical-resolution offscreen texture over logical `destination`.
/// `radii` are logical; `source` and `mask` are in texture pixels.
#[allow(clippy::too_many_arguments)]
pub(super) fn filtered_at_scale(
    renderer: &GlesRenderer,
    texture: GlesTexture,
    program: &GlesTexProgram,
    destination: Geometry,
    source: Rectangle<i32, Physical>,
    scale: f64,
    radii: [f32; 4],
    opacity: f32,
    mask: Rectangle<i32, Physical>,
) -> EffectElement {
    EffectElement::Filter(texture_shader_at_scale(
        renderer,
        texture,
        program,
        destination,
        source,
        scale,
        radii,
        opacity,
        mask,
    ))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn texture_shader_at_scale(
    renderer: &GlesRenderer,
    texture: GlesTexture,
    program: &GlesTexProgram,
    destination: Geometry,
    source: Rectangle<i32, Physical>,
    scale: f64,
    radii: [f32; 4],
    opacity: f32,
    mask: Rectangle<i32, Physical>,
) -> TextureShaderElement {
    let size = texture.size();
    let flip = if texture.is_y_inverted() { 1.0 } else { 0.0 };
    let buffer = TextureBuffer::from_texture(renderer, texture, 1, Transform::Normal, None);
    TextureShaderElement::new(
        scaled_texture_element(&buffer, destination, source, scale, opacity),
        program.clone(),
        vec![
            Uniform::new("extent", (size.w as f32, size.h as f32)),
            Uniform::new("radii", radii.map(|radius| radius * scale as f32)),
            Uniform::new("direction", (0.0_f32, 0.0_f32)),
            Uniform::new("blur_radius", 0.0_f32),
            Uniform::new("flip_y", flip),
            Uniform::new(
                "mask_rect",
                [
                    mask.loc.x as f32,
                    mask.loc.y as f32,
                    mask.size.w as f32,
                    mask.size.h as f32,
                ],
            ),
        ],
    )
}

/// Shares one shader element, and its damage identity, across cached frames.
#[derive(Clone)]
pub(crate) struct PaneShader(pub(super) Arc<TextureShaderElement>);

impl Element for PaneShader {
    fn id(&self) -> &Id {
        self.0.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.0.current_commit()
    }

    fn src(&self) -> Rectangle<f64, smithay::utils::Buffer> {
        self.0.src()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.0.geometry(scale)
    }
}

impl smithay::backend::renderer::element::RenderElement<GlesRenderer> for PaneShader {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), GlesError> {
        self.0.draw(frame, src, dst, damage, opaque_regions, cache)
    }
}
pub(crate) fn normalized_radii(r: Corners, size: Size<i32, Logical>) -> [f32; 4] {
    let mut values = [
        r.top_left as f32,
        r.top_right as f32,
        r.bottom_right as f32,
        r.bottom_left as f32,
    ];
    let scale = [
        (size.w, values[0] + values[1]),
        (size.w, values[3] + values[2]),
        (size.h, values[0] + values[3]),
        (size.h, values[1] + values[2]),
    ]
    .into_iter()
    .filter(|(_, sum)| *sum > 0.0)
    .map(|(length, sum)| length as f32 / sum)
    .fold(1.0_f32, f32::min);
    for value in &mut values {
        *value *= scale;
    }
    values
}
pub(super) fn border(
    program: &GlesPixelProgram,
    rect: Geometry,
    width: Edges,
    radii: [f32; 4],
    colors: &knave_config::appearance::EdgeColors,
) -> PixelShaderElement {
    shape(
        program,
        rect,
        rect,
        radii,
        [
            width.top as f32,
            width.right as f32,
            width.bottom as f32,
            width.left as f32,
        ],
        colors,
        -1.0,
        [0.0; 4],
        [0.0; 4],
    )
}
pub(super) fn shadow_element(
    program: &GlesPixelProgram,
    body: Geometry,
    radii: [f32; 4],
    side: usize,
    shadow: &knave_config::appearance::Shadow,
) -> PixelShaderElement {
    let extent = i32::from(shadow.blur_radius) * 4
        + i32::from(shadow.spread).max(0)
        + i32::from(shadow.offset_x)
            .abs()
            .max(i32::from(shadow.offset_y).abs())
        + 1;
    let left = body.loc.x - extent;
    let top = body.loc.y - extent;
    let right = body.loc.x + body.size.w + extent;
    let bottom = body.loc.y + body.size.h + extent;
    // Clip each side to its outer strip plus rounded-corner cutouts so opaque
    // window interiors are never shaded 4-12x over.
    let (x0, y0, x1, y1) = match side {
        0 => {
            let corner = radii[0].max(radii[1]).ceil() as i32 + 1;
            (left, top, right, (body.loc.y + corner).min(bottom))
        }
        1 => {
            let corner = radii[1].max(radii[2]).ceil() as i32 + 1;
            (
                (body.loc.x + body.size.w - corner).max(left),
                top,
                right,
                bottom,
            )
        }
        2 => {
            let corner = radii[2].max(radii[3]).ceil() as i32 + 1;
            (
                left,
                (body.loc.y + body.size.h - corner).max(top),
                right,
                bottom,
            )
        }
        3 => {
            let corner = radii[3].max(radii[0]).ceil() as i32 + 1;
            (left, top, (body.loc.x + corner).min(right), bottom)
        }
        _ => (left, top, right, bottom),
    };
    let area = Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into());
    shape(
        program,
        area,
        body,
        radii,
        [0.0; 4],
        &knave_config::appearance::EdgeColors::default(),
        side as f32,
        [
            shadow.offset_x as f32,
            shadow.offset_y as f32,
            shadow.blur_radius as f32,
            shadow.spread as f32,
        ],
        rgba(&shadow.color).expect("validated shadow color"),
    )
}
#[allow(clippy::too_many_arguments)]
pub(super) fn shape(
    program: &GlesPixelProgram,
    area: Geometry,
    body: Geometry,
    radii: [f32; 4],
    widths: [f32; 4],
    colors: &knave_config::appearance::EdgeColors,
    side: f32,
    shadow_data: [f32; 4],
    shadow_color: [f32; 4],
) -> PixelShaderElement {
    PixelShaderElement::new(
        program.clone(),
        area,
        None,
        1.0,
        vec![
            Uniform::new("radii", radii),
            Uniform::new("widths", widths),
            Uniform::new(
                "body",
                [
                    (body.loc.x - area.loc.x) as f32,
                    (body.loc.y - area.loc.y) as f32,
                    body.size.w as f32,
                    body.size.h as f32,
                ],
            ),
            Uniform::new(
                "top_color",
                rgba(&colors.top).expect("validated border color"),
            ),
            Uniform::new(
                "right_color",
                rgba(&colors.right).expect("validated border color"),
            ),
            Uniform::new(
                "bottom_color",
                rgba(&colors.bottom).expect("validated border color"),
            ),
            Uniform::new(
                "left_color",
                rgba(&colors.left).expect("validated border color"),
            ),
            Uniform::new("side", side),
            Uniform::new("shadow_data", shadow_data),
            Uniform::new("shadow_color", shadow_color),
        ],
        Kind::Unspecified,
    )
}
