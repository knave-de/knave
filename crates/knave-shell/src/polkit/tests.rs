use super::*;
use knave_ui::{TextSpan, TextStyle};
struct Metrics;
impl TextMeasurer for Metrics {
    fn measure(&mut self, text: &str, style: &TextStyle, width: f32) -> TextLayout {
        let columns = (width / (style.font_size * 0.6)).floor().max(1.0) as usize;
        TextLayout {
            size: [
                (text.chars().count() as f32 * style.font_size * 0.6).min(width),
                text.chars().count().max(1).div_ceil(columns) as f32 * style.line_height,
            ],
            carets: Vec::new(),
        }
    }
    fn measure_spans(&mut self, spans: &[TextSpan], style: &TextStyle, width: f32) -> TextLayout {
        self.measure(
            &spans.iter().map(|s| s.text.as_str()).collect::<String>(),
            style,
            width,
        )
    }
}
fn agent(echo: bool) -> Agent {
    let mut a = Agent::with_theme(Theme::Dark);
    a.state = State {
        generation: 42,
        visible: true,
        prompt: Some(("Password:".into(), echo)),
        ..Default::default()
    };
    a.focus_field = true;
    a.frame([360.0, 220.0], &mut Metrics);
    a
}
fn key(a: &mut Agent, key: Key) {
    modified_key(a, key, KeyModifiers::default());
}
fn modified_key(a: &mut Agent, key: Key, modifiers: KeyModifiers) {
    a.input(Input::Key {
        key,
        pressed: true,
        repeat: false,
        modifiers,
    });
}
#[test]
fn hidden_response_never_enters_scene_clipboard_or_ime() {
    let mut a = agent(false);
    a.input(Input::Text("pāss🔑".into()));
    let display = format!("{:?}", a.frame([360.0, 220.0], &mut Metrics));
    assert!(!display.contains("pāss"));
    assert_eq!(
        a.scene.widget(FIELD),
        Some(&Widget::Button("•••••│".into()))
    );
    assert!(a.text_input().is_none());
    assert!(a.scene.text_input_state().is_none());
    for key in [Key::char('c'), Key::char('x'), Key::char('v')] {
        a.input(Input::Key {
            key,
            pressed: true,
            repeat: false,
            modifiers: KeyModifiers {
                control: true,
                ..Default::default()
            },
        });
        assert!(a.take_request().is_none());
    }
    a.input(Input::FocusLost);
    assert!(a.secret.is_empty());
}
#[test]
fn reply_is_bounded_cleared_and_sent_once() {
    let mut a = agent(false);
    let (sender, receiver) = async_channel::bounded(1);
    a.commands = Some(sender);
    a.input(Input::Text("x".repeat(4097)));
    assert!(a.secret.is_empty());
    a.input(Input::Text("secret".into()));
    key(&mut a, Key::Enter);
    key(&mut a, Key::Enter);
    assert!(a.secret.is_empty());
    assert!(a.state.prompt.is_none());
    let Command::Response(42, 0, response) = receiver.try_recv().unwrap() else {
        panic!("expected response")
    };
    assert_eq!(&*response, "secret");
    assert!(receiver.try_recv().is_err());
}
#[test]
fn escape_cancels_and_new_prompt_discards_old_secret() {
    let mut a = agent(false);
    let (sender, receiver) = async_channel::bounded(1);
    a.commands = Some(sender);
    a.input(Input::Text("secret".into()));
    key(&mut a, Key::Escape);
    assert!(matches!(receiver.try_recv(), Ok(Command::Cancel(42))));
    assert!(a.secret.is_empty());
    a.secret.push_str("old");
    a.shared.lock().unwrap().change(|s| {
        *s = State {
            generation: 43,
            ..Default::default()
        }
    });
    a.update();
    assert!(!a.surface_visible());
    assert!(a.secret.is_empty());
    assert_eq!(a.keyboard_mode(), Some(KeyboardMode::None));
}
#[test]
fn echo_prompt_and_unicode_deletion() {
    let mut a = agent(true);
    a.input(Input::Text("a🔑".into()));
    key(&mut a, Key::Backspace);
    a.frame([360.0, 220.0], &mut Metrics);
    assert_eq!(a.scene.widget(FIELD), Some(&Widget::Button("a│".into())));
}

#[test]
fn editing_preserves_utf8_and_replaces_only_the_selection() {
    let mut a = agent(false);
    a.input(Input::Text("c🔑de".into()));
    key(&mut a, Key::Home);
    key(&mut a, Key::Right);
    key(&mut a, Key::Delete);
    a.input(Input::Text("ä".into()));
    modified_key(
        &mut a,
        Key::End,
        KeyModifiers {
            shift: true,
            ..Default::default()
        },
    );
    a.input(Input::Text("t".into()));
    assert_eq!(&*a.secret, "cät");
    modified_key(
        &mut a,
        Key::char('a'),
        KeyModifiers {
            control: true,
            ..Default::default()
        },
    );
    key(&mut a, Key::Backspace);
    assert!(a.secret.is_empty());
}

