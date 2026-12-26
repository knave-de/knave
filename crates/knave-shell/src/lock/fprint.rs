//! `fprintd` D-Bus client for fingerprint unlock alongside PAM password auth.

use std::sync::Arc;

use futures_lite::StreamExt;
use tokio::sync::Notify;
use zbus::{Connection, Proxy, zvariant::OwnedObjectPath};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FprintEvent {
    Ready,
    Matched,
    Retry { message: String },
    Unavailable,
}

const MAX_FPRINT_RETRIES: u32 = 3;

/// Runs a background `fprintd` verification session until matched, exhausted,
/// unavailable, or `stop` is set.
pub fn run(username: String, stop: Arc<Notify>, on_event: impl Fn(FprintEvent) + Send + 'static) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        on_event(FprintEvent::Unavailable);
        return;
    };
    rt.block_on(async move {
        if let Err(err) = verify_loop(&username, &stop, &on_event).await {
            eprintln!("knave-lock: fingerprint unavailable: {err}");
            on_event(FprintEvent::Unavailable);
        }
    });
}

async fn verify_loop(
    username: &str,
    stop: &Notify,
    on_event: &(impl Fn(FprintEvent) + Send),
) -> zbus::Result<()> {
    let conn = Connection::system().await?;
    let manager = Proxy::new(
        &conn,
        "net.reactivated.Fprint",
        "/net/reactivated/Fprint/Manager",
        "net.reactivated.Fprint.Manager",
    )
    .await?;
    let device_path: OwnedObjectPath = manager.call("GetDefaultDevice", &()).await?;
    let device = Proxy::new(
        &conn,
        "net.reactivated.Fprint",
        device_path.as_str(),
        "net.reactivated.Fprint.Device",
    )
    .await?;

    device.call::<_, _, ()>("Claim", &(username,)).await?;
    let result = verify_claimed(&device, stop, on_event).await;
    let _ = device.call::<_, _, ()>("VerifyStop", &()).await;
    let _ = device.call::<_, _, ()>("Release", &()).await;
    result
}

async fn verify_claimed(
    device: &Proxy<'_>,
    stop: &Notify,
    on_event: &(impl Fn(FprintEvent) + Send),
) -> zbus::Result<()> {
    let mut statuses = device.receive_signal("VerifyStatus").await?;
    device.call::<_, _, ()>("VerifyStart", &("any",)).await?;
    on_event(FprintEvent::Ready);

    let mut retries_left = MAX_FPRINT_RETRIES;
    loop {
        let msg = tokio::select! {
            () = stop.notified() => return Ok(()),
            msg = statuses.next() => match msg {
                Some(msg) => msg,
                None => {
                    on_event(FprintEvent::Unavailable);
                    return Ok(());
                }
            },
        };
        let (status, done): (String, bool) = msg.body().deserialize()?;
        match status.as_str() {
            "verify-match" => {
                on_event(FprintEvent::Matched);
                return Ok(());
            }
            "verify-no-match" => {
                retries_left = retries_left.saturating_sub(1);
                on_event(FprintEvent::Retry {
                    message: "Fingerprint did not match. Try again.".into(),
                });
                if retries_left == 0 {
                    on_event(FprintEvent::Unavailable);
                    return Ok(());
                }
                if done {
                    let _ = device.call::<_, _, ()>("VerifyStop", &()).await;
                    device.call::<_, _, ()>("VerifyStart", &("any",)).await?;
                }
            }
            "verify-retry-scan" => {
                on_event(FprintEvent::Retry {
                    message: "Scan fingerprint again".into(),
                });
            }
            "verify-swipe-too-short" => {
                on_event(FprintEvent::Retry {
                    message: "Swipe too short, try again".into(),
                });
            }
            "verify-finger-not-centered" => {
                on_event(FprintEvent::Retry {
                    message: "Center finger on sensor".into(),
                });
            }
            "verify-remove-and-retry" => {
                on_event(FprintEvent::Retry {
                    message: "Lift finger and try again".into(),
                });
            }
            "verify-disconnected" | "verify-unknown-error" => {
                on_event(FprintEvent::Unavailable);
                return Ok(());
            }
            _ if done => {
                on_event(FprintEvent::Unavailable);
                return Ok(());
            }
            _ => {}
        }
    }
}
