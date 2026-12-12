//! Physical activity updates one deadline. Motion never allocates another timer.
use crate::state::Villain;
use smithay::{
    reexports::{
        calloop::{
            LoopHandle, RegistrationToken,
            timer::{TimeoutAction, Timer},
        },
        wayland_server::{DisplayHandle, Resource, protocol::wl_surface::WlSurface},
    },
    wayland::{
        idle_inhibit::{IdleInhibitHandler, IdleInhibitManagerState},
        idle_notify::{IdleNotifierHandler, IdleNotifierState},
    },
};
use std::time::{Duration, Instant};
pub(crate) struct Idle {
    notifier: IdleNotifierState<Villain>,
    inhibitors: Vec<WlSurface>,
    last: Instant,
    timer: Option<RegistrationToken>,
}
impl Idle {
    pub fn new(display: &DisplayHandle, handle: LoopHandle<'static, Villain>) -> Self {
        IdleInhibitManagerState::new::<Villain>(display);
        Self {
            notifier: IdleNotifierState::new(display, handle),
            inhibitors: vec![],
            last: Instant::now(),
            timer: None,
        }
    }
}
impl IdleNotifierHandler for Villain {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.idle.notifier
    }
}
impl IdleInhibitHandler for Villain {
    fn inhibit(&mut self, surface: WlSurface) {
        self.idle.inhibitors.push(surface);
    }
    fn uninhibit(&mut self, surface: WlSurface) {
        if let Some(i) = self.idle.inhibitors.iter().position(|s| s == &surface) {
            self.idle.inhibitors.swap_remove(i);
        }
    }
}
impl Villain {
    pub(crate) fn activity(&mut self) {
        self.idle.last = Instant::now();
        self.idle.notifier.notify_activity(&self.seat);
    }
    pub(crate) fn update_inhibition(&mut self) {
        self.idle.inhibitors.retain(Resource::is_alive);
        let inhibit = !self.session_lock.active
            && self.idle.inhibitors.iter().any(|s| {
                self.layer_surface_visible(s)
                    || self
                        .window_for_surface(s)
                        .is_some_and(|w| self.space.element_location(&w).is_some())
            });
        if self.idle.notifier.is_inhibited() != inhibit {
            self.idle.notifier.set_is_inhibited(inhibit);
            self.arm_idle();
        }
    }
    pub(crate) fn arm_idle(&mut self) {
        if let Some(token) = self.idle.timer.take() {
            self.loop_handle.remove(token)
        }
        if self.config.idle_lock_seconds == 0
            || self.idle.notifier.is_inhibited()
            || self.session_lock.active
        {
            return;
        }
        let timeout = Duration::from_secs(self.config.idle_lock_seconds.into());
        self.idle.last = Instant::now();
        match self
            .loop_handle
            .insert_source(Timer::from_duration(timeout), move |_, _, state| {
                let remaining = timeout.saturating_sub(state.idle.last.elapsed());
                if !remaining.is_zero() {
                    return TimeoutAction::ToDuration(remaining);
                }
                if !state.session_lock.active
                    && let Err(error) = state.launch_locker()
                {
                    tracing::warn!(%error,"automatic lock unavailable");
                    return TimeoutAction::ToDuration(timeout.max(Duration::from_secs(60)));
                }
                state.idle.timer = None;
                TimeoutAction::Drop
            }) {
            Ok(token) => self.idle.timer = Some(token),
            Err(error) => tracing::error!(%error,"idle timer unavailable"),
        }
    }
}
