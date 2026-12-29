//! Event-driven JSON-lines server for Knave’s desktop contract.

mod subscriptions;
use subscriptions::{Frame, SubscriberQueue, Subscriptions};

use std::{
    cell::Cell,
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::{
            fs::FileTypeExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};

use base64::Engine;
use knave_desktop_api::{
    DesktopCommand, DesktopError, DesktopErrorCode, DesktopEvent, DesktopQuery, DesktopRequest,
    DesktopResponse, DesktopSnapshot, OverviewPane, WorkspaceId, WorkspacePreview,
    socket_path_for_display,
};
use smithay::reexports::calloop::{
    EventLoop, EventSource, Interest, LoopHandle, Mode, Poll, PostAction, Readiness,
    RegistrationToken, Token, TokenFactory,
    generic::Generic,
    timer::{TimeoutAction, Timer},
};

use crate::{
    dispatch::{Dispatch, DispatchError},
    state::Villain,
};

const MAX_REQUEST_CLIENTS: usize = 32;
const MAX_SUBSCRIBERS: usize = 64;
const MAX_OVERFLOW_CLIENTS: usize = 16;
const MAX_ACCEPT_PER_DISPATCH: usize = 32;
const MAX_REQUESTS_PER_DISPATCH: usize = 16;
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const OVERFLOW_TIMEOUT: Duration = Duration::from_millis(250);
const MAX_REQUEST_BYTES: usize = 64 * 1024;
const OVERFLOW_READ_LIMIT: usize = 512;

struct SharedStream(Rc<UnixStream>);

impl AsFd for SharedStream {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

struct DynamicSocket {
    inner: Generic<SharedStream>,
    desired_interest: Rc<Cell<Interest>>,
}

impl EventSource for DynamicSocket {
    type Event = Readiness;
    type Metadata = <Generic<SharedStream> as EventSource>::Metadata;
    type Ret = io::Result<PostAction>;
    type Error = io::Error;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        callback: F,
    ) -> Result<PostAction, Self::Error>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        self.inner.process_events(readiness, token, callback)
    }

    fn register(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> smithay::reexports::calloop::Result<()> {
        self.inner.interest = self.desired_interest.get();
        self.inner.register(poll, token_factory)
    }

    fn reregister(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> smithay::reexports::calloop::Result<()> {
        self.inner.interest = self.desired_interest.get();
        self.inner.reregister(poll, token_factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> smithay::reexports::calloop::Result<()> {
        self.inner.unregister(poll)
    }
}

struct RequestClient {
    read_buf: Vec<u8>,
    eof: bool,
    write_pending: Option<(Vec<u8>, usize)>,
    close_after_write: bool,
    pending_lock: Option<(mpsc::Receiver<()>, Instant)>,
    deadline: Instant,
}

impl RequestClient {
    fn new(now: Instant) -> Self {
        Self {
            read_buf: Vec::new(),
            eof: false,
            write_pending: None,
            close_after_write: false,
            pending_lock: None,
            deadline: now + IO_TIMEOUT,
        }
    }

    fn interest(&self) -> Interest {
        let readable = !self.close_after_write && !self.eof;
        let writable = self.write_pending.is_some()
            || (!self.close_after_write
                && self.pending_lock.is_none()
                && !matches!(self.line_state(), LineState::NeedMore));
        Interest { readable, writable }
    }

    fn line_state(&self) -> LineState {
        next_line_state(&self.read_buf, self.eof)
    }

    fn active_deadline(&self) -> Instant {
        self.pending_lock
            .as_ref()
            .map_or(self.deadline, |(_, lock_deadline)| *lock_deadline)
    }
}

struct OverflowClient {
    read_buf: Vec<u8>,
    eof: bool,
    write_pending: Option<(Vec<u8>, usize)>,
    deadline: Instant,
}

impl OverflowClient {
    fn new(now: Instant) -> Self {
        Self {
            read_buf: Vec::new(),
            eof: false,
            write_pending: None,
            deadline: now + OVERFLOW_TIMEOUT,
        }
    }

    fn interest(&self) -> Interest {
        Interest {
            readable: self.write_pending.is_none() && !self.eof,
            writable: self.write_pending.is_some(),
        }
    }
}

struct SubscriberClient {
    queue: SubscriberQueue,
    write_deadline: Option<Instant>,
}

impl SubscriberClient {
    fn interest(&self) -> Interest {
        Interest {
            readable: true,
            writable: self.queue.has_pending(),
        }
    }
}

enum ClientKind {
    Request(RequestClient),
    Overflow(OverflowClient),
    Subscriber(SubscriberClient),
}

#[derive(Clone, Copy)]
enum PublishKind {
    Snapshot,
    Event,
    ShortcutEvent,
}

impl ClientKind {
    fn interest(&self) -> Interest {
        match self {
            Self::Request(client) => client.interest(),
            Self::Overflow(client) => client.interest(),
            Self::Subscriber(client) => client.interest(),
        }
    }

    fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Request(client) => Some(client.active_deadline()),
            Self::Overflow(client) => Some(client.deadline),
            Self::Subscriber(client) => client.write_deadline,
        }
    }
}

struct ClientEntry {
    stream: Rc<UnixStream>,
    token: RegistrationToken,
    desired_interest: Rc<Cell<Interest>>,
    kind: ClientKind,
}

pub struct IpcServer {
    path: PathBuf,
    subscriptions: Subscriptions,
    clients: BTreeMap<u64, ClientEntry>,
    next_client: u64,
    handle: LoopHandle<'static, Villain>,
    listener: RegistrationToken,
    deadline_timer: Option<(RegistrationToken, Instant)>,
}

impl IpcServer {
    pub(crate) fn has_snapshot(&self) -> bool {
        self.subscriptions.snapshot.is_some()
    }

    pub(crate) fn snapshot(&self) -> Option<DesktopSnapshot> {
        self.subscriptions.snapshot.clone()
    }

    pub(crate) fn publish_snapshot(&mut self, snapshot: DesktopSnapshot) {
        let Some(frame) = self.subscriptions.prepare_snapshot(snapshot) else {
            return;
        };
        self.broadcast_subscriber_frame(frame, PublishKind::Snapshot);
    }

    pub(crate) fn publish_event(&mut self, event: DesktopEvent) {
        if !self.has_subscribers() {
            return;
        }
        let (frame, is_shortcut) = self.subscriptions.prepare_event(event);
        let kind = if is_shortcut {
            PublishKind::ShortcutEvent
        } else {
            PublishKind::Event
        };
        self.broadcast_subscriber_frame(frame, kind);
    }

    fn has_subscribers(&self) -> bool {
        self.clients
            .values()
            .any(|entry| matches!(entry.kind, ClientKind::Subscriber(_)))
    }

    fn counts(&self) -> (usize, usize, usize) {
        let mut requests = 0;
        let mut overflow = 0;
        let mut subscribers = 0;
        for entry in self.clients.values() {
            match entry.kind {
                ClientKind::Request(_) => requests += 1,
                ClientKind::Overflow(_) => overflow += 1,
                ClientKind::Subscriber(_) => subscribers += 1,
            }
        }
        (requests, overflow, subscribers)
    }

    fn broadcast_subscriber_frame(&mut self, frame: Frame, kind: PublishKind) {
        let now = Instant::now();
        let mut removed = Vec::new();
        for (&id, entry) in &mut self.clients {
            let ClientKind::Subscriber(sub) = &mut entry.kind else {
                continue;
            };
            match kind {
                PublishKind::Snapshot => sub.queue.push_snapshot(frame.clone()),
                PublishKind::Event => sub.queue.push_event(frame.clone()),
                PublishKind::ShortcutEvent => sub.queue.push_shortcut_event(frame.clone()),
            }
            let old_interest = entry.desired_interest.get();
            match sub.queue.flush(&entry.stream) {
                Ok(true) => {
                    sub.write_deadline.get_or_insert(now + IO_TIMEOUT);
                }
                Ok(false) => {
                    sub.write_deadline = None;
                }
                Err(error) => {
                    tracing::debug!(%error, "desktop subscription write failed");
                    removed.push(id);
                    continue;
                }
            }
            let new_interest = entry.kind.interest();
            if !same_interest(new_interest, old_interest) {
                entry.desired_interest.set(new_interest);
                let _ = self.handle.update(&entry.token);
            }
        }
        for id in removed {
            self.remove_external_client(id);
        }
        self.sync_deadline_timer();
    }

    pub(crate) fn poll_lock_waiters(&mut self) {
        let now = Instant::now();
        let mut removed = Vec::new();
        for (&id, entry) in &mut self.clients {
            let ClientKind::Request(req) = &mut entry.kind else {
                continue;
            };
            let Some((receiver, _)) = &req.pending_lock else {
                continue;
            };
            let response = match receiver.try_recv() {
                Ok(()) => DesktopResponse::Ok,
                Err(mpsc::TryRecvError::Empty) => continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    dispatch_error(DispatchError::Interaction("session lock not confirmed"))
                }
            };
            req.pending_lock = None;
            req.deadline = now + IO_TIMEOUT;
            enqueue_response(req, &response);
            let old_interest = entry.desired_interest.get();
            match flush_pending_bytes(&entry.stream, &mut req.write_pending) {
                Ok(_) => {}
                Err(_) => {
                    removed.push(id);
                    continue;
                }
            }
            let new_interest = entry.kind.interest();
            if !same_interest(new_interest, old_interest) {
                entry.desired_interest.set(new_interest);
                let _ = self.handle.update(&entry.token);
            }
        }
        for id in removed {
            self.remove_external_client(id);
        }
        self.sync_deadline_timer();
    }

    fn sweep_deadlines(&mut self) {
        let now = Instant::now();
        let mut removed = Vec::new();
        for (&id, entry) in &mut self.clients {
            match &mut entry.kind {
                ClientKind::Subscriber(sub) => {
                    if sub.write_deadline.is_some_and(|deadline| deadline <= now) {
                        tracing::debug!("desktop subscription write stalled; closing");
                        removed.push(id);
                    }
                }
                ClientKind::Overflow(ov) => {
                    if ov.deadline <= now {
                        removed.push(id);
                    }
                }
                ClientKind::Request(req) => {
                    if req
                        .pending_lock
                        .as_ref()
                        .is_some_and(|(_, deadline)| *deadline <= now)
                    {
                        req.pending_lock = None;
                        req.deadline = now + IO_TIMEOUT;
                        let response = dispatch_error(DispatchError::Interaction(
                            "session lock not confirmed",
                        ));
                        enqueue_response(req, &response);
                        let old_interest = entry.desired_interest.get();
                        if flush_pending_bytes(&entry.stream, &mut req.write_pending).is_err() {
                            removed.push(id);
                            continue;
                        }
                        let new_interest = entry.kind.interest();
                        if !same_interest(new_interest, old_interest) {
                            entry.desired_interest.set(new_interest);
                            let _ = self.handle.update(&entry.token);
                        }
                    } else if req.deadline <= now {
                        removed.push(id);
                    }
                }
            }
        }
        for id in removed {
            self.remove_external_client(id);
        }
        self.sync_deadline_timer();
    }

    fn sync_deadline_timer(&mut self) {
        let earliest = self
            .clients
            .values()
            .filter_map(|entry| entry.kind.deadline())
            .min();
        match (self.deadline_timer, earliest) {
            (None, None) => {}
            (Some((token, _)), None) => {
                self.deadline_timer = None;
                self.handle.remove(token);
            }
            (Some((_, current)), Some(target)) if current == target => {}
            (existing, Some(target)) => {
                if let Some((token, _)) = existing {
                    self.deadline_timer = None;
                    self.handle.remove(token);
                }
                match self.handle.insert_source(
                    Timer::from_deadline(target),
                    |_, _, state: &mut Villain| {
                        state.ipc_server.deadline_timer = None;
                        state.ipc_server.sweep_deadlines();
                        TimeoutAction::Drop
                    },
                ) {
                    Ok(token) => self.deadline_timer = Some((token, target)),
                    Err(error) => tracing::warn!(%error, "could not schedule IPC deadline timer"),
                }
            }
        }
    }

    fn insert_client(&mut self, stream: UnixStream, kind: ClientKind) -> Result<(), io::Error> {
        let id = self.next_client;
        self.next_client = self.next_client.wrapping_add(1);
        let stream = Rc::new(stream);
        let initial_interest = kind.interest();
        let desired_interest = Rc::new(Cell::new(initial_interest));
        let source = DynamicSocket {
            inner: Generic::new(
                SharedStream(Rc::clone(&stream)),
                initial_interest,
                Mode::Level,
            ),
            desired_interest: Rc::clone(&desired_interest),
        };
        let token = self
            .handle
            .insert_source(source, move |readiness, _, state| {
                Ok(handle_client_event(state, id, readiness))
            })
            .map_err(|error| io::Error::other(error.error))?;
        self.clients.insert(
            id,
            ClientEntry {
                stream,
                token,
                desired_interest,
                kind,
            },
        );
        Ok(())
    }

    fn remove_external_client(&mut self, id: u64) {
        if let Some(entry) = self.clients.remove(&id) {
            self.handle.remove(entry.token);
        }
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.handle.remove(self.listener);
        if let Some((token, _)) = self.deadline_timer.take() {
            self.handle.remove(token);
        }
        for (_, entry) in std::mem::take(&mut self.clients) {
            self.handle.remove(entry.token);
        }
        remove_socket(&self.path);
    }
}

pub fn init(
    event_loop: &mut EventLoop<'static, Villain>,
    display: &OsStr,
) -> Result<IpcServer, Box<dyn std::error::Error>> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is not set")
    })?;
    let path = socket_path_for_display(runtime.as_ref(), display);
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::other(format!("desktop socket has no parent: {}", path.display()))
    })?;
    fs::create_dir_all(parent)?;
    let mut parent_permissions = fs::metadata(parent)?.permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut parent_permissions, 0o700);
    fs::set_permissions(parent, parent_permissions)?;
    remove_stale_socket(&path)?;

    let listener = UnixListener::bind(&path)?;
    let mut permissions = fs::metadata(&path)?.permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o600);
    fs::set_permissions(&path, permissions)?;

    listener.set_nonblocking(true)?;
    let listener_token = event_loop.handle().insert_source(
        Generic::new(listener, Interest::READ, Mode::Level),
        |_, listener, state| {
            accept_connections(listener, state);
            Ok(PostAction::Continue)
        },
    )?;
    tracing::info!(path = %path.display(), "Knave desktop IPC listening");
    Ok(IpcServer {
        path,
        subscriptions: Subscriptions::default(),
        clients: BTreeMap::new(),
        next_client: 0,
        handle: event_loop.handle(),
        listener: listener_token,
        deadline_timer: None,
    })
}

