//! Session-scoped authentication; secrets stay outside retained scenes and IME state.
mod backend;
mod cache;
pub use cache::status as cache_status;
use knave_ui::{DisplayList, TextWrap, toolkit::*};
use knave_wayland::{Application, KeyboardMode, SurfaceLayer, SurfaceOptions, Waker};
use std::sync::{Arc, Mutex};
use zeroize::{Zeroize, Zeroizing};

#[derive(Clone, Default)]
struct State {
    generation: u64,
    visible: bool,
    other_user: Option<String>,
    retention: Option<bool>,
    prompt: Option<(String, bool)>,
    notice: String,
    prompt_revision: u64,
}
enum Command {
    Response(u64, u64, Zeroizing<String>),
    Cancel(u64),
}
#[derive(Default)]
struct Shared {
    state: State,
    changed: bool,
    waker: Option<Waker>,
}
impl Shared {
    fn change(&mut self, f: impl FnOnce(&mut State)) {
        f(&mut self.state);
        self.changed = true;
        if let Some(waker) = &self.waker {
            waker.wake();
        }
    }
}
const FIELD: ElementId = ElementId(4);
const CANCEL: ElementId = ElementId(5);
const CONFIRM: ElementId = ElementId(6);
struct Agent {
    theme: Theme,
    shared: Arc<Mutex<Shared>>,
    commands: Option<async_channel::Sender<Command>>,
    worker: Option<std::thread::JoinHandle<()>>,
    state: State,
    secret: Zeroizing<String>,
    caret: usize,
    anchor: usize,
    scene: Scene,
    dirty: bool,
    focus_field: bool,
}
impl Agent {
    fn with_theme(theme: Theme) -> Self {
        let mut scene = Scene::new(Element::new(0, Widget::Panel)).expect("valid empty scene");
        scene
            .set_desktop_theme(theme, knave_shell_ui::styles::STYLESHEET)
            .expect("shell stylesheet is valid");
        Self {
            theme,
            shared: Arc::new(Mutex::new(Shared::default())),
            commands: None,
            worker: None,
            state: State::default(),
            secret: Zeroizing::new(String::new()),
            caret: 0,
            anchor: 0,
            scene,
            dirty: true,
            focus_field: false,
        }
    }
    fn field_focused(&self) -> bool {
        self.state.prompt.is_some() && self.scene.focus() == Some(FIELD)
    }
    fn clear_response(&mut self) {
        self.secret.zeroize();
        self.caret = 0;
        self.anchor = 0;
    }
    fn move_caret(&mut self, key: Key, extend: bool) {
        self.caret = match key {
            Key::Home => 0,
            Key::End => self.secret.len(),
            Key::Left if !extend && self.caret != self.anchor => self.caret.min(self.anchor),
            Key::Right if !extend && self.caret != self.anchor => self.caret.max(self.anchor),
            Key::Left => self.secret[..self.caret]
                .char_indices()
                .next_back()
                .map_or(0, |(offset, _)| offset),
            Key::Right => {
                self.caret
                    + self.secret[self.caret..]
                        .chars()
                        .next()
                        .map_or(0, char::len_utf8)
            }
            _ => self.caret,
        };
        if !extend {
            self.anchor = self.caret;
        }
        self.dirty = true;
    }
    fn replace_selection(&mut self, input: &str) {
        let start = self.caret.min(self.anchor);
        let end = self.caret.max(self.anchor);
        let inserted = input.chars().filter(|c| !c.is_control());
        let bytes = inserted.clone().map(char::len_utf8).sum::<usize>();
        let length = self.secret.len() - (end - start) + bytes;
        if length > 4096 {
            return;
        }

        // Allocate once so editing cannot leave a reallocated copy of the response.
        let mut response = Zeroizing::new(String::with_capacity(length));
        response.push_str(&self.secret[..start]);
        response.extend(inserted);
        response.push_str(&self.secret[end..]);
        self.secret = response;
        self.caret = start + bytes;
        self.anchor = self.caret;
        self.dirty = true;
    }
    fn send(&mut self, command: Command) {
        if let Some(sender) = &self.commands {
            // At most one reply is outstanding. Disable the controls until backend progress.
            if sender.try_send(command).is_ok() {
                self.clear_response();
                self.state.prompt = None;
                self.dirty = true;
            }
        }
    }
    fn confirm(&mut self) {
        if self.state.prompt.is_some() {
            let response = std::mem::replace(&mut self.secret, Zeroizing::new(String::new()));
            self.clear_response();
            self.dirty = true;
            self.send(Command::Response(
                self.state.generation,
                self.state.prompt_revision,
                response,
            ));
        }
    }
    fn compose(&self) -> Element {
        let mut root = Element::new(0, Widget::Panel).layout(Layout {
            padding: 20.0,
            gap: 12.0,
            ..Default::default()
        });
        let text = |id, value: String| {
            let mut element = Element::new(id, Widget::Text(value));
            element.style.text.wrap = TextWrap::WordOrGlyph;
            element
        };
        let mut scroll = Element::new(11, Widget::Scroll).layout(Layout {
            height: Length::Fill,
            ..Default::default()
        });
        let mut content = Element::new(12, Widget::Panel)
            .without_surface()
            .class("shell-structure")
            .layout(Layout {
                gap: 12.0,
                ..Default::default()
            });
        let heading = self.state.prompt.as_ref().map_or(
            if self.state.notice.is_empty() {
                "Authenticating…"
            } else {
                "Authentication required"
            },
            |(prompt, _)| {
                if prompt.to_ascii_lowercase().contains("password") {
                    "Enter password"
                } else {
                    prompt.trim()
                }
            },
        );
        let heading = self.state.other_user.as_ref().map_or_else(
            || heading.to_owned(),
            |user| format!("{heading} for {user}"),
        );
        content.children.push(text(1, heading));
        if let Some((_, echo)) = self.state.prompt {
            // Only PAM's echo-on prompts may expose their response in the scene.
            let caret = self.secret[..self.caret].chars().count();
            let anchor = self.secret[..self.anchor].chars().count();
            let count = self.secret.chars().count();
            let start = caret.saturating_sub(12).min(count.saturating_sub(24));
            let end = (start + 24).min(count);
            let focused = self.focus_field || self.scene.focus() == Some(FIELD);
            let mut value = String::new();
            for (offset, character) in self.secret.chars().enumerate().take(end).skip(start) {
                if focused && offset == caret {
                    value.push('│');
                }
                let selected = (caret.min(anchor)..caret.max(anchor)).contains(&offset);
                if echo {
                    value.push(character);
                } else {
                    value.push('•');
                }
                if selected {
                    value.push('\u{0332}');
                }
            }
            if focused && caret == end {
                value.push('│');
            }
            let mut field = Element::new(
                FIELD.0,
                Widget::Button(if value.is_empty() { " ".into() } else { value }),
            );
            field.classes.push("polkit-field".into());
            field.layout.height = Length::Px(44.0);
            content.children.push(field);
        }
        if let Some(retained) = self.state.retention {
            content.children.push(text(
                8,
                if retained {
                    "Remembered temporarily"
                } else {
                    "Only this request"
                }
                .into(),
            ));
        }
        if !self.state.notice.is_empty() {
            content.children.push(text(9, self.state.notice.clone()));
        }
        scroll.children.push(content);
        root.children.push(scroll);
        let mut row = Element::new(10, Widget::Panel)
            .without_surface()
            .class("shell-structure")
            .layout(Layout {
                flow: Flow::Row,
                gap: 12.0,
                height: Length::Px(44.0),
                ..Default::default()
            });
        for (id, label) in [(CANCEL, "Cancel"), (CONFIRM, "Continue")] {
            let mut button = Element::new(id.0, Widget::Button(label.into()));
            button.layout.height = Length::Px(44.0);
            button.enabled = id == CANCEL || self.state.prompt.is_some();
            row.children.push(button);
        }
        root.children.push(row);
        knave_shell_ui::styles::root(root.class("polkit-dialog"), self.theme)
    }
}
impl Application for Agent {
    fn theme_policy_changed(
        &mut self,
        policy: ThemePolicy,
        css: &str,
    ) -> Result<(), StylesheetError> {
        self.scene
            .set_theme_policy_stylesheets(policy, knave_shell_ui::styles::STYLESHEET, css)?;
        self.theme = policy.scheme;
        self.dirty = true;
        Ok(())
    }
    fn set_waker(&mut self, waker: Waker) {
        self.shared.lock().unwrap().waker = Some(waker);
        let (sender, receiver) = async_channel::bounded(1);
        self.commands = Some(sender);
        let shared = self.shared.clone();
        self.worker = Some(std::thread::spawn(move || backend::run(shared, receiver)));
    }
    fn update(&mut self) {
        let state = {
            let mut shared = self.shared.lock().unwrap();
            if !shared.changed {
                return;
            }
            shared.changed = false;
            shared.state.clone()
        };
        if state.generation != self.state.generation
            || state.prompt_revision != self.state.prompt_revision
            || state.prompt.is_none()
        {
            self.clear_response();
            self.focus_field = state.prompt.is_some();
        }
        self.state = state;
        self.dirty = true;
    }
    fn input(&mut self, event: Input) {
        match event {
            Input::Key {
                key: Key::Escape,
                pressed: true,
                ..
            }
            | Input::Cancel => {
                self.send(Command::Cancel(self.state.generation));
            }
            Input::Key {
                key: Key::Enter,
                pressed: true,
                repeat: false,
                ..
            } if self.scene.focus() == Some(CANCEL) => {
                self.send(Command::Cancel(self.state.generation));
            }
            Input::Key {
                key: Key::Enter,
                pressed: true,
                repeat: false,
                ..
            } => self.confirm(),
            Input::Key {
                key: Key::Character('a' | 'A'),
                pressed: true,
                modifiers,
                ..
            } if modifiers.control && self.field_focused() => {
                self.anchor = 0;
                self.caret = self.secret.len();
                self.dirty = true;
            }
            Input::Key {
                key: key @ (Key::Left | Key::Right | Key::Home | Key::End),
                pressed: true,
                modifiers,
                ..
            } if self.field_focused() => self.move_caret(key, modifiers.shift),
            Input::Key {
                key: key @ (Key::Backspace | Key::Delete),
                pressed: true,
                ..
            } if self.field_focused() => {
                if self.caret == self.anchor {
                    self.move_caret(
                        if key == Key::Backspace {
                            Key::Left
                        } else {
                            Key::Right
                        },
                        true,
                    );
                }
                self.replace_selection("");
            }
            Input::Text(mut text) => {
                if self.field_focused() {
                    self.replace_selection(&text);
                }
                text.zeroize();
            }
            Input::FocusLost => {
                self.clear_response();
                self.dirty = true;
                self.scene.event(Input::FocusLost);
            }
            event => {
                let old_focus = self.scene.focus();
                let action = self.scene.event(event).action;
                self.dirty |= old_focus != self.scene.focus();
                match action {
                    Some(Action::Activated(id)) if id == CANCEL => {
                        self.send(Command::Cancel(self.state.generation))
                    }
                    Some(Action::Activated(id)) if id == CONFIRM => self.confirm(),
                    _ => {}
                }
            }
        }
    }
    fn surface_visible(&self) -> bool {
        self.state.visible
    }
    fn keyboard_mode(&self) -> Option<KeyboardMode> {
        Some(if self.state.visible {
            KeyboardMode::Exclusive
        } else {
            KeyboardMode::None
        })
    }
    fn needs_frame(&self) -> bool {
        self.dirty || self.scene.needs_frame()
    }
    fn release_gpu_on_unmap(&self) -> bool {
        true
    }
    fn surface_unmapped(&mut self) {
        self.clear_response();
        let policy = self.scene.theme_policy();
        let css = self.scene.user_theme_stylesheet().to_owned();
        self.scene = Scene::new(Element::new(0, Widget::Panel)).expect("valid empty scene");
        let _ = self.scene.set_theme_policy_stylesheets(
            policy,
            knave_shell_ui::styles::STYLESHEET,
            &css,
        );
        self.dirty = true;
    }
    fn frame(&mut self, size: [f32; 2], text: &mut dyn TextMeasurer) -> &DisplayList {
        if self.dirty {
            self.scene
                .replace(self.compose())
                .expect("bounded authentication scene");
            self.scene.layout(size, text);
            if self.focus_field {
                let _ = self.scene.set_focus(Some(FIELD));
                self.focus_field = false;
            }
            self.dirty = false;
        }
        self.scene.display_list(size, text)
    }
}
impl Drop for Agent {
    fn drop(&mut self) {
        self.commands.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
fn surface_options() -> SurfaceOptions {
    SurfaceOptions {
        size: Some([360, 220]),
        keyboard: KeyboardMode::None,
        layer: SurfaceLayer::Overlay,
        namespace: "knave-shell-polkit".into(),
        ..Default::default()
    }
}
pub(crate) fn host_surface(theme: Theme) -> knave_wayland::HostSurface {
    knave_wayland::HostSurface::application(surface_options(), Agent::with_theme(theme))
}

#[cfg(test)]
mod tests;
