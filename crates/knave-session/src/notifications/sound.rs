//! Bounded, non-blocking playback for freedesktop notification sound hints.
use std::{
    ffi::OsStr,
    fs::OpenOptions,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MAX_SOUND_NAME_BYTES: usize = 128;
const MAX_SOUND_PATH_BYTES: usize = 4096;
const MAX_SOUND_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_QUEUE: usize = 4;
const PLAY_TIMEOUT: Duration = Duration::from_secs(10);
const SOUND_EXTENSIONS: [&str; 4] = ["oga", "ogg", "wav", "flac"];
const SOUND_THEMES: [&str; 2] = ["freedesktop", "default"];

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum SoundRequest {
    File(PathBuf),
    Name(String),
}

pub(super) fn resolve_request(
    sound_file: Option<&str>,
    sound_name: Option<&str>,
) -> Option<SoundRequest> {
    if let Some(file) = sound_file.and_then(validate_sound_file) {
        return Some(SoundRequest::File(file));
    }
    sound_name
        .and_then(validate_sound_name)
        .map(SoundRequest::Name)
}

pub(super) fn validate_sound_name(raw: &str) -> Option<String> {
    let name = raw.trim();
    if name.is_empty()
        || name.len() > MAX_SOUND_NAME_BYTES
        || name.starts_with('.')
        || name.contains("..")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return None;
    }
    Some(name.to_owned())
}

pub(super) fn validate_sound_file(raw: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw.len() > MAX_SOUND_PATH_BYTES || raw.contains('\0') {
        return None;
    }
    let path = if let Some(uri) = raw.strip_prefix("file://") {
        let path = uri.strip_prefix("localhost").unwrap_or(uri);
        if !path.starts_with('/') || path.contains(['?', '#']) {
            return None;
        }
        PathBuf::from(
            percent_encoding::percent_decode_str(path)
                .decode_utf8()
                .ok()?
                .as_ref(),
        )
    } else {
        let path = PathBuf::from(raw);
        if !path.is_absolute() {
            return None;
        }
        path
    };
    if !is_regular_sound_file(&path) {
        return None;
    }
    Some(path)
}

fn is_regular_sound_file(path: &Path) -> bool {
    // O_NONBLOCK prevents FIFOs or device nodes from stalling the notification thread.
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    else {
        return false;
    };
    let Ok(metadata) = file.metadata() else {
        return false;
    };
    metadata.is_file() && metadata.len() <= MAX_SOUND_FILE_BYTES
}