fn accept_connections(listener: &UnixListener, state: &mut Villain) {
    let now = Instant::now();
    let (mut request_count, mut overflow_count, _) = state.ipc_server.counts();
    let mut warned_overflow = false;
    let mut warned_drop = false;

    // Limit accepts per callback so a connection flood cannot starve rendering.
    for _ in 0..MAX_ACCEPT_PER_DISPATCH {
        let (stream, _) = match listener.accept() {
            Ok(client) => client,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => {
                tracing::warn!(%error, "desktop IPC accept failed");
                break;
            }
        };
        if let Err(error) = stream.set_nonblocking(true) {
            tracing::warn!(%error, "could not configure desktop IPC client");
            continue;
        }
        let kind = if request_count < MAX_REQUEST_CLIENTS {
            request_count += 1;
            ClientKind::Request(RequestClient::new(now))
        } else if overflow_count < MAX_OVERFLOW_CLIENTS {
            overflow_count += 1;
            if !warned_overflow {
                tracing::warn!(
                    max_request_clients = MAX_REQUEST_CLIENTS,
                    "desktop IPC request client limit reached; rejecting excess connections"
                );
                warned_overflow = true;
            }
            ClientKind::Overflow(OverflowClient::new(now))
        } else {
            if !warned_drop {
                tracing::warn!(
                    max_request_clients = MAX_REQUEST_CLIENTS,
                    max_overflow_clients = MAX_OVERFLOW_CLIENTS,
                    "desktop IPC overflow queue full; dropping connection"
                );
                warned_drop = true;
            }
            continue;
        };
        if let Err(error) = state.ipc_server.insert_client(stream, kind) {
            tracing::warn!(%error, "could not register desktop IPC client");
        }
    }
    state.ipc_server.sync_deadline_timer();
}

