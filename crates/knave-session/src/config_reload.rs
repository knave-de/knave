//! Applies session-owned policy after each successful configuration reload.
//! Wallpapers reload inside the Shell host; the session keeps the GTK
//! window-controls policy and the update-check switch.

use std::{
    env,
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use knave_config::ConfigDocument;
use knave_desktop_api::{
    DesktopEvent, DesktopSubscription, SOCKET_ENVIRONMENT_VARIABLE, SubscriptionCancel,
    socket_path_for_display,
};

use crate::{gtk_settings::PolicyReloader, updates};

const INITIAL_BACKOFF: Duration = Duration::from_millis(250);
const MAX_BACKOFF: Duration = Duration::from_secs(5);

/// The reload subscription's target and stop state, shared with its thread.
#[derive(Default)]
pub(super) struct ReloadSubscription {
    cancel: Mutex<Option<SubscriptionCancel>>,
    stopped: AtomicBool,
    display: Mutex<String>,
}

impl ReloadSubscription {
    /// A compositor restart may return a different display; the next
    /// reconnect follows it.
    pub(super) fn retarget(&self, display: &str) {
        display.clone_into(&mut self.display.lock().unwrap());
    }

    /// Ends the subscription. Safe to call repeatedly.
    pub(super) fn shutdown(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        if let Some(cancel) = self.cancel.lock().unwrap().take() {
            let _ = cancel.cancel();
        }
    }
}

/// Subscription breaks reconnect with backoff until shutdown. The thread
/// resolves the desktop socket itself: the session process environment does
/// not carry the compositor display its children receive.
pub(super) fn thread(
    runtime: PathBuf,
    subscription: Arc<ReloadSubscription>,
    gtk_policy: PolicyReloader,
    updates: Option<updates::Control>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("knave-config-reload".into())
        .spawn(move || serve(runtime, subscription, gtk_policy, updates))
        .expect("configuration reload thread spawns")
}

/// Resolves the desktop socket the way clients do, but with the compositor
/// display known to the session instead of from the environment.
fn subscription_address(runtime: &Path, display: &str) -> PathBuf {
    if let Some(override_path) = env::var_os(SOCKET_ENVIRONMENT_VARIABLE) {
        return override_path.into();
    }
    socket_path_for_display(runtime.as_os_str(), OsStr::new(display))
}

fn serve(
    runtime: PathBuf,
    state: Arc<ReloadSubscription>,
    gtk_policy: PolicyReloader,
    updates: Option<updates::Control>,
) {
    let mut backoff = INITIAL_BACKOFF;
    let mut last_error: Option<String> = None;
    loop {
        if state.stopped.load(Ordering::SeqCst) {
            return;
        }
        let display = state.display.lock().unwrap().clone();
        let socket = subscription_address(&runtime, &display);
        let connection: Result<(), String> = (|| {
            let mut subscription =
                DesktopSubscription::connect_to_path(&socket).map_err(|error| error.to_string())?;
            let cancel = subscription
                .cancel_handle()
                .map_err(|error| error.to_string())?;
            *state.cancel.lock().unwrap() = Some(cancel);
            if state.stopped.load(Ordering::SeqCst) {
                return Ok(());
            }
            loop {
                if matches!(
                    subscription
                        .next_event()
                        .map_err(|error| error.to_string())?,
                    DesktopEvent::ConfigurationReloaded
                ) {
                    match ConfigDocument::at_default_path() {
                        Ok(reloaded) => {
                            if let Some(updates) = &updates {
                                updates.set_enabled(reloaded.config().updates.check);
                            }
                            if let Err(error) =
                                gtk_policy.update(reloaded.config().effective_gtk_button_layout())
                            {
                                eprintln!(
                                    "knave-session: GTK window-controls policy reload failed: {error}; keeping the current policy"
                                );
                            }
                        }
                        Err(error) => eprintln!(
                            "knave-session: configuration reload: {error}; keeping the current GTK policy"
                        ),
                    }
                }
                backoff = INITIAL_BACKOFF;
                last_error = None;
            }
        })();
        *state.cancel.lock().unwrap() = None;
        if state.stopped.load(Ordering::SeqCst) {
            return;
        }
        if let Err(error) = connection {
            let message = format!("desktop subscription unavailable: {error}");
            if last_error.as_ref() != Some(&message) {
                eprintln!("knave-session: configuration reload: {message}");
                last_error = Some(message);
            }
        }
        thread::sleep(backoff);
        backoff = backoff.saturating_mul(2).min(MAX_BACKOFF);
    }
}