#[test]
fn advisory_messages_preserve_input_but_new_prompts_clear_it() {
    let mut a = agent(false);
    *a.shared.lock().unwrap() = Shared {
        state: a.state.clone(),
        ..Default::default()
    };
    a.input(Input::Text("first".into()));
    a.shared
        .lock()
        .unwrap()
        .change(|s| s.notice = "Try again".into());
    a.update();
    assert_eq!(&*a.secret, "first");
    a.shared.lock().unwrap().change(|s| {
        s.prompt_revision += 1;
        s.prompt = Some(("Verification code:".into(), true));
    });
    a.update();
    assert!(a.secret.is_empty());
    assert_eq!(a.caret, 0);
}

/// Run explicitly inside the isolated desktop harness; no system bus or PAM is used.
#[test]
#[ignore]
fn live_dialog() {
    struct Preview {
        agent: Agent,
        commands: async_channel::Receiver<Command>,
        attempt: u8,
        first_frame: bool,
    }
    impl Application for Preview {
        fn set_waker(&mut self, _waker: Waker) {}
        fn input(&mut self, event: Input) {
            self.agent.input(event);
        }
        fn update(&mut self) {
            match self.commands.try_recv() {
                Ok(Command::Response(42, revision, response)) => {
                    assert_eq!(revision, u64::from(self.attempt));
                    assert!(self.agent.secret.is_empty());
                    let (expected, prompt, notice, echo) = match self.attempt {
                        0 => (
                            "wrong",
                            "Account name:",
                            "Password rejected. Try again.",
                            true,
                        ),
                        1 => ("fixture-user", "Password:", "", false),
                        2 => {
                            assert_eq!(&*response, "knave-test");
                            eprintln!("POLKIT_PREVIEW: accepted edited response");
                            self.agent.state.visible = false;
                            return;
                        }
                        _ => unreachable!(),
                    };
                    assert_eq!(&*response, expected);
                    self.attempt += 1;
                    self.agent.shared.lock().unwrap().change(|state| {
                        state.generation = 42;
                        state.prompt_revision = u64::from(self.attempt);
                        state.visible = true;
                        state.prompt = Some((prompt.into(), echo));
                        state.notice = notice.into();
                    });
                    self.agent.update();
                    eprintln!("POLKIT_PREVIEW: prompt {}", self.attempt);
                }
                Ok(Command::Cancel(42)) => {
                    assert!(self.agent.secret.is_empty());
                    eprintln!("POLKIT_PREVIEW: cancelled");
                    self.agent.state.visible = false;
                }
                Ok(_) => panic!("unexpected authentication request"),
                Err(_) => {}
            }
        }
        fn needs_frame(&self) -> bool {
            self.agent.needs_frame()
        }
        fn frame(&mut self, size: [f32; 2], text: &mut dyn TextMeasurer) -> &DisplayList {
            if self.first_frame {
                self.first_frame = false;
                eprintln!("POLKIT_PREVIEW: first frame");
            }
            self.agent.frame(size, text)
        }
        fn should_close(&self) -> bool {
            !self.agent.state.visible
        }
    }
    let mut a = agent(false);
    let (sender, receiver) = async_channel::bounded(1);
    a.commands = Some(sender);
    a.dirty = true;
    knave_wayland::run_application(
        SurfaceOptions {
            size: Some([360, 220]),
            keyboard: KeyboardMode::Exclusive,
            layer: SurfaceLayer::Overlay,
            namespace: "knave-shell-polkit-preview".into(),
            ..Default::default()
        },
        Preview {
            agent: a,
            commands: receiver,
            attempt: 0,
            first_frame: true,
        },
    )
    .unwrap();
}

#[test]
fn compact_prompt_has_no_account_chooser_or_action_details() {
    let mut a = agent(false);
    assert_eq!(
        a.scene.widget(ElementId(1)),
        Some(&Widget::Text("Enter password".into()))
    );
    assert!(!format!("{:?}", a.compose()).contains("Dropdown"));
    for id in [CANCEL, CONFIRM] {
        let bounds = a.scene.bounds(id).unwrap();
        assert!(bounds.y >= 0.0 && bounds.y + bounds.height <= 220.0);
    }
    a.state.other_user = Some("root".into());
    a.state.notice = "An authentication error ".repeat(40);
    a.dirty = true;
    a.frame([360.0, 220.0], &mut Metrics);
    assert_eq!(
        a.scene.widget(ElementId(1)),
        Some(&Widget::Text("Enter password for root".into()))
    );
    let bounds = a.scene.bounds(CONFIRM).unwrap();
    assert!(bounds.y + bounds.height <= 220.0);
}
#[test]
fn unknown_cache_policy_is_not_presented_as_uncached() {
    let mut a = agent(false);
    assert!(a.scene.widget(ElementId(8)).is_none());
    for (retained, label) in [
        (true, "Remembered temporarily"),
        (false, "Only this request"),
    ] {
        a.state.retention = Some(retained);
        a.dirty = true;
        a.frame([360.0, 220.0], &mut Metrics);
        assert_eq!(
            a.scene.widget(ElementId(8)),
            Some(&Widget::Text(label.into()))
        );
    }
}