fn handle_client_event(state: &mut Villain, id: u64, readiness: Readiness) -> PostAction {
    let Some(old_interest) = state
        .ipc_server
        .clients
        .get(&id)
        .map(|entry| entry.desired_interest.get())
    else {
        return PostAction::Remove;
    };

    let remove_self = match state.ipc_server.clients.get(&id).map(|entry| &entry.kind) {
        Some(ClientKind::Subscriber(_)) => handle_subscriber_io(state, id, readiness),
        Some(ClientKind::Overflow(_)) => handle_overflow_io(state, id, readiness),
        Some(ClientKind::Request(_)) => handle_request_io(state, id, readiness),
        None => true,
    };

    if remove_self {
        if let Some(entry) = state.ipc_server.clients.remove(&id) {
            drain_unread(&entry.stream);
        }
        state.ipc_server.sync_deadline_timer();
        return PostAction::Remove;
    }

    state.ipc_server.sync_deadline_timer();
    let Some(entry) = state.ipc_server.clients.get_mut(&id) else {
        return PostAction::Remove;
    };
    let new_interest = entry.kind.interest();
    if !same_interest(new_interest, old_interest) {
        entry.desired_interest.set(new_interest);
        PostAction::Reregister
    } else {
        PostAction::Continue
    }
}

