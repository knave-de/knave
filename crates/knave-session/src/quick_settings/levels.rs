//! Hardware controls use fresh values even when the panel is closed.
use super::{Service, system};
use knave_desktop_api::quick_settings::QuickSettingsCommand::*;
use std::{collections::HashMap, sync::atomic::Ordering, time::Duration};
use zbus::{Connection, zvariant::Value};

fn step(current: u8, up: bool, minimum: u8) -> u8 {
    if up {
        current.saturating_add(5).min(100)
    } else {
        current.saturating_sub(5).max(minimum)
    }
}

impl Service {
    pub(super) async fn adjust_level(&self, action: &str) -> Result<(&'static str, u8), String> {
        if matches!(action, "brighter" | "dimmer") {
            let percent = step(system::brightness().await?, action == "brighter", 1);
            self.execute(SetBrightness { percent }).await?;
            let actual = system::brightness().await?;
            self.model.lock().await.snapshot.brightness = Some(actual);
            return Ok(("Brightness", actual));
        }
        if !matches!(action, "louder" | "quieter" | "mute" | "microphone") {
            return Err("unknown level action".into());
        }
        let input = action == "microphone";
        let current = system::volume(input).await?;
        let command = if matches!(action, "mute" | "microphone") {
            SetMute {
                input,
                muted: !current.muted,
            }
        } else {
            SetVolume {
                input,
                percent: step(current.percent, action == "louder", 0),
            }
        };
        self.execute(command).await?;
        let actual = system::volume(input).await?;
        let label = match (input, actual.muted) {
            (true, true) => "Microphone muted",
            (true, false) => "Microphone",
            (false, true) => "Volume muted",
            (false, false) => "Volume",
        };
        let value = actual.percent;
        let mut model = self.model.lock().await;
        if input {
            model.snapshot.input = Some(actual)
        } else {
            model.snapshot.output = Some(actual)
        }
        Ok((label, value))
    }

    pub(super) async fn show_level(&self, c: &Connection, label: &str, value: u8) {
        let hints = HashMap::from([
            ("transient", Value::from(true)),
            ("value", Value::from(i32::from(value))),
        ]);
        let body = (
            "Knave Controls",
            self.feedback.load(Ordering::Relaxed),
            "knave",
            label,
            "",
            Vec::<String>::new(),
            hints,
            1400i32,
        );
        let notify = async {
            c.call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &body,
            )
            .await?
            .body()
            .deserialize::<u32>()
        };
        match tokio::time::timeout(Duration::from_millis(250), notify).await {
            Ok(Ok(id)) => self.feedback.store(id, Ordering::Relaxed),
            Ok(Err(e)) => eprintln!("level feedback failed: {e}"),
            Err(_) => eprintln!("level feedback timed out"),
        }
    }
}
#[test]
fn level_bounds() {
    assert_eq!(step(97, true, 0), 100);
    assert_eq!(step(3, false, 0), 0);
    assert_eq!(step(3, false, 1), 1);
    assert_eq!(step(55, false, 1), 50);
}
