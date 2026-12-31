//! Bounded, event-driven focused-application icon resolution.
use super::application::Waker;
use knave_apps::Catalog;
use knave_desktop_api::{DesktopSnapshot, WindowId, WorkspaceId};
use knave_icons::IconLookup;
use knave_ui::UiImage;
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
};

const QUEUE: usize = 1;
const CACHE: usize = 64;
const ICON_SIZE: u32 = 48;
const FALLBACK: &str = "application-x-executable";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Request {
    pub token: u64,
    pub app_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ResultIcon {
    pub token: u64,
    pub app_id: String,
    pub image: Option<UiImage>,
}

pub(super) type Identity = (WindowId, WorkspaceId, String);

pub(super) fn identity_for(
    snapshot: &DesktopSnapshot,
    current: knave_shell_ui::status_bar::CurrentWorkspace<'_>,
) -> Option<Identity> {
    current
        .window(snapshot)
        .map(|w| (w.id, w.workspace, w.app_id.clone()))
}

pub(super) fn request(identity: Option<&Identity>, token: u64) -> Option<Request> {
    identity.map(|(_, _, app_id)| Request {
        token,
        app_id: app_id.clone(),
    })
}

pub(super) fn matches(identity: Option<&Identity>, token: u64, result: &ResultIcon) -> bool {
    token == result.token && identity.is_some_and(|(_, _, app_id)| app_id == &result.app_id)
}

#[derive(Clone, Debug)]
struct QueuedRequest {
    slot: usize,
    request: Request,
}

#[derive(Default)]
struct Completion {
    closed: bool,
    results: Vec<(usize, ResultIcon)>,
}

pub(super) struct Worker {
    jobs: Option<SyncSender<QueuedRequest>>,
    result: Arc<Mutex<Completion>>,
    slot_tokens: Arc<Mutex<Vec<u64>>>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub fn start(waker: Waker) -> Self {
        const MISS_RELOAD_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(30);
        let mut catalog: Option<Option<Catalog>> = None;
        let mut lookup = None;
        let mut fallback: Option<UiImage> = None;
        let mut last_reload: Option<std::time::Instant> = None;
        Self::start_with(waker, move |app_id| {
            if let Some(image) = resolve_specific_icon(&mut catalog, &mut lookup, app_id) {
                return (Some(image), true);
            }
            // Reload desktop entries and icon themes on a miss so newly installed apps
            // pick up their icon without restarting, rate-limited to avoid rescanning
            // the full catalog and theme tree on every focus change to an iconless app.
            let should_reload = last_reload.is_none_or(|t| t.elapsed() >= MISS_RELOAD_COOLDOWN);
            if should_reload {
                last_reload = Some(std::time::Instant::now());
                catalog = Some(Catalog::load().ok());
                lookup = Some(IconLookup::from_process());
                fallback = None;
                if let Some(image) = resolve_specific_icon(&mut catalog, &mut lookup, app_id) {
                    return (Some(image), true);
                }
            }
            let image = fallback
                .get_or_insert_with(|| {
                    let lookup_ref = lookup.get_or_insert_with(IconLookup::from_process);
                    load(lookup_ref, FALLBACK).unwrap_or_else(generic_icon)
                })
                .clone();
            (Some(image), false)
        })
    }

    fn start_with(
        waker: Waker,
        mut resolve: impl FnMut(&str) -> (Option<UiImage>, bool) + Send + 'static,
    ) -> Self {
        let (jobs, receiver) = mpsc::sync_channel::<QueuedRequest>(QUEUE);
        let result = Arc::new(Mutex::new(Completion::default()));
        let results = result.clone();
        let slot_tokens = Arc::new(Mutex::new(Vec::<u64>::new()));
        let active_tokens = slot_tokens.clone();
        let is_current = move |slot: usize, token: u64| {
            active_tokens
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(slot)
                .copied()
                .unwrap_or(0)
                == token
        };
        let thread = thread::spawn(move || {
            let mut cache = HashMap::<String, Option<UiImage>>::new();
            let mut order = VecDeque::<String>::new();
            while let Ok(QueuedRequest { slot, request }) = receiver.recv() {
                if !is_current(slot, request.token) {
                    let completion = results.lock().unwrap_or_else(PoisonError::into_inner);
                    if completion.closed {
                        break;
                    }
                    waker.wake();
                    continue;
                }
                let image = if let Some(image) = cache.get(&request.app_id) {
                    image.clone()
                } else {
                    let (image, cacheable) = resolve(&request.app_id);
                    if !is_current(slot, request.token) {
                        let completion = results.lock().unwrap_or_else(PoisonError::into_inner);
                        if completion.closed {
                            break;
                        }
                        waker.wake();
                        continue;
                    }
                    if cacheable && image.is_some() {
                        while order.len() >= CACHE {
                            if let Some(oldest) = order.pop_front() {
                                cache.remove(&oldest);
                            }
                        }
                        order.push_back(request.app_id.clone());
                        cache.insert(request.app_id.clone(), image.clone());
                    }
                    image
                };
                if !is_current(slot, request.token) {
                    let completion = results.lock().unwrap_or_else(PoisonError::into_inner);
                    if completion.closed {
                        break;
                    }
                    waker.wake();
                    continue;
                }
                let mut completion = results.lock().unwrap_or_else(PoisonError::into_inner);
                if completion.closed {
                    break;
                }
                let entry = ResultIcon {
                    token: request.token,
                    app_id: request.app_id,
                    image,
                };
                if let Some(existing) = completion
                    .results
                    .iter_mut()
                    .find(|(existing_slot, _)| *existing_slot == slot)
                {
                    existing.1 = entry;
                } else {
                    completion.results.push((slot, entry));
                }
                // Retain at most one completed image per slot so consumers cannot accumulate images.
                waker.wake();
            }
        });
        Self {
            jobs: Some(jobs),
            result,
            slot_tokens,
            thread: Some(thread),
        }
    }

    #[cfg(test)]
    pub fn cancel_before(&self, token: u64) {
        self.cancel_slot_before(0, token);
    }

    pub fn cancel_slot_before(&self, slot: usize, token: u64) {
        let mut tokens = self
            .slot_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if tokens.len() <= slot {
            tokens.resize(slot + 1, 0);
        }
        tokens[slot] = token;
    }

    #[cfg(test)]
    pub fn submit(&self, request: Request) -> bool {
        self.submit_slot(0, request)
    }

    pub fn submit_slot(&self, slot: usize, request: Request) -> bool {
        self.jobs
            .as_ref()
            .is_some_and(|jobs| jobs.try_send(QueuedRequest { slot, request }).is_ok())
    }

    #[cfg(test)]
    pub fn take(&self) -> Option<ResultIcon> {
        let mut completion = self.result.lock().unwrap_or_else(PoisonError::into_inner);
        completion
            .results
            .iter()
            .position(|(slot, _)| *slot == 0)
            .map(|index| completion.results.swap_remove(index).1)
    }

    pub fn drain(&self) -> Vec<(usize, ResultIcon)> {
        std::mem::take(
            &mut self
                .result
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .results,
        )
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Serialize shutdown with publication/waking without waiting for I/O.
        {
            let mut completion = self.result.lock().unwrap_or_else(PoisonError::into_inner);
            completion.closed = true;
            completion.results.clear();
            let mut tokens = self
                .slot_tokens
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for token in tokens.iter_mut() {
                *token = token.wrapping_add(1);
            }
        }
        self.jobs.take();
        if let Some(thread) = self.thread.take()
            && thread.is_finished()
        {
            let _ = thread.join();
        }
    }
}

fn resolve_specific_icon(
    catalog: &mut Option<Option<Catalog>>,
    lookup: &mut Option<IconLookup>,
    app_id: &str,
) -> Option<UiImage> {
    let catalog_ref = catalog.get_or_insert_with(|| Catalog::load().ok());
    let icon = catalog_ref
        .as_ref()
        .and_then(|catalog| catalog.running_icon(app_id).map(str::to_owned))
        .filter(|name| !name.is_empty() && name != FALLBACK)?;
    let lookup_ref = lookup.get_or_insert_with(IconLookup::from_process);
    load(lookup_ref, &icon)
}

fn load(lookup: &mut IconLookup, name: &str) -> Option<UiImage> {
    match lookup.load(name, ICON_SIZE) {
        Ok(Some(icon)) => UiImage::from_rgba(icon.width, icon.height, icon.rgba),
        Ok(None) => None,
        Err(error) => {
            eprintln!("knave-shell: {error}");
            None
        }
    }
}

#[cfg(test)]
fn icon_candidates(name: Option<&str>) -> Vec<String> {
    match name.filter(|name| !name.is_empty()) {
        Some(name) if name != FALLBACK => vec![name.to_owned(), FALLBACK.to_owned()],
        _ => vec![FALLBACK.to_owned()],
    }
}

fn generic_icon() -> UiImage {
    const SIZE: u32 = 48;
    let mut pixels = vec![0; (SIZE * SIZE * 4) as usize];
    for y in 8..39 {
        for x in 7..41 {
            let border = x == 7 || x == 40 || y == 8 || y == 38;
            let top_bar = (12..18).contains(&y) && (11..37).contains(&x);
            let screen = (21..34).contains(&y) && (11..37).contains(&x);
            if border || top_bar || screen {
                let color = if border || top_bar {
                    [145, 174, 205, 255]
                } else {
                    [65, 83, 105, 255]
                };
                let offset = ((y * SIZE + x) * 4) as usize;
                pixels[offset..offset + 4].copy_from_slice(&color);
            }
        }
    }
    UiImage::from_rgba(SIZE, SIZE, pixels).expect("valid generic icon raster")
}

#[cfg(test)]
mod tests {
    use super::*;
    use knave_desktop_api::{WindowSummary, WorkspaceSummary};

    fn identity(snapshot: &DesktopSnapshot) -> Option<Identity> {
        identity_for(
            snapshot,
            knave_shell_ui::status_bar::CurrentWorkspace::Focused,
        )
    }

    fn snapshot() -> DesktopSnapshot {
        DesktopSnapshot {
            generation: 1,
            overview_visible: false,
            overview_layout: None,
            workspaces: vec![WorkspaceSummary {
                workspace: WorkspaceId(1),
                number: 1,
                owner: None,
                active: true,
                output: None,
                window_count: 1,
                visible_window_count: 1,
            }],
            windows: vec![WindowSummary {
                pid: None,
                geometry: None,
                id: WindowId(7),
                title: "Editor — 文書 📄".into(),
                app_id: "org.example.Editor".into(),
                workspace: WorkspaceId(1),
                focused: true,
                minimized: false,
                floating: false,
                fullscreen: false,
                maximized: false,
            }],
        }
    }

    #[test]
    fn identity_requires_a_focused_non_minimized_window_on_the_active_workspace() {
        let mut state = snapshot();
        let expected = Some((WindowId(7), WorkspaceId(1), "org.example.Editor".into()));
        assert_eq!(identity(&state), expected);
        state.windows[0].minimized = true;
        assert_eq!(identity(&state), None);
        state.windows[0].minimized = false;
        state.workspaces[0].active = false;
        assert_eq!(identity(&state), None);
        state.workspaces[0].active = true;
        state.windows[0].workspace = WorkspaceId(2);
        assert_eq!(identity(&state), None);
    }

    #[test]
    fn late_results_are_rejected_after_focus_change_or_disconnect() {
        let first = identity(&snapshot()).unwrap();
        let result = ResultIcon {
            token: 3,
            app_id: first.2.clone(),
            image: None,
        };
        assert!(matches(Some(&first), 3, &result));
        assert!(!matches(Some(&first), 4, &result));
        assert!(!matches(None, 3, &result));
        let mut next = snapshot();
        next.windows[0].id = WindowId(8);
        next.windows[0].app_id = "org.example.Other".into();
        assert!(!matches(identity(&next).as_ref(), 4, &result));
    }

    #[test]
    fn empty_app_id_keeps_focus_and_requests_fallback() {
        let mut state = snapshot();
        state.windows[0].app_id.clear();
        let key = identity(&state);
        assert_eq!(
            request(key.as_ref(), 1),
            Some(Request {
                token: 1,
                app_id: String::new()
            })
        );
        assert_eq!(request(None, 2), None);
        assert_eq!(icon_candidates(None), vec![FALLBACK.to_owned()]);
    }

    #[test]
    fn drop_cancels_queued_lookup_and_suppresses_late_results_and_wakes() {
        use std::time::Duration;
        let (wake, wakes) = super::super::channel::sync_channel(1);
        let (started, starts) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let mut worker = Worker::start_with(Waker::new(wake), move |app_id| {
            started.send(app_id.to_owned()).unwrap();
            blocked.recv().unwrap();
            (Some(generic_icon()), false)
        });
        worker.cancel_before(1);
        assert!(worker.submit(Request {
            token: 1,
            app_id: String::new()
        }));
        assert_eq!(starts.recv_timeout(Duration::from_secs(2)).unwrap(), "");
        assert!(worker.submit(Request {
            token: 1,
            app_id: "queued".into()
        }));
        assert!(!worker.submit(Request {
            token: 1,
            app_id: "overflow".into()
        }));
        let completion = worker.result.clone();
        // Retain the handle only to synchronize the test after nonblocking Drop.
        let thread = worker.thread.take().unwrap();
        drop(worker);
        assert!(completion.lock().unwrap().closed);
        release.send(()).unwrap();
        drop(release);
        thread.join().unwrap();
        assert!(starts.try_recv().is_err(), "queued lookup must not run");
        assert!(completion.lock().unwrap().results.is_empty());
        assert!(
            wakes.try_recv().is_err(),
            "shutdown must not wake the old host"
        );
    }

    #[test]
    fn unknown_app_ids_resolve_to_the_generic_icon_candidate() {
        assert_eq!(icon_candidates(None), vec![FALLBACK.to_owned()]);
        assert_eq!(
            icon_candidates(Some("editor-icon")),
            vec!["editor-icon".to_owned(), FALLBACK.to_owned()]
        );
        assert_eq!(icon_candidates(Some("")), vec![FALLBACK.to_owned()]);
        let fallback = generic_icon();
        assert_eq!((fallback.width(), fallback.height()), (48, 48));
    }

    #[test]
    fn fallback_misses_are_not_cached_while_resolved_app_icons_are_cached() {
        use std::{
            sync::atomic::{AtomicUsize, Ordering},
            time::{Duration, Instant},
        };

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = calls.clone();
        let (wake, wakes) = super::super::channel::sync_channel(8);
        let worker = Worker::start_with(Waker::new(wake), move |app_id| {
            let attempt = calls_ref.fetch_add(1, Ordering::AcqRel);
            if app_id == "de.knave.Welcome" && attempt == 0 {
                (Some(generic_icon()), false)
            } else {
                let mut pixels = vec![0; 16 * 16 * 4];
                pixels[3] = 255;
                (UiImage::from_rgba(16, 16, pixels), true)
            }
        });

        for token in 1..=3u64 {
            worker.cancel_before(token);
            assert!(worker.submit(Request {
                token,
                app_id: "de.knave.Welcome".into(),
            }));
            let deadline = Instant::now() + Duration::from_secs(2);
            while wakes.try_recv().is_err() {
                assert!(Instant::now() < deadline, "timed out waiting for wake");
                thread::sleep(Duration::from_millis(5));
            }
            let result = worker.take().expect("result after wake");
            assert_eq!(result.token, token);
            if token == 1 {
                assert_eq!(
                    result.image.as_ref().map(|img| (img.width(), img.height())),
                    Some((48, 48))
                );
            } else {
                assert_eq!(
                    result.image.as_ref().map(|img| (img.width(), img.height())),
                    Some((16, 16))
                );
            }
        }
        // Attempt 0 returned uncacheable fallback; attempt 1 resolved & cached 16x16;
        // token 3 reused the cache without calling the resolver a third time.
        assert_eq!(calls.load(Ordering::Acquire), 2);
    }
}