fn handle_subscriber_io(state: &mut Villain, id: u64, readiness: Readiness) -> bool {
    let Some(entry) = state.ipc_server.clients.get_mut(&id) else {
        return true;
    };
    let ClientKind::Subscriber(sub) = &mut entry.kind else {
        return true;
    };
    if readiness.error {
        return true;
    }
    if readiness.readable {
        let mut byte = [0u8; 1];
        match (&*entry.stream).read(&mut byte) {
            Ok(0) | Ok(_) => return true,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => return true,
        }
    }
    if readiness.writable || sub.queue.has_pending() {
        match sub.queue.flush(&entry.stream) {
            Ok(true) => {
                sub.write_deadline
                    .get_or_insert_with(|| Instant::now() + IO_TIMEOUT);
            }
            Ok(false) => {
                sub.write_deadline = None;
            }
            Err(error) => {
                tracing::debug!(%error, "desktop subscription ended");
                return true;
            }
        }
    }
    false
}

fn handle_overflow_io(state: &mut Villain, id: u64, readiness: Readiness) -> bool {
    let Some(entry) = state.ipc_server.clients.get_mut(&id) else {
        return true;
    };
    let ClientKind::Overflow(ov) = &mut entry.kind else {
        return true;
    };
    if readiness.readable && !ov.eof && ov.write_pending.is_none() {
        match read_into_buf(&entry.stream, &mut ov.read_buf, OVERFLOW_READ_LIMIT) {
            ReadOutcome::Fatal => return true,
            ReadOutcome::Eof => ov.eof = true,
            ReadOutcome::Progress => {}
        }
    }
    if ov.write_pending.is_none() {
        let ready_to_reply = ov.read_buf.contains(&b'\n')
            || ov.read_buf.len() >= OVERFLOW_READ_LIMIT
            || (ov.eof && !ov.read_buf.is_empty());
        if ready_to_reply {
            ov.write_pending = Some((
                encode_response(&unavailable_response(
                    "desktop IPC client limit reached".into(),
                )),
                0,
            ));
            ov.deadline = Instant::now() + OVERFLOW_TIMEOUT;
        } else if ov.eof {
            return true;
        }
    }
    if ov.write_pending.is_some() {
        match flush_pending_bytes(&entry.stream, &mut ov.write_pending) {
            Ok(false) | Err(_) => return true,
            Ok(true) => {}
        }
    }
    false
}

