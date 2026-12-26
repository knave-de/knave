//! User consent UI for RemoteDesktop and InputCapture portal requests.
use knave_portal_api::{
    InputPermissionChoice, InputPermissionKind, InputPermissionReply, InputPermissionRequest,
    MAX_REQUEST,
};
use knave_ui::{DisplayList, TextWrap, toolkit::*};
use knave_wayland::{Application, KeyboardMode, SurfaceLayer, SurfaceOptions, SurfacePosition};
use std::io::{self, Read};

const DENY: ElementId = ElementId(20);
const ALLOW: ElementId = ElementId(21);

struct Prompt {
    request: InputPermissionRequest,
    theme: Theme,
    scene: Scene,
    reply: Option<InputPermissionReply>,
    dirty: bool,
    size: [f32; 2],
}

impl Prompt {
    /// Validate an input permission request and prepare its themed prompt scene.
    fn new(request: InputPermissionRequest, theme: Theme) -> Result<Self, String> {
        request.validate()?;
        let mut scene = Scene::new(knave_shell_ui::styles::root(Self::compose(&request), theme))
            .map_err(|error| error.to_string())?;
        scene
            .set_theme_stylesheets(theme, knave_shell_ui::styles::STYLESHEET, "")
            .map_err(|error| error.to_string())?;
        // Default focus to Deny so an accidental Return/Space never grants input control.
        let _ = scene.set_focus(Some(DENY));
        Ok(Self {
            request,
            theme,
            scene,
            reply: None,
            dirty: true,
            size: [0.0; 2],
        })
    }

    fn capabilities_summary(request: &InputPermissionRequest) -> String {
        let mut items = Vec::new();
        if request.keyboard {
            items.push("keyboard");
        }
        if request.pointer {
            items.push("mouse / pointer");
        }
        if request.touchscreen {
            items.push("touchscreen");
        }
        if request.screen_share {
            items.push("screen sharing");
        }
        if request.clipboard {
            items.push("clipboard access");
        }
        if request.persistent {
            items.push("saved permission");
        }
        if items.is_empty() {
            "none".into()
        } else {
            format!("Requested access: {}", items.join(", "))
        }
    }

    /// Lay out the identity, requested capabilities, warning, and Deny/Allow controls.
    fn compose(request: &InputPermissionRequest) -> Element {
        let (title, warning) = match request.kind {
            InputPermissionKind::RemoteDesktop => (
                "Allow remote desktop control?",
                "This lets the application send synthetic keyboard and mouse input to your desktop.",
            ),
            InputPermissionKind::InputCapture => (
                "Allow input capture?",
                "This lets the application capture your keyboard and mouse when the pointer crosses a configured screen edge.",
            ),
        };
        let app_label = if request.app_id.is_empty() {
            "Unknown application".to_string()
        } else {
            request.app_id.clone()
        };

        let mut root = Element::new(0, Widget::Panel).layout(Layout {
            padding: 24.0,
            gap: 12.0,
            ..Default::default()
        });
        root.children
            .push(Element::new(1, Widget::Text(title.into())).layout(Layout {
                height: Length::Px(34.0),
                ..Default::default()
            }));
        root.children
            .push(Element::new(2, Widget::Text(app_label)).layout(Layout {
                height: Length::Px(24.0),
                ..Default::default()
            }));
        let mut warning_text = Element::new(3, Widget::Text(warning.into()));
        warning_text.style.text.wrap = TextWrap::WordOrGlyph;
        root.children.push(warning_text.layout(Layout {
            height: Length::Fill,
            ..Default::default()
        }));
        let mut caps_text = Element::new(5, Widget::Text(Self::capabilities_summary(request)));
        caps_text.style.text.wrap = TextWrap::WordOrGlyph;
        root.children.push(caps_text.layout(Layout {
            height: Length::Px(40.0),
            ..Default::default()
        }));
        let mut actions = Element::new(4, Widget::Panel)
            .class("shell-structure")
            .layout(Layout {
                flow: Flow::Row,
                height: Length::Px(48.0),
                gap: 8.0,
                ..Default::default()
            });
        actions
            .children
            .push(Element::new(DENY.0, Widget::Button("Deny".into())));
        actions
            .children
            .push(Element::new(ALLOW.0, Widget::Button("Allow".into())));
        root.children.push(actions);
        root
    }

    /// Emit one reply for the active request and close the prompt.
    fn finish(&mut self, choice: InputPermissionChoice) {
        if self.reply.is_some() {
            return;
        }
        let reply = InputPermissionReply {
            request_id: self.request.request_id.clone(),
            choice,
        };
        if let Ok(json) = serde_json::to_string(&reply) {
            println!("{json}");
        }
        self.reply = Some(reply);
    }
}

impl Application for Prompt {
    fn input(&mut self, event: Input) {
        if matches!(
            event,
            Input::Key {
                key: Key::Escape,
                pressed: true,
                repeat: false,
                ..
            }
        ) {
            self.finish(InputPermissionChoice::Deny);
            return;
        }
        if let Some(Action::Activated(id)) = self.scene.event(event).action {
            match id {
                DENY => self.finish(InputPermissionChoice::Deny),
                ALLOW => self.finish(InputPermissionChoice::Allow),
                _ => {}
            }
        }
    }

    fn needs_frame(&self) -> bool {
        self.dirty || self.scene.needs_frame()
    }

    /// Render the prompt at its current size, rebuilding the themed scene as needed.
    fn frame(&mut self, size: [f32; 2], text: &mut dyn TextMeasurer) -> &DisplayList {
        if self.dirty || self.size != size {
            if let Ok(mut scene) = Scene::new(knave_shell_ui::styles::root(
                Self::compose(&self.request),
                self.theme,
            )) {
                if scene
                    .set_theme_stylesheets(self.theme, knave_shell_ui::styles::STYLESHEET, "")
                    .is_err()
                {
                    return self.scene.display_list(size, text);
                }
                scene.layout(size, text);
                let _ = scene.set_focus(Some(DENY));
                self.scene = scene;
            }
            self.size = size;
            self.dirty = false;
        }
        self.scene.display_list(size, text)
    }

    fn should_close(&self) -> bool {
        self.reply.is_some()
    }
}

/// Read one bounded input permission request and show its themed consent prompt.
pub fn run_with_theme(theme: Theme) -> Result<(), String> {
    let mut bytes = Vec::new();
    io::stdin()
        .take(MAX_REQUEST as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > MAX_REQUEST {
        return Err("input permission request exceeds budget".into());
    }
    let request: InputPermissionRequest =
        serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    request.validate()?;
    knave_wayland::run_application_with_theme(
        SurfaceOptions {
            size: Some([620, 290]),
            position: SurfacePosition::Center,
            keyboard: KeyboardMode::Exclusive,
            layer: SurfaceLayer::Overlay,
            namespace: "knave-input-permission".into(),
        },
        Prompt::new(request, theme)?,
        theme,
    )
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_summary_lists_requested_items() {
        let req = InputPermissionRequest {
            request_id: "r1".into(),
            app_id: "app".into(),
            kind: InputPermissionKind::RemoteDesktop,
            keyboard: true,
            pointer: true,
            touchscreen: false,
            clipboard: true,
            screen_share: false,
            persistent: false,
        };
        assert_eq!(
            Prompt::capabilities_summary(&req),
            "Requested access: keyboard, mouse / pointer, clipboard access"
        );
    }
}
