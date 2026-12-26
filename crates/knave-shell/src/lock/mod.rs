//! Native lock UI and authentication, hosted in the compositor-owned locker process.

mod fprint;
mod pam;
mod view;
mod wallpaper;

use std::{
    path::Path,
    sync::{Arc, mpsc},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use knave_config::{Config, ConfigDocument, DataDirectories, WallpaperFit, lock::LockConfig};
use knave_ui::{
    DisplayList, ImageFit, UiImage,
    toolkit::{Input, Key},
};
use knave_wayland::session_lock::{SessionLockApp, SessionLockWaker, run_session_lock};
use zeroize::{Zeroize, Zeroizing};

enum AuthEvent {
    Password(Result<(), pam::PamError>),
    Fingerprint(fprint::FprintEvent),
    Backdrop(Option<UiImage>),
}

struct LockScreen {
    config: LockConfig,
    username: String,
    light: bool,
    wallpaper: Option<UiImage>,
    wallpaper_path: Option<String>,
    wallpaper_fit: ImageFit,
    password: Zeroizing<Vec<u8>>,
    pending: bool,
    ready: bool,
    authenticated: bool,
    status: &'static str,
    fingerprint: Option<String>,
    error: bool,
    retry_at: Option<Instant>,
    clock: String,
    date: String,
    waker: Option<SessionLockWaker>,
    sender: mpsc::SyncSender<AuthEvent>,
    receiver: mpsc::Receiver<AuthEvent>,
    stop: Arc<tokio::sync::Notify>,
}

pub fn run() -> Result<(), String> {
    // A broken appearance file must not prevent access to the password prompt.
    let config = match ConfigDocument::for_startup() {
        Ok(document) => document.config().clone(),
        Err(error) => {
            eprintln!("knave-lock: using default appearance: {error}");
            Config::default()
        }
    };
    let wallpaper_path = config.lock.wallpaper.clone().or_else(|| {
        config
            .effective_wallpaper(&DataDirectories::from_environment())
            .map(|wallpaper| wallpaper.image)
    });
    let (sender, receiver) = mpsc::sync_channel(8);
    let mut screen = LockScreen {
        config: config.lock.clone(),
        username: pam::current_username()?,
        light: config.appearance.effective_theme().is_light(),
        wallpaper: None,
        wallpaper_path,
        wallpaper_fit: match (config.lock.wallpaper.is_some(), config.shell.wallpaper.fit) {
            (false, WallpaperFit::Contain) => ImageFit::Contain,
            (false, WallpaperFit::Stretch) => ImageFit::Stretch,
            _ => ImageFit::Cover,
        },
        password: Zeroizing::new(Vec::with_capacity(1024)),
        pending: false,
        ready: false,
        authenticated: false,
        status: "",
        fingerprint: None,
        error: false,
        retry_at: None,
        clock: String::new(),
        date: String::new(),
        waker: None,
        sender,
        receiver,
        stop: Arc::new(tokio::sync::Notify::new()),
    };
    screen.update();
    run_session_lock(Box::new(screen)).map_err(|error| error.to_string())
}

impl Drop for LockScreen {
    fn drop(&mut self) {
        self.stop.notify_one();
    }
}

impl LockScreen {
    fn submit(&mut self) {
        if !self.ready || self.pending || self.retry_at.is_some() || self.password.is_empty() {
            return;
        }
        let Some(waker) = self.waker.clone() else {
            return;
        };
        let bytes = std::mem::replace(&mut self.password, Zeroizing::new(Vec::with_capacity(1024)));
        let password = Zeroizing::new(
            std::str::from_utf8(&bytes)
                .expect("UTF-8 key input")
                .to_owned(),
        );
        let username = self.username.clone();
        let sender = self.sender.clone();
        self.pending = true;
        self.error = false;
        self.status = "";
        if std::thread::Builder::new()
            .name("lock-pam".into())
            .spawn(move || {
                let result = pam::authenticate(&username, password);
                if sender.send(AuthEvent::Password(result)).is_ok() {
                    waker.wake();
                }
            })
            .is_err()
        {
            self.pending = false;
            self.error = true;
            self.status = "Password verification unavailable";
        }
    }
}

impl SessionLockApp for LockScreen {
    fn set_waker(&mut self, waker: SessionLockWaker) {
        self.waker = Some(waker);
    }

    fn locked(&mut self) {
        self.ready = true;
        let Some(waker) = self.waker.clone() else {
            return;
        };
        if let Some(path) = self.wallpaper_path.take() {
            let sender = self.sender.clone();
            let waker = waker.clone();
            let radius = self.config.blur_radius;
            if let Err(error) = std::thread::Builder::new()
                .name("lock-wallpaper".into())
                .spawn(move || {
                    let image = wallpaper::load_backdrop(Path::new(&path), radius);
                    if image.is_none() {
                        eprintln!("knave-lock: could not load wallpaper {path}");
                    }
                    if sender.send(AuthEvent::Backdrop(image)).is_ok() {
                        waker.wake();
                    }
                })
            {
                eprintln!("knave-lock: could not start wallpaper worker: {error}");
            }
        }
        let username = self.username.clone();
        let sender = self.sender.clone();
        let stop = self.stop.clone();
        let _ = std::thread::Builder::new()
            .name("lock-fingerprint".into())
            .spawn(move || {
                fprint::run(username, stop, move |event| {
                    if sender.send(AuthEvent::Fingerprint(event)).is_ok() {
                        waker.wake();
                    }
                });
            });
    }

    fn update(&mut self) -> bool {
        let clock = local_time(&self.config.clock_format);
        let date = local_time("%A, %B %-d");
        let mut changed = self.clock != clock || self.date != date;
        self.clock = clock;
        self.date = date;
        if self.retry_at.is_some_and(|time| Instant::now() >= time) {
            self.retry_at = None;
            changed = true;
        }
        while let Ok(event) = self.receiver.try_recv() {
            changed = true;
            match event {
                AuthEvent::Backdrop(image) => self.wallpaper = image,
                AuthEvent::Password(Ok(()))
                | AuthEvent::Fingerprint(fprint::FprintEvent::Matched) => {
                    self.authenticated = true;
                    self.password.zeroize();
                }
                AuthEvent::Password(Err(error)) => {
                    self.pending = false;
                    self.error = true;
                    self.retry_at = Some(Instant::now() + Duration::from_secs(1));
                    self.status = match error {
                        pam::PamError::Denied => "Incorrect password. Try again.",
                        pam::PamError::MaxTries => "Too many attempts. Wait and try again.",
                        pam::PamError::Unavailable(ref reason) => {
                            eprintln!("knave-lock: {reason}");
                            "Password verification unavailable"
                        }
                    };
                }
                AuthEvent::Fingerprint(fprint::FprintEvent::Ready) => {
                    self.fingerprint = Some("Press Enter or touch the sensor".into())
                }
                AuthEvent::Fingerprint(fprint::FprintEvent::Unavailable) => self.fingerprint = None,
                AuthEvent::Fingerprint(fprint::FprintEvent::Retry { message }) => {
                    self.fingerprint = Some(message);
                }
            }
        }
        changed
    }

    fn update_delay(&self) -> Duration {
        let elapsed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let period = match self.config.clock_format.as_str() {
            "%H:%M" | "%I:%M %p" => 60,
            _ => 1,
        };
        let clock = Duration::from_secs(period - elapsed.as_secs() % period)
            - Duration::from_nanos(u64::from(elapsed.subsec_nanos()));
        self.retry_at.map_or(clock, |retry| {
            clock.min(retry.saturating_duration_since(Instant::now()))
        })
    }

    fn input(&mut self, event: Input) {
        if !self.ready || self.pending || self.authenticated {
            return;
        }
        match event {
            Input::Key {
                key: Key::Enter,
                pressed: true,
                ..
            } => self.submit(),
            Input::Key {
                key: Key::Escape,
                pressed: true,
                ..
            } => {
                self.password.zeroize();
                self.status = "";
                self.error = false;
            }
            Input::Key {
                key: Key::Backspace,
                pressed: true,
                modifiers,
                ..
            } => {
                if modifiers.control {
                    self.password.zeroize();
                } else if let Some(index) =
                    self.password.iter().rposition(|byte| byte & 0xc0 != 0x80)
                {
                    self.password[index..].zeroize();
                    self.password.truncate(index);
                }
            }
            Input::Text(text) => {
                let text = Zeroizing::new(text);
                if self.password.len() + text.len() <= 1024 && !text.chars().any(char::is_control) {
                    self.password.extend_from_slice(text.as_bytes());
                    self.status = "";
                    self.error = false;
                }
            }
            _ => {}
        }
    }

    fn frame(&mut self, size: [f32; 2]) -> DisplayList {
        view::frame(self, size)
    }

    fn should_unlock(&self) -> bool {
        self.authenticated
    }
}

fn local_time(format: &str) -> String {
    use std::ffi::{CStr, CString};
    let Ok(format) = CString::new(format) else {
        return String::new();
    };
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut local = std::mem::MaybeUninit::uninit();
    let local = unsafe { libc::localtime_r(&now, local.as_mut_ptr()) };
    if local.is_null() {
        return String::new();
    }
    let mut output = [0; 256];
    let written =
        unsafe { libc::strftime(output.as_mut_ptr(), output.len(), format.as_ptr(), local) };
    if written == 0 {
        return String::new();
    }
    unsafe { CStr::from_ptr(output.as_ptr()) }
        .to_string_lossy()
        .chars()
        .filter(|character| !character.is_control())
        .collect()
}