fn handle_request_io(state: &mut Villain, id: u64, readiness: Readiness) -> bool {
    {
        let Some(entry) = state.ipc_server.clients.get_mut(&id) else {
            return true;
        };
        let ClientKind::Request(req) = &mut entry.kind else {
            return true;
        };
        if readiness.readable && !req.close_after_write && !req.eof {
            match read_into_buf(&entry.stream, &mut req.read_buf, MAX_REQUEST_BYTES + 1) {
                ReadOutcome::Fatal => return true,
                ReadOutcome::Eof => req.eof = true,
                ReadOutcome::Progress => {}
            }
        }
        if req.write_pending.is_some() {
            match flush_pending_bytes(&entry.stream, &mut req.write_pending) {
                Ok(true) => return false,
                Ok(false) => {
                    if req.close_after_write {
                        return true;
                    }
                    req.deadline = Instant::now() + IO_TIMEOUT;
                }
                Err(_) => return true,
            }
        }
    }

    for _ in 0..MAX_REQUESTS_PER_DISPATCH {
        let parsed = {
            let Some(entry) = state.ipc_server.clients.get_mut(&id) else {
                return true;
            };
            let ClientKind::Request(req) = &mut entry.kind else {
                return false;
            };
            if req.write_pending.is_some() || req.pending_lock.is_some() || req.close_after_write {
                return false;
            }
            match req.line_state() {
                LineState::NeedMore => return false,
                LineState::CleanEof => return true,
                LineState::TooLarge => {
                    enqueue_response(
                        req,
                        &invalid_request("request too large or missing newline".into()),
                    );
                    req.close_after_write = true;
                    return !matches!(
                        flush_pending_bytes(&entry.stream, &mut req.write_pending),
                        Ok(true)
                    );
                }
                LineState::Ready(len) => {
                    let line: Vec<u8> = req.read_buf.drain(..len).collect();
                    match serde_json::from_slice::<DesktopRequest>(&line) {
                        Ok(request) => Some(request),
                        Err(error) => {
                            enqueue_response(
                                req,
                                &invalid_request(format!("invalid request: {error}")),
                            );
                            req.deadline = Instant::now() + IO_TIMEOUT;
                            match flush_pending_bytes(&entry.stream, &mut req.write_pending) {
                                Ok(true) => return false,
                                Ok(false) => None,
                                Err(_) => return true,
                            }
                        }
                    }
                }
            }
        };
        let Some(request) = parsed else {
            continue;
        };

        match request {
            DesktopRequest::Subscribe => {
                let has_pipelined =
                    state
                        .ipc_server
                        .clients
                        .get(&id)
                        .is_some_and(|entry| match &entry.kind {
                            ClientKind::Request(req) => !req.read_buf.is_empty(),
                            _ => false,
                        });
                if has_pipelined {
                    return true;
                }
                let (_, _, subscriber_count) = state.ipc_server.counts();
                if subscriber_count >= MAX_SUBSCRIBERS {
                    tracing::warn!(
                        max_subscribers = MAX_SUBSCRIBERS,
                        "desktop IPC subscriber limit reached"
                    );
                    let Some(entry) = state.ipc_server.clients.get_mut(&id) else {
                        return true;
                    };
                    let ClientKind::Request(req) = &mut entry.kind else {
                        return true;
                    };
                    enqueue_response(
                        req,
                        &unavailable_response("desktop IPC subscriber limit reached".into()),
                    );
                    req.close_after_write = true;
                    return !matches!(
                        flush_pending_bytes(&entry.stream, &mut req.write_pending),
                        Ok(true)
                    );
                }
                state.publish_desktop_state();
                let initial = state.ipc_server.subscriptions.frame();
                let Some(entry) = state.ipc_server.clients.get_mut(&id) else {
                    return true;
                };
                let mut sub = SubscriberClient {
                    queue: SubscriberQueue::new(initial),
                    write_deadline: None,
                };
                match sub.queue.flush(&entry.stream) {
                    Ok(true) => sub.write_deadline = Some(Instant::now() + IO_TIMEOUT),
                    Ok(false) => {}
                    Err(_) => return true,
                }
                entry.kind = ClientKind::Subscriber(sub);
                return false;
            }
            DesktopRequest::Dispatch(DesktopCommand::Lock) => {
                let lock_result = state.launch_locker();
                let immediate = match lock_result {
                    Err(error) => Some(dispatch_error(DispatchError::Spawn(error))),
                    Ok(()) => match state.session_lock.wait_for_frame() {
                        None => Some(dispatch_error(DispatchError::Interaction(
                            "too many pending lock requests",
                        ))),
                        Some(rx) => match rx.try_recv() {
                            Ok(()) => Some(DesktopResponse::Ok),
                            Err(mpsc::TryRecvError::Disconnected) => Some(dispatch_error(
                                DispatchError::Interaction("session lock not confirmed"),
                            )),
                            Err(mpsc::TryRecvError::Empty) => {
                                if let Some(entry) = state.ipc_server.clients.get_mut(&id)
                                    && let ClientKind::Request(req) = &mut entry.kind
                                {
                                    let deadline = Instant::now() + IO_TIMEOUT;
                                    req.pending_lock = Some((rx, deadline));
                                    req.deadline = deadline;
                                }
                                return false;
                            }
                        },
                    },
                };
                if let Some(response) = immediate {
                    let Some(entry) = state.ipc_server.clients.get_mut(&id) else {
                        return true;
                    };
                    let ClientKind::Request(req) = &mut entry.kind else {
                        return true;
                    };
                    enqueue_response(req, &response);
                    req.deadline = Instant::now() + IO_TIMEOUT;
                    if match flush_pending_bytes(&entry.stream, &mut req.write_pending) {
                        Ok(true) => return false,
                        Ok(false) => false,
                        Err(_) => true,
                    } {
                        return true;
                    }
                }
            }
            other => {
                let response = state.handle_ipc(other);
                let Some(entry) = state.ipc_server.clients.get_mut(&id) else {
                    return true;
                };
                let ClientKind::Request(req) = &mut entry.kind else {
                    return true;
                };
                enqueue_response(req, &response);
                req.deadline = Instant::now() + IO_TIMEOUT;
                match flush_pending_bytes(&entry.stream, &mut req.write_pending) {
                    Ok(true) => return false,
                    Ok(false) => {}
                    Err(_) => return true,
                }
            }
        }
    }

    false
}

enum LineState {
    NeedMore,
    Ready(usize),
    TooLarge,
    CleanEof,
}

fn same_interest(a: Interest, b: Interest) -> bool {
    a.readable == b.readable && a.writable == b.writable
}

fn drain_unread(mut stream: &UnixStream) {
    let mut sink = [0u8; 4096];
    for _ in 0..16 {
        match stream.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
}

fn next_line_state(buf: &[u8], eof: bool) -> LineState {
    if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
        if pos + 1 > MAX_REQUEST_BYTES {
            LineState::TooLarge
        } else {
            LineState::Ready(pos + 1)
        }
    } else if buf.len() > MAX_REQUEST_BYTES || (eof && !buf.is_empty()) {
        LineState::TooLarge
    } else if eof {
        LineState::CleanEof
    } else {
        LineState::NeedMore
    }
}

enum ReadOutcome {
    Progress,
    Eof,
    Fatal,
}

fn read_into_buf(mut stream: &UnixStream, buf: &mut Vec<u8>, max_len: usize) -> ReadOutcome {
    let mut chunk = [0u8; 4096];
    loop {
        if buf.len() >= max_len {
            return ReadOutcome::Progress;
        }
        let remaining = (max_len - buf.len()).min(chunk.len());
        match stream.read(&mut chunk[..remaining]) {
            Ok(0) => return ReadOutcome::Eof,
            Ok(written) => buf.extend_from_slice(&chunk[..written]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                return ReadOutcome::Progress;
            }
            Err(_) => return ReadOutcome::Fatal,
        }
    }
}

fn flush_pending_bytes(
    mut stream: &UnixStream,
    pending: &mut Option<(Vec<u8>, usize)>,
) -> io::Result<bool> {
    let Some((bytes, offset)) = pending.as_mut() else {
        return Ok(false);
    };
    while *offset < bytes.len() {
        match stream.write(&bytes[*offset..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "IPC socket write returned zero bytes",
                ));
            }
            Ok(written) => *offset += written,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(true),
            Err(error) => return Err(error),
        }
    }
    *pending = None;
    Ok(false)
}

fn encode_response(response: &DesktopResponse) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(response).expect("IPC response serializes");
    bytes.push(b'\n');
    bytes
}

fn enqueue_response(req: &mut RequestClient, response: &DesktopResponse) {
    debug_assert!(req.write_pending.is_none());
    req.write_pending = Some((encode_response(response), 0));
}

fn invalid_request(message: String) -> DesktopResponse {
    DesktopResponse::Error(DesktopError {
        code: DesktopErrorCode::InvalidRequest,
        message,
        retryable: false,
    })
}

