//! The locker gets a private Wayland connection. Losing it never unlocks the session.
use crate::{
    focus::KeyboardFocus,
    overview_render::OverviewRenderElement,
    state::{ClientState, Villain},
};
use smithay::{
    backend::{
        input::{InputTime, KeyState},
        renderer::{
            element::{Kind, surface::render_elements_from_surface_tree},
            gles::GlesRenderer,
        },
    },
    input::keyboard::{GrabStartData, KeyboardGrab, KeyboardInnerHandle, Keycode, ModifiersState},
    output::Output,
    reexports::{
        calloop::{Interest, Mode, PostAction, generic::Generic},
        wayland_server::{DisplayHandle, protocol::wl_output::WlOutput},
    },
    utils::{SERIAL_COUNTER, Serial},
    wayland::session_lock::{
        LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker,
    },
};
use std::{
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    process::{Command, Stdio},
    sync::Arc,
};

pub(crate) struct Lock {
    manager: SessionLockManagerState,
    pub active: bool,
    pub pid: Option<u32>,
    pending: Option<SessionLocker>,
    pub(crate) confirmed: bool,
    waiters: Vec<std::sync::mpsc::Sender<()>>,
    waiting: Vec<Output>,
    pub surfaces: Vec<(Output, LockSurface)>,
}
impl Lock {
    pub fn wait_for_frame(&mut self) -> Option<std::sync::mpsc::Receiver<()>> {
        if self.waiters.len() >= 16 {
            return None;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        if self.confirmed {
            let _ = tx.send(());
        } else {
            self.waiters.push(tx)
        }
        Some(rx)
    }
    pub fn locker_exited(&mut self) {
        self.waiters.clear();
        self.confirmed = false;
        self.pending = None;
        self.waiting.clear();
        self.surfaces.clear();
    }
    pub fn new(handle: &DisplayHandle) -> Self {
        Self {
            manager: SessionLockManagerState::new::<Villain, _>(handle, |client| {
                client
                    .get_data::<ClientState>()
                    .is_some_and(|c| c.locker && c.security_context.is_none())
            }),
            active: false,
            pid: None,
            pending: None,
            confirmed: false,
            waiters: vec![],
            waiting: vec![],
            surfaces: vec![],
        }
    }
    /// Follow a display change. A new display must show the lock before a
    /// pending lock is confirmed; a removed one no longer holds it up.
    pub(crate) fn outputs_changed(&mut self, added: &[Output], removed: &[Output]) {
        self.surfaces
            .retain(|(output, _)| !removed.contains(output));
        if self.pending.is_some() {
            self.waiting.extend_from_slice(added);
        }
        for output in removed {
            self.presented(output);
        }
    }
    pub fn presented(&mut self, output: &Output) {
        self.waiting.retain(|o| o != output);
        if self.waiting.is_empty()
            && let Some(lock) = self.pending.take()
        {
            lock.lock();
            tracing::info!("session locked");
            self.confirmed = true;
            for tx in self.waiters.drain(..) {
                let _ = tx.send(());
            }
        }
    }
    pub fn elements(
        &self,
        renderer: &mut GlesRenderer,
        output: &Output,
        location: (i32, i32),
        scale: f64,
    ) -> Vec<OverviewRenderElement> {
        let Some((_, surface)) = self.surfaces.iter().find(|(o, s)| o == output && s.alive())
        else {
            return vec![];
        };
        render_elements_from_surface_tree(
            renderer,
            surface.wl_surface(),
            location,
            scale,
            1.0,
            Kind::Unspecified,
        )
    }
}
fn marker() -> std::io::Result<std::path::PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .ok_or_else(|| std::io::Error::other("missing runtime directory"))?;
    Ok(std::path::PathBuf::from(runtime)
        .join("knave")
        .join(format!("locked-{}", std::process::id())))
}
impl Villain {
    pub(crate) fn launch_locker(&mut self) -> std::io::Result<()> {
        self.reap_children();
        if self.session_lock.pid.is_some() {
            return Ok(());
        }
        let (server, client) = UnixStream::pair()?;
        self.display_handle.insert_client(
            server,
            Arc::new(ClientState {
                locker: true,
                ..Default::default()
            }),
        )?;
        // Locking must still work after an update replaces the executable on disk.
        let mut command = Command::new("/proc/self/exe");
        crate::unrestrict_application_egl(&mut command);
        let child = command
            .arg("lock")
            .envs(self.application_environment())
            .env("WAYLAND_SOCKET", "0")
            .stdin(Stdio::from(std::os::fd::OwnedFd::from(client)))
            .spawn()?;
        tracing::info!(pid = child.id(), "started the lock screen");
        let pid = child.id();
        self.session_lock.pid = Some(pid);
        self.children.push((self.active_workspace, child));
        self.watch_locker_exit(pid);
        if !self.session_lock.active {
            self.shield_desktop();
        }
        Ok(())
    }

