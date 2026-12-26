use knave_config::lock::LockLayout;
use knave_ui::{
    Border, Color, CornerRadii, DisplayList, DisplayListBuilder, ImageStyle, Rect, ShapePaint,
    TextAlign, TextStyle, TextWrap,
};

use super::LockScreen;

pub(super) struct Layout {
    clock: Rect,
    date: Rect,
    panel: Rect,
    account: Rect,
    field: Rect,
    status: Rect,
}

pub(super) fn layout([width, height]: [f32; 2], preference: LockLayout) -> Layout {
    let panel_width = (width - 32.0).clamp(1.0, 352.0);
    let split = preference == LockLayout::Split && width >= 720.0;
    let x = if split {
        (width * 0.73 - panel_width * 0.5).min(width - panel_width - 16.0)
    } else {
        (width - panel_width) * 0.5
    };
    let y = if split {
        (height - 184.0) * 0.5
    } else {
        (height * 0.48).min(height - 200.0)
    }
    .max(0.0);
    let clock_y = if split {
        y + 38.0
    } else {
        (y - 147.0).max(0.0)
    };
    let clock_width = if split { (x - 16.0).max(1.0) } else { width };
    let inset = 24.0_f32.min(panel_width * 0.1);
    let inner =
        |offset, height| Rect::new(x + inset, y + offset, panel_width - inset * 2.0, height);

    Layout {
        clock: Rect::new(0.0, clock_y, clock_width, 92.0),
        date: Rect::new(0.0, clock_y + 92.0, clock_width, 28.0),
        panel: Rect::new(x, y, panel_width, 184.0),
        account: inner(24.0, 30.0),
        field: inner(72.0, 44.0),
        status: inner(126.0, 40.0),
    }
}

pub(super) fn frame(screen: &LockScreen, size: [f32; 2]) -> DisplayList {
    let layout = layout(size, screen.config.layout);
    let full = Rect::new(0.0, 0.0, size[0], size[1]);
    let (background, scrim, panel, edge, field, text, muted, accent, error) = if screen.light {
        (
            rgb(207, 218, 231),
            Color::rgba(233, 241, 250, 141),
            rgb(248, 250, 253),
            rgb(188, 205, 225),
            rgb(236, 242, 249),
            rgb(19, 33, 51),
            rgb(67, 82, 103),
            rgb(41, 85, 137),
            rgb(148, 30, 37),
        )
    } else {
        (
            rgb(17, 26, 38),
            Color::rgba(9, 15, 25, 137),
            rgb(22, 32, 46),
            rgb(56, 74, 96),
            rgb(13, 22, 34),
            rgb(241, 246, 253),
            rgb(179, 194, 214),
            rgb(166, 205, 249),
            rgb(255, 163, 166),
        )
    };

    let mut list = DisplayListBuilder::new(0, background);
    if let Some(image) = &screen.wallpaper {
        list.image(
            full,
            image.clone(),
            ImageStyle {
                fit: screen.wallpaper_fit,
                ..Default::default()
            },
        );
        list.fill_rect(full, scrim);
    }
    let clock_size = (layout.clock.width * 0.145).clamp(24.0, 78.0);
    label(
        &mut list,
        layout.clock,
        &screen.clock,
        text,
        clock_size,
        600,
    );
    label(&mut list, layout.date, &screen.date, text, 17.0, 500);
    rounded(&mut list, layout.panel, panel, Some(edge), 20.0);
    label(&mut list, layout.account, &screen.username, text, 19.0, 600);

    rounded(
        &mut list,
        layout.field,
        field,
        Some(if screen.error { error } else { accent }),
        9.0,
    );
    let password_len = screen
        .password
        .iter()
        .filter(|byte| *byte & 0xc0 != 0x80)
        .count();
    let visible = ((layout.field.width - 22.0) / 9.0).max(0.0) as usize;
    let field_text = if password_len == 0 {
        "Password".to_owned()
    } else {
        "•".repeat(password_len.min(visible))
    };
    let mut field_label = layout.field;
    field_label.x += 12.0;
    field_label.width = (field_label.width - 24.0).max(1.0);
    list.text(
        field_label,
        field_text,
        TextStyle {
            color: if password_len == 0 { muted } else { text },
            font_size: 15.0,
            line_height: layout.field.height,
            wrap: TextWrap::None,
            ..Default::default()
        },
    );
    let status = if screen.pending {
        "Checking password…"
    } else if !screen.status.is_empty() {
        screen.status
    } else {
        screen
            .fingerprint
            .as_deref()
            .unwrap_or("Press Enter to unlock")
    };
    label(
        &mut list,
        layout.status,
        status,
        if screen.error { error } else { accent },
        14.0,
        500,
    );
    list.finish()
        .expect("lock view uses no clip or transform stack")
}

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::rgba(r, g, b, 255)
}

fn rounded(
    list: &mut DisplayListBuilder,
    bounds: Rect,
    fill: Color,
    edge: Option<Color>,
    radius: f32,
) {
    list.shape(
        bounds,
        ShapePaint {
            radii: CornerRadii::uniform(radius),
            border: edge.map(|color| Border { width: 1.0, color }),
            ..ShapePaint::fill(fill)
        },
    );
}

fn label(
    list: &mut DisplayListBuilder,
    bounds: Rect,
    text: &str,
    color: Color,
    size: f32,
    weight: u16,
) {
    list.text(
        bounds,
        text.to_owned(),
        TextStyle {
            color,
            font_size: size,
            line_height: bounds.height,
            weight,
            align: TextAlign::Center,
            wrap: TextWrap::None,
            ..Default::default()
        },
    );
}