fn unavailable_response(message: String) -> DesktopResponse {
    DesktopResponse::Error(DesktopError {
        code: DesktopErrorCode::Unavailable,
        message,
        retryable: true,
    })
}

fn dispatch_error(error: DispatchError) -> DesktopResponse {
    let code = match error {
        DispatchError::UnknownWindow(_) | DispatchError::InvalidWorkspace(_) => {
            DesktopErrorCode::NotFound
        }
        DispatchError::NoFocusedWindow
        | DispatchError::NoMinimizedWindow
        | DispatchError::MinimizedWindow(_) => DesktopErrorCode::Unavailable,
        DispatchError::Interaction(_) => DesktopErrorCode::Unavailable,
        DispatchError::Config(_)
        | DispatchError::EmptyCommand
        | DispatchError::Spawn(_)
        | DispatchError::Screenshot(_) => DesktopErrorCode::Internal,
    };
    DesktopResponse::Error(DesktopError {
        code,
        message: error.to_string(),
        retryable: false,
    })
}

impl Villain {
    /// Notifies subscribers that a configuration reload completed. Emitted
    /// after the revalidated settings are applied so reactions observe
    /// consistent state.
    pub(crate) fn publish_reload_event(&mut self) {
        self.ipc_server
            .publish_event(DesktopEvent::ConfigurationReloaded);
    }

    pub(crate) fn publish_desktop_state(&mut self) {
        if !self.desktop_state_dirty && self.ipc_server.has_snapshot() {
            return;
        }
        // Workspace changes outside the active desktop still change live overview panes.
        if !self.overview_panes.is_empty() {
            self.request_repaint();
        }
        self.desktop_state_dirty = false;
        crate::capture_sources::update_windows(self);
        let snapshot = DesktopSnapshot {
            outputs: self.desktop_outputs(),
            generation: 0,
            overview_visible: self.overview_visible,
            overview_layout: self.overview_visible.then(|| self.overview_layout()),
            workspaces: self.workspace_info(),
            windows: self.window_info(),
        };
        crate::foreign_toplevel::publish(self, &snapshot.windows);
        crate::ext_workspace::publish(self, &snapshot.workspaces);
        self.ipc_server.publish_snapshot(snapshot);
    }

    pub(crate) fn set_overview_panes(&mut self, panes: Vec<OverviewPane>) -> DesktopResponse {
        if panes.len() > 256 {
            return invalid_request("at most 256 overview panes are allowed".into());
        }
        if !panes.is_empty()
            && !self
                .shell_surfaces
                .iter()
                .any(|entry| entry.layer.namespace() == "knave-shell-overview")
        {
            return DesktopResponse::Error(DesktopError {
                code: DesktopErrorCode::Unavailable,
                message: "overview shell surface is not registered".into(),
                retryable: true,
            });
        }
        let output = self.overview_geometry().size;
        if panes.iter().any(|pane| {
            let x = i64::from(pane.x);
            let y = i64::from(pane.y);
            let width = i64::from(pane.width);
            let height = i64::from(pane.height);
            let ow = i64::from(output.w);
            let oh = i64::from(output.h);
            pane.workspace.0 == 0
                || pane.workspace.0 as usize > self.workspaces.len()
                || width == 0
                || height == 0
                || pane.corner_radius > knave_desktop_api::MAX_OVERVIEW_PANE_RADIUS
                || width > ow
                || height > oh
                || x < -ow
                || y < -oh
                || x >= ow
                || y >= oh
                || x + width <= 0
                || y + height <= 0
        }) {
            return invalid_request(
                "overview pane geometry, radius, or workspace is outside the supported range"
                    .into(),
            );
        }
        // Keep the displayed previews paired with the current shell buffer.
        self.pending_overview_panes = Some(panes);
        DesktopResponse::Ok
    }

    fn handle_ipc(&mut self, request: DesktopRequest) -> DesktopResponse {
        match request {
            DesktopRequest::Subscribe => {
                invalid_request("Subscribe requires a dedicated transport".into())
            }
            DesktopRequest::SetOverviewPanes { panes } => self.set_overview_panes(panes),
            DesktopRequest::RegisterGlobalShortcut {
                app_id,
                session_handle,
                shortcut_id,
                trigger,
            } => self.register_global_shortcut(app_id, session_handle, shortcut_id, trigger),
            DesktopRequest::ReplaceGlobalShortcut {
                app_id,
                session_handle,
                shortcut_id,
                trigger,
            } => self.replace_global_shortcut(app_id, session_handle, shortcut_id, trigger),
            DesktopRequest::UnregisterGlobalShortcut {
                app_id,
                session_handle,
                shortcut_id,
            } => {
                self.global_keybinds
                    .unregister_global(&app_id, &session_handle, &shortcut_id);
                DesktopResponse::Ok
            }
            DesktopRequest::Dispatch(command) => match self.dispatch(Dispatch::from(command)) {
                Ok(()) => DesktopResponse::Ok,
                Err(error) => dispatch_error(error),
            },
            DesktopRequest::Query(query) => match query {
                DesktopQuery::Snapshot => {
                    self.publish_desktop_state();
                    DesktopResponse::Snapshot(
                        self.ipc_server.snapshot().expect("snapshot initialized"),
                    )
                }
                DesktopQuery::XWaylandStatus => {
                    DesktopResponse::XWaylandStatus(self.xwayland_status.clone())
                }
                DesktopQuery::Windows => DesktopResponse::Windows(self.window_info()),
                DesktopQuery::Workspaces => DesktopResponse::Workspaces(self.workspace_info()),
                DesktopQuery::Devices => DesktopResponse::Devices(self.device_info()),
                DesktopQuery::Keybinds => {
                    let mut info = self.config.keybinds.summaries();
                    info.global_shortcuts = self.global_keybinds.global_summaries();
                    DesktopResponse::Keybinds(info)
                }
                DesktopQuery::ActiveWindow => {
                    DesktopResponse::ActiveWindow(self.active_window_info())
                }
                DesktopQuery::ActiveWorkspace => DesktopResponse::ActiveWorkspace(WorkspaceId(
                    (self.active_workspace + 1) as u32,
                )),
                DesktopQuery::WorkspacePreview {
                    workspace,
                    width,
                    height,
                } => match crate::preview::capture(self, workspace.0 as usize, width, height) {
                    Ok(png) => DesktopResponse::WorkspacePreview(WorkspacePreview {
                        workspace,
                        width,
                        height,
                        png_base64: base64::engine::general_purpose::STANDARD.encode(png),
                    }),
                    Err(message) => DesktopResponse::Error(DesktopError {
                        code: DesktopErrorCode::Unavailable,
                        message,
                        retryable: true,
                    }),
                },
                DesktopQuery::Version => DesktopResponse::Version {
                    component: format!("villain {}", env!("CARGO_PKG_VERSION")),
                },
            },
        }
    }