    fn watch_locker_exit(&mut self, pid: u32) {
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::c_int, 0) };
        if fd < 0 {
            let error = std::io::Error::last_os_error();
            tracing::warn!(pid, %error, "could not watch lock screen exit via pidfd");
            return;
        }
        let pidfd = unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) };
        if let Err(error) = self.loop_handle.insert_source(
            Generic::new(pidfd, Interest::READ, Mode::OneShot),
            |_, _, state| {
                // Reap immediately on locker death so the compositor clears stale pixels to black.
                state.reap_children();
                if state.session_lock.active {
                    state.request_repaint();
                }
                Ok(PostAction::Remove)
            },
        ) {
            tracing::warn!(pid, %error, "could not register lock screen exit watcher");
        }
    }

    /// Resize lock surfaces to their outputs and keep one of them focused, so
    /// removing a display never leaves the password prompt without a keyboard.
    pub(crate) fn fit_lock_surfaces(&mut self) {
        self.session_lock.surfaces.retain(|(_, s)| s.alive());
        for (output, surface) in &self.session_lock.surfaces {
            let Some(geometry) = self.space.output_geometry(output) else {
                continue;
            };
            let size = Some((geometry.size.w as u32, geometry.size.h as u32).into());
            if surface.with_pending_state(|s| std::mem::replace(&mut s.size, size) != size) {
                surface.send_configure();
            }
        }
        let focused = self.keyboard.current_focus();
        let mut surfaces = self
            .session_lock
            .surfaces
            .iter()
            .map(|(_, s)| KeyboardFocus::Wayland(s.wl_surface().clone()));
        if self.session_lock.active
            && !surfaces.clone().any(|surface| Some(surface) == focused)
            && let Some(next) = surfaces.next()
        {
            self.keyboard
                .clone()
                .set_focus(self, Some(next), SERIAL_COUNTER.next_serial());
        }
    }

    fn shield_desktop(&mut self) {
        // Never restart into an unlocked desktop if the compositor dies.
        if let Err(error) = marker()
            .and_then(|path| std::fs::File::create_new(path).map(|_| ()))
            .or_else(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    Ok(())
                } else {
                    Err(e)
                }
            })
        {
            tracing::error!(%error,"could not protect locked session restart");
            self.loop_signal.stop();
            return;
        }
        self.session_lock.active = true;
        self.arm_idle();
        self.session_lock.surfaces.clear();
        self.pending_modifier = None;
        self.cancel_swipe(0);
        self.cancel_workspace_motion();
        self.cancel_touch();
        self.cancel_tablet_tools();
        crate::screenshot::cancel(self, false);
        self.release_pointer_buttons();
        crate::virtual_keyboard::restore_seat_keymap(self);
        let kb = self.keyboard.clone();
        let serial = SERIAL_COUNTER.next_serial();
        kb.unset_grab(self);
        kb.set_focus(self, None, serial);
        kb.set_grab(self, LockGrab(GrabStartData { focus: None }), serial);
        self.request_repaint();
    }
}
impl SessionLockHandler for Villain {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.session_lock.manager
    }
    fn lock(&mut self, confirmation: SessionLocker) {
        if self.session_lock.pending.is_some()
            || self.session_lock.surfaces.iter().any(|(_, s)| s.alive())
        {
            return;
        }
        self.session_lock.pending = Some(confirmation);
        self.session_lock.waiting = self.space.outputs().cloned().collect();
        self.request_repaint();
    }
    fn unlock(&mut self) {
        tracing::info!("session unlocked");
        self.session_lock.confirmed = false;
        self.session_lock.active = false;
        self.arm_idle();
        if let Err(error) = marker().and_then(std::fs::remove_file) {
            tracing::warn!(%error,"could not clear lock marker");
        }
        self.session_lock.surfaces.clear();
        self.keyboard.clone().unset_grab(self);
        self.restore_active_workspace_focus();
        self.refresh_pointer(0);
        self.request_repaint();
    }
    fn new_surface(&mut self, surface: LockSurface, resource: WlOutput) {
        let Some(output) = Output::from_resource(&resource) else {
            return;
        };
        let Some(geometry) = self.space.output_geometry(&output) else {
            return;
        };
        surface.with_pending_state(|s| {
            s.size = Some((geometry.size.w as u32, geometry.size.h as u32).into())
        });
        let focus = KeyboardFocus::Wayland(surface.wl_surface().clone());
        self.session_lock.surfaces.push((output, surface));
        self.keyboard
            .clone()
            .set_focus(self, Some(focus), SERIAL_COUNTER.next_serial());
        self.request_repaint();
    }
}
struct LockGrab(GrabStartData<Villain>);
impl KeyboardGrab<Villain> for LockGrab {
    fn input(
        &mut self,
        data: &mut Villain,
        handle: &mut KeyboardInnerHandle<'_, Villain>,
        code: Keycode,
        state: KeyState,
        mods: Option<ModifiersState>,
        serial: Serial,
        time: InputTime,
    ) {
        handle.input(data, code, state, mods, serial, time);
    }
    fn set_focus(
        &mut self,
        data: &mut Villain,
        handle: &mut KeyboardInnerHandle<'_, Villain>,
        focus: Option<KeyboardFocus>,
        serial: Serial,
    ) {
        if data.session_lock.surfaces.iter().any(|(_, s)| {
            s.alive() && focus == Some(KeyboardFocus::Wayland(s.wl_surface().clone()))
        }) {
            handle.set_focus(data, focus, serial)
        }
    }
    fn start_data(&self) -> &GrabStartData<Villain> {
        &self.0
    }
    fn unset(&mut self, _: &mut Villain) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::wayland_server::Display;

    #[test]
    fn locker_failure_cancels_waiters_without_unlocking() {
        let display = Display::<Villain>::new().unwrap();
        let mut lock = Lock::new(&display.handle());
        lock.active = true;
        let pending = lock.wait_for_frame().unwrap();
        assert!(matches!(
            pending.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        lock.locker_exited();
        assert!(lock.active);
        assert!(matches!(
            pending.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
        lock.confirmed = true;
        assert_eq!(lock.wait_for_frame().unwrap().try_recv(), Ok(()));
    }
}
