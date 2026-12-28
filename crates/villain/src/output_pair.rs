//! Output placement helpers shared by nested Winit and DRM outputs.

use smithay::utils::{Logical, Physical, Point, Rectangle, Size, Transform};

pub(crate) fn normalize_scale(scale: f64) -> f64 {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    (scale * 120.0).round() / 120.0
}

pub(crate) fn smithay_transform(transform: knave_config::OutputTransform) -> Transform {
    use knave_config::OutputTransform as T;
    match transform {
        T::Normal => Transform::Normal,
        T::Rotate90 => Transform::_90,
        T::Rotate180 => Transform::_180,
        T::Rotate270 => Transform::_270,
        T::Flipped => Transform::Flipped,
        T::Flipped90 => Transform::Flipped90,
        T::Flipped180 => Transform::Flipped180,
        T::Flipped270 => Transform::Flipped270,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct OutputPlacement {
    pub scale: f64,
    pub transform: knave_config::OutputTransform,
    pub location: Point<i32, Logical>,
    pub logical_size: Size<i32, Logical>,
}

/// Compute per-output scale, transform, logical size, and origin from the
/// configured layout and per-monitor overrides. Outputs without an explicit
/// `position` stack sequentially along `config.layout` starting at `(0, 0)`.
/// A lone output always sits at the origin: its configured position describes
/// where it goes next to monitors that are not connected.
pub(crate) fn compute_output_placements(
    outputs: &[(&str, Size<i32, Physical>)],
    default_scale: f64,
    config: &knave_config::OutputConfig,
) -> Vec<OutputPlacement> {
    let mut cursor = Point::<i32, Logical>::from((0, 0));
    let mut placements = Vec::with_capacity(outputs.len());
    for &(name, mode_size) in outputs {
        let entry = config.resolved_display(name);
        let scale = normalize_scale(entry.scale.unwrap_or(default_scale));
        let transform = entry.transform.unwrap_or_default();
        let transformed_size = smithay_transform(transform).transform_size(mode_size);
        let logical_size = crate::render::output_logical_size(transformed_size, scale);
        let location = match entry.position {
            Some([x, y]) if outputs.len() > 1 => Point::from((x, y)),
            _ => {
                let loc = cursor;
                match config.layout {
                    knave_config::OutputLayout::Horizontal => cursor.x += logical_size.w,
                    knave_config::OutputLayout::Vertical => cursor.y += logical_size.h,
                }
                loc
            }
        };
        placements.push(OutputPlacement {
            scale,
            transform,
            location,
            logical_size,
        });
    }
    placements
}

/// Aspect-preserving rectangle centered inside `target` for mirroring a
/// `source`-sized output without stretching or cropping.
pub(crate) fn mirror_fit(
    source: Size<i32, Logical>,
    target: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    if source.w <= 0 || source.h <= 0 || target.size.w <= 0 || target.size.h <= 0 {
        return target;
    }
    let target_wider = i64::from(target.size.w) * i64::from(source.h)
        > i64::from(target.size.h) * i64::from(source.w);
    let (w, h) = if target_wider {
        let w =
            (i64::from(target.size.h) * i64::from(source.w) / i64::from(source.h)).max(1) as i32;
        (w, target.size.h)
    } else {
        let h =
            (i64::from(target.size.w) * i64::from(source.h) / i64::from(source.w)).max(1) as i32;
        (target.size.w, h)
    };
    Rectangle::new(
        (
            target.loc.x + (target.size.w - w) / 2,
            target.loc.y + (target.size.h - h) / 2,
        )
            .into(),
        (w, h).into(),
    )
}
