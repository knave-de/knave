//! `wp_security_context_v1` support and privileged-global access policy.
//!
//! Sandboxed clients connect through listener sockets created by a trusted
//! runner (such as Flatpak). They retain normal windowing and input protocols
//! while losing access to compositor-wide privileged globals.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use smithay::{
    reexports::wayland_server::{Client, DisplayHandle, backend::ClientId},
    wayland::security_context::{
        SecurityContext, SecurityContextHandler, SecurityContextListenerSource,
        SecurityContextState,
    },
};

use crate::state::{ClientState, Villain};

/// Upper bound on live sandbox listener sockets created by a single client.
const MAX_CONTEXTS_PER_CLIENT: usize = 32;

pub(crate) struct SecurityContextTracker {
    _state: SecurityContextState,
    /// Number of active listener sources created by each trusted client.
    active_per_creator: Arc<Mutex<HashMap<ClientId, usize>>>,
}

impl SecurityContextTracker {
    pub(crate) fn new(display: &DisplayHandle) -> Self {
        Self {
            _state: SecurityContextState::new::<Villain, _>(display, is_untrusted_allowed),
            active_per_creator: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

/// Returns `true` when `client` connected through a `wp_security_context_v1` listener.
pub(crate) fn is_sandboxed(client: &Client) -> bool {
    client
        .get_data::<ClientState>()
        .is_some_and(|data| data.security_context.is_some())
}

/// Filter for privileged globals that must never be exposed to sandboxed clients.
pub(crate) fn is_untrusted_allowed(client: &Client) -> bool {
    !is_sandboxed(client)
}

struct ActiveCreatorGuard {
    counts: Arc<Mutex<HashMap<ClientId, usize>>>,
    creator: ClientId,
}

impl Drop for ActiveCreatorGuard {
    fn drop(&mut self) {
        let mut counts = self.counts.lock().unwrap();
        if let Some(count) = counts.get_mut(&self.creator) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.remove(&self.creator);
            }
        }
    }
}

impl SecurityContextHandler for Villain {
    fn context_created(&mut self, source: SecurityContextListenerSource, context: SecurityContext) {
        let creator = context.creator_client_id.clone();
        {
            let mut counts = self.security_context.active_per_creator.lock().unwrap();
            let count = counts.entry(creator.clone()).or_insert(0);
            if *count >= MAX_CONTEXTS_PER_CLIENT {
                tracing::warn!(
                    ?creator,
                    app_id = ?context.app_id,
                    "refusing security context listener above per-client limit"
                );
                return;
            }
            *count += 1;
        }
        let guard = ActiveCreatorGuard {
            counts: Arc::clone(&self.security_context.active_per_creator),
            creator,
        };
        let result = self
            .loop_handle
            .insert_source(source, move |client_stream, _, state| {
                let _keep_alive = &guard;
                let data = Arc::new(ClientState {
                    security_context: Some(context.clone()),
                    ..Default::default()
                });
                if let Err(error) = state.display_handle.insert_client(client_stream, data) {
                    tracing::warn!(
                        %error,
                        app_id = ?context.app_id,
                        "could not accept sandboxed Wayland client"
                    );
                }
            });
        if let Err(error) = result {
            tracing::warn!(%error, "could not register security context listener");
        }
    }
}
