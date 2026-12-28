use knave_ui::toolkit::{ElementId, Layout, Length, Scene, TextMeasurer};

// The scroll viewport fills the available space on the first layout. Collapse
// only unused space so short menus fit their contents and long ones still scroll.
pub(crate) fn fit(
    scene: &mut Scene,
    panel: ElementId,
    mut layout: Layout,
    scroll: ElementId,
    content: ElementId,
    size: [f32; 2],
    text: &mut dyn TextMeasurer,
) {
    let (Some(view), Some(body), Some(bounds)) = (
        scene.bounds(scroll),
        scene.bounds(content),
        scene.bounds(panel),
    ) else {
        return;
    };
    let spare = view.height - body.height - 2.0 * (body.y - view.y).max(0.0);
    if spare > 1.0 {
        layout.height = Length::Px((bounds.height - spare).ceil());
        scene
            .set_layout(panel, layout)
            .expect("existing dropdown panel");
        scene.layout(size, text);
    }
}