    fn replace_global_shortcut(
        &mut self,
        app_id: String,
        session_handle: String,
        shortcut_id: String,
        trigger: String,
    ) -> DesktopResponse {
        if app_id.is_empty()
            || app_id.len() > 255
            || session_handle.is_empty()
            || session_handle.len() > 255
            || shortcut_id.is_empty()
            || shortcut_id.len() > 128
            || trigger.len() > 64
        {
            return invalid_request("global shortcut field exceeds its size limit".into());
        }
        match self.global_keybinds.replace_global(
            &self.config.keybinds,
            &app_id,
            &session_handle,
            &shortcut_id,
            &trigger,
            "Super",
        ) {
            Ok(trigger) => DesktopResponse::GlobalShortcutRegistered { trigger },
            Err(error) => invalid_request(error),
        }
    }

    fn register_global_shortcut(
        &mut self,
        app_id: String,
        session_handle: String,
        shortcut_id: String,
        trigger: String,
    ) -> DesktopResponse {
        if app_id.len() > 255
            || session_handle.len() > 255
            || shortcut_id.len() > 128
            || trigger.len() > 64
        {
            return invalid_request("global shortcut field exceeds its size limit".into());
        }
        match self
            .config
            .keybinds
            .describe_conflict(&self.global_keybinds, &trigger, "Super")
        {
            Ok(Some(conflict)) => return invalid_request(conflict),
            Err(error) => return invalid_request(error),
            Ok(None) => {}
        }
        match self.global_keybinds.register_global(
            app_id,
            session_handle,
            shortcut_id,
            &trigger,
            "Super",
        ) {
            Ok(trigger) => DesktopResponse::GlobalShortcutRegistered { trigger },
            Err(error) => invalid_request(error),
        }
    }
}