pub(super) fn resolve_theme_sound(name: &str, data_dirs: &[PathBuf]) -> Option<PathBuf> {
    validate_sound_name(name)?;
    for base in data_dirs {
        let sounds = base.join("sounds");
        for theme in SOUND_THEMES {
            let stereo = sounds.join(theme).join("stereo");
            for ext in SOUND_EXTENSIONS {
                let candidate = stereo.join(format!("{name}.{ext}"));
                if is_regular_sound_file(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn xdg_data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/share")))
    {
        dirs.push(home);
    }
    match std::env::var_os("XDG_DATA_DIRS") {
        Some(value) if !value.is_empty() => {
            for dir in std::env::split_paths(&value) {
                if dir.is_absolute() {
                    dirs.push(dir);
                }
            }
        }
        _ => {
            dirs.push(PathBuf::from("/usr/local/share"));
            dirs.push(PathBuf::from("/usr/share"));
        }
    }
    dirs
}

/// Lazily starts a single bounded playback worker on the first sound request.
pub(super) struct SoundPlayer {
    state: Mutex<Option<Worker>>,
    stop: Arc<AtomicBool>,
}

struct Worker {
    tx: mpsc::SyncSender<SoundRequest>,
    thread: Option<JoinHandle<()>>,
}

impl Default for SoundPlayer {
    fn default() -> Self {
        Self {
            state: Mutex::new(None),
            stop: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl SoundPlayer {
    pub fn play(&self, request: SoundRequest) {
        if self.stop.load(Ordering::Relaxed) {
            return;
        }
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_none() {
            let (tx, rx) = mpsc::sync_channel::<SoundRequest>(MAX_QUEUE);
            let stop = Arc::clone(&self.stop);
            match thread::Builder::new()
                .name("knave-notif-snd".into())
                .spawn(move || {
                    let data_dirs = xdg_data_dirs();
                    while let Ok(req) = rx.recv() {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        play_blocking(&req, &data_dirs, &stop);
                    }
                }) {
                Ok(thread) => {
                    *guard = Some(Worker {
                        tx,
                        thread: Some(thread),
                    });
                }
                Err(error) => {
                    eprintln!("knave-notifications: sound worker unavailable: {error}");
                    return;
                }
            }
        }
        if let Some(worker) = guard.as_ref() {
            // Drop excess chimes during notification bursts instead of queueing a backlog.
            let _ = worker.tx.try_send(request);
        }
    }
}

impl Drop for SoundPlayer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let worker = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(mut worker) = worker {
            drop(worker.tx);
            if let Some(thread) = worker.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

fn play_blocking(request: &SoundRequest, data_dirs: &[PathBuf], stop: &AtomicBool) {
    match request {
        SoundRequest::File(path) => {
            if is_regular_sound_file(path) {
                play_file(path, stop);
            }
        }
        SoundRequest::Name(name) => {
            if let Some(path) = resolve_theme_sound(name, data_dirs) {
                play_file(&path, stop);
            } else {
                let _ = run_bounded(
                    "canberra-gtk-play",
                    &[OsStr::new("-i"), OsStr::new(name)],
                    stop,
                );
            }
        }
    }
}

fn play_file(path: &Path, stop: &AtomicBool) {
    if run_bounded("pw-play", &[OsStr::new("--"), path.as_os_str()], stop) {
        return;
    }
    if run_bounded("paplay", &[OsStr::new("--"), path.as_os_str()], stop) {
        return;
    }
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
    {
        let _ = run_bounded("aplay", &[OsStr::new("-q"), path.as_os_str()], stop);
    }
}

fn run_bounded(program: &str, args: &[&OsStr], stop: &AtomicBool) -> bool {
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    wait_child(&mut child, stop, PLAY_TIMEOUT)
}

fn wait_child(child: &mut Child, stop: &AtomicBool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if stop.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_name_rejects_traversal_and_control_characters() {
        for valid in ["message-new-instant", "bell", "dialog_warning", "alert.1"] {
            assert_eq!(validate_sound_name(valid).as_deref(), Some(valid));
        }
        for invalid in [
            "",
            "   ",
            "../bell",
            "a/b",
            ".hidden",
            "bad\nname",
            "a b",
            "foo;bar",
            &"a".repeat(MAX_SOUND_NAME_BYTES + 1),
        ] {
            assert!(validate_sound_name(invalid).is_none(), "{invalid:?}");
        }
    }

    #[test]
    fn sound_file_accepts_regular_files_and_rejects_unsafe_paths() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notify sound.oga");
        std::fs::write(&file, b"OggS").unwrap();
        assert_eq!(
            validate_sound_file(file.to_str().unwrap()),
            Some(file.clone())
        );
        let uri = format!("file://{}", file.display()).replace(' ', "%20");
        assert_eq!(validate_sound_file(&uri), Some(file));

        let fifo = dir.path().join("fifo.oga");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(validate_sound_file(fifo.to_str().unwrap()).is_none());

        for invalid in [
            "",
            "relative.oga",
            "https://example.com/a.oga",
            "file://remote/tmp/a.oga",
            "/tmp/a.oga?query=1",
            "/dev/zero",
            "/does-not-exist.oga",
        ] {
            assert!(validate_sound_file(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn sound_request_prefers_valid_file_and_resolves_xdg_theme() {
        let dir = tempfile::tempdir().unwrap();
        let stereo = dir.path().join("sounds/freedesktop/stereo");
        std::fs::create_dir_all(&stereo).unwrap();
        let themed = stereo.join("message-new-instant.oga");
        std::fs::write(&themed, b"OggS").unwrap();
        let explicit = dir.path().join("custom.wav");
        std::fs::write(&explicit, b"RIFF").unwrap();

        assert_eq!(
            resolve_request(
                Some(explicit.to_str().unwrap()),
                Some("message-new-instant")
            ),
            Some(SoundRequest::File(explicit))
        );
        assert_eq!(
            resolve_request(Some("/does-not-exist.wav"), Some("message-new-instant")),
            Some(SoundRequest::Name("message-new-instant".into()))
        );
        assert_eq!(
            resolve_theme_sound("message-new-instant", &[dir.path().to_path_buf()]),
            Some(themed)
        );
        assert_eq!(resolve_request(None, Some("../escape")), None);
        assert_eq!(resolve_request(None, None), None);
    }
}