fn remove_stale_socket(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(path),
        Ok(_) => Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("refusing to replace non-socket {}", path.display()),
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn remove_socket(path: &Path) {
    if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket()) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use knave_desktop_api::{ClientError, DesktopClient, DesktopSubscription};
    use smithay::reexports::wayland_server::Display;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    fn thread_count() -> usize {
        fs::read_to_string("/proc/self/status")
            .expect("proc status")
            .lines()
            .find_map(|line| line.strip_prefix("Threads:"))
            .and_then(|value| value.trim().parse().ok())
            .expect("Threads line")
    }

    fn run_with_client<F>(event_loop: &mut EventLoop<'static, Villain>, state: &mut Villain, f: F)
    where
        F: FnOnce(PathBuf) + Send + 'static,
    {
        let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
        let socket = socket_path_for_display(runtime.as_os_str(), &state.socket_name);
        let done = Arc::new(AtomicBool::new(false));
        let worker_done = Arc::clone(&done);
        let worker = std::thread::spawn(move || {
            struct Guard(Arc<AtomicBool>);
            impl Drop for Guard {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Release);
                }
            }
            let _guard = Guard(worker_done);
            f(socket);
        });

        let deadline = Instant::now() + Duration::from_secs(10);
        while !done.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "IPC test timed out");
            state.publish_desktop_state();
            event_loop
                .dispatch(Some(Duration::from_millis(2)), state)
                .unwrap();
        }
        worker.join().expect("client worker panicked");
        for _ in 0..4 {
            event_loop.dispatch(Some(Duration::ZERO), state).unwrap();
        }
    }

    #[test]
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn subscribers_do_not_starve_request_clients_or_spawn_threads() {
        let mut event_loop = EventLoop::try_new().unwrap();
        let mut state = Villain::new(
            &mut event_loop,
            Display::new().unwrap(),
            crate::config::RuntimeConfig::load().unwrap(),
        );
        state.output_size = (1280, 800).into();
        state.publish_desktop_state();

        run_with_client(&mut event_loop, &mut state, |socket| {
            let before = thread_count();
            let mut subscribers = Vec::new();
            for _ in 0..24 {
                let mut sub = DesktopSubscription::connect_to_path(&socket).unwrap();
                let initial = sub.next_snapshot().unwrap();
                assert!(
                    initial
                        .workspaces
                        .iter()
                        .any(|w| w.workspace.0 == 1 && w.active)
                );
                subscribers.push(sub);
            }

            let mut client = DesktopClient::connect_to_path(&socket).unwrap();
            assert!(matches!(
                client.request(&DesktopRequest::Query(DesktopQuery::Version)),
                Ok(DesktopResponse::Version { .. })
            ));
            assert!(matches!(
                client.request(&DesktopRequest::Dispatch(DesktopCommand::FocusWorkspace {
                    workspace: WorkspaceId(2),
                })),
                Ok(DesktopResponse::Ok)
            ));
            for sub in &mut subscribers {
                let snap = sub.next_snapshot().unwrap();
                assert!(
                    snap.workspaces
                        .iter()
                        .any(|w| w.workspace.0 == 2 && w.active)
                );
            }
            assert_eq!(thread_count(), before);
        });
    }

    #[test]
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn request_and_subscriber_capacity_limits_return_retryable_unavailable() {
        let mut event_loop = EventLoop::try_new().unwrap();
        let mut state = Villain::new(
            &mut event_loop,
            Display::new().unwrap(),
            crate::config::RuntimeConfig::load().unwrap(),
        );
        state.output_size = (1280, 800).into();
        state.publish_desktop_state();

        run_with_client(&mut event_loop, &mut state, |socket| {
            let mut held_requests = Vec::new();
            for _ in 0..MAX_REQUEST_CLIENTS {
                held_requests.push(UnixStream::connect(&socket).unwrap());
            }
            // Give the server one brief round-trip via an extra client so all 32 accepts settle.
            let err = DesktopClient::connect_to_path(&socket)
                .unwrap()
                .request(&DesktopRequest::Query(DesktopQuery::Version))
                .unwrap_err();
            match err {
                ClientError::Remote(error) => {
                    assert_eq!(error.code, DesktopErrorCode::Unavailable);
                    assert!(error.retryable);
                }
                other => panic!("expected retryable Unavailable, got {other:?}"),
            }

            let sub_err = DesktopSubscription::connect_to_path(&socket)
                .err()
                .expect("subscribe over request cap should fail cleanly");
            match sub_err {
                ClientError::Remote(error) => {
                    assert_eq!(error.code, DesktopErrorCode::Unavailable);
                    assert!(error.retryable);
                }
                other => panic!("expected retryable Unavailable on subscribe, got {other:?}"),
            }

            drop(held_requests);
            std::thread::sleep(Duration::from_millis(30));
            let mut client = DesktopClient::connect_to_path(&socket).unwrap();
            assert!(matches!(
                client.request(&DesktopRequest::Query(DesktopQuery::Version)),
                Ok(DesktopResponse::Version { .. })
            ));
            drop(client);

            let mut subscribers = Vec::new();
            for _ in 0..MAX_SUBSCRIBERS {
                subscribers.push(DesktopSubscription::connect_to_path(&socket).unwrap());
            }
            let over_sub = DesktopSubscription::connect_to_path(&socket)
                .err()
                .expect("65th subscriber rejected");
            match over_sub {
                ClientError::Remote(error) => {
                    assert_eq!(error.code, DesktopErrorCode::Unavailable);
                    assert!(error.retryable);
                }
                other => panic!("expected subscriber Unavailable, got {other:?}"),
            }
            // Request budget remains available even while all subscriber slots are occupied.
            let mut query_client = DesktopClient::connect_to_path(&socket).unwrap();
            assert!(matches!(
                query_client.request(&DesktopRequest::Query(DesktopQuery::Version)),
                Ok(DesktopResponse::Version { .. })
            ));
            drop(query_client);

            subscribers.pop();
            std::thread::sleep(Duration::from_millis(30));
            let replacement = DesktopSubscription::connect_to_path(&socket).unwrap();
            drop(replacement);
        });
    }

    #[test]
    #[ignore = "requires private Unix sockets and an isolated XDG_RUNTIME_DIR"]
    fn oversized_malformed_and_pipelined_subscribe_requests_are_handled_cleanly() {
        use std::io::{BufRead, BufReader};

        let mut event_loop = EventLoop::try_new().unwrap();
        let mut state = Villain::new(
            &mut event_loop,
            Display::new().unwrap(),
            crate::config::RuntimeConfig::load().unwrap(),
        );
        state.output_size = (1280, 800).into();
        state.publish_desktop_state();

        run_with_client(&mut event_loop, &mut state, |socket| {
            // Malformed JSON returns InvalidRequest and leaves connection usable.
            let mut stream = UnixStream::connect(&socket).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream.write_all(b"{not json}\n").unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let parsed: DesktopResponse = serde_json::from_str(&line).unwrap();
            assert!(matches!(
                parsed,
                DesktopResponse::Error(DesktopError {
                    code: DesktopErrorCode::InvalidRequest,
                    ..
                })
            ));
            serde_json::to_writer(&mut stream, &DesktopRequest::Query(DesktopQuery::Version))
                .unwrap();
            stream.write_all(b"\n").unwrap();
            line.clear();
            reader.read_line(&mut line).unwrap();
            assert!(matches!(
                serde_json::from_str::<DesktopResponse>(&line).unwrap(),
                DesktopResponse::Version { .. }
            ));

            // Oversized request returns InvalidRequest and closes socket.
            let mut oversized_stream = UnixStream::connect(&socket).unwrap();
            oversized_stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let payload = vec![b'a'; MAX_REQUEST_BYTES + 128];
            oversized_stream.write_all(&payload).unwrap();
            oversized_stream.write_all(b"\n").unwrap();
            let mut ov_reader = BufReader::new(oversized_stream);
            let mut ov_line = String::new();
            ov_reader.read_line(&mut ov_line).unwrap();
            assert!(matches!(
                serde_json::from_str::<DesktopResponse>(&ov_line).unwrap(),
                DesktopResponse::Error(DesktopError {
                    code: DesktopErrorCode::InvalidRequest,
                    ..
                })
            ));
            ov_line.clear();
            assert_eq!(ov_reader.read_line(&mut ov_line).unwrap(), 0);

            // Pipelined data buffered after Subscribe causes immediate disconnect.
            let mut piped = UnixStream::connect(&socket).unwrap();
            piped
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut req = serde_json::to_string(&DesktopRequest::Subscribe).unwrap();
            req.push('\n');
            req.push_str(
                &serde_json::to_string(&DesktopRequest::Query(DesktopQuery::Version)).unwrap(),
            );
            req.push('\n');
            piped.write_all(req.as_bytes()).unwrap();
            let mut piped_reader = BufReader::new(piped);
            let mut piped_line = String::new();
            assert_eq!(piped_reader.read_line(&mut piped_line).unwrap(), 0);
        });
    }
}
