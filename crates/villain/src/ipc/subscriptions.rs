//! Non-blocking replacement snapshots and bounded events per subscriber.
use knave_desktop_api::{
    DesktopError, DesktopErrorCode, DesktopEvent, DesktopResponse, DesktopSnapshot,
    MAX_SNAPSHOT_FRAME_BYTES,
};
use std::{
    collections::VecDeque,
    io::{self, Write},
    os::unix::net::UnixStream,
    sync::Arc,
};

pub(super) type Frame = Arc<[u8]>;
const MAX_PENDING_SHORTCUT_EVENTS: usize = 64;

pub(super) struct SubscriberQueue {
    current: Option<(Frame, usize)>,
    latest: Option<Frame>,
    event: Option<Frame>,
    shortcut_events: VecDeque<Frame>,
}

impl SubscriberQueue {
    pub(super) fn new(initial: Frame) -> Self {
        Self {
            current: Some((initial, 0)),
            latest: None,
            event: None,
            shortcut_events: VecDeque::new(),
        }
    }

    pub(super) fn push_snapshot(&mut self, frame: Frame) {
        self.latest = Some(frame);
    }

    pub(super) fn push_event(&mut self, frame: Frame) {
        self.event = Some(frame);
    }

    pub(super) fn push_shortcut_event(&mut self, frame: Frame) {
        if self.shortcut_events.len() >= MAX_PENDING_SHORTCUT_EVENTS {
            self.shortcut_events.clear();
            let mut overflow = serde_json::to_vec(&DesktopResponse::Error(DesktopError {
                code: DesktopErrorCode::Unavailable,
                message: "Global shortcut event queue overflowed".into(),
                retryable: true,
            }))
            .expect("error serializes");
            overflow.push(b'\n');
            self.shortcut_events.push_back(overflow.into());
        } else {
            self.shortcut_events.push_back(frame);
        }
    }

    pub(super) fn has_pending(&self) -> bool {
        self.current.is_some()
            || self.latest.is_some()
            || self.event.is_some()
            || !self.shortcut_events.is_empty()
    }

    fn take_next_frame(&mut self) -> Option<Frame> {
        self.latest
            .take()
            .or_else(|| self.event.take())
            .or_else(|| self.shortcut_events.pop_front())
    }

    /// Writes pending frames without blocking. Returns `Ok(true)` when unsent
    /// bytes remain because the socket send buffer is full.
    pub(super) fn flush(&mut self, mut stream: &UnixStream) -> io::Result<bool> {
        loop {
            if self.current.is_none() {
                let Some(next) = self.take_next_frame() else {
                    return Ok(false);
                };
                self.current = Some((next, 0));
            }
            let (frame, offset) = self.current.as_mut().expect("current frame initialized");
            while *offset < frame.len() {
                match stream.write(&frame[*offset..]) {
                    Ok(0) => {
                        return Err(io::Error::new(
                            io::ErrorKind::WriteZero,
                            "subscription socket write returned zero bytes",
                        ));
                    }
                    Ok(written) => *offset += written,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(true),
                    Err(error) => return Err(error),
                }
            }
            self.current = None;
        }
    }
}

#[derive(Default)]
pub(super) struct Subscriptions {
    pub(super) snapshot: Option<DesktopSnapshot>,
}

impl Subscriptions {
    pub(super) fn prepare_snapshot(&mut self, mut snapshot: DesktopSnapshot) -> Option<Frame> {
        if self.snapshot.as_ref().is_some_and(|old| {
            old.overview_visible == snapshot.overview_visible
                && old.windows == snapshot.windows
                && old.workspaces == snapshot.workspaces
        }) {
            return None;
        }
        snapshot.generation = self
            .snapshot
            .as_ref()
            .map_or(1, |old| old.generation.wrapping_add(1));
        self.snapshot = Some(snapshot);
        Some(self.frame())
    }

    pub(super) fn prepare_event(&self, event: DesktopEvent) -> (Frame, bool) {
        let shortcut_event = matches!(
            &event,
            DesktopEvent::GlobalShortcutActivated { .. }
                | DesktopEvent::GlobalShortcutDeactivated { .. }
        );
        let mut frame =
            serde_json::to_vec(&DesktopResponse::Event(event)).expect("event serializes");
        if frame.len() as u64 >= MAX_SNAPSHOT_FRAME_BYTES {
            frame = serde_json::to_vec(&DesktopResponse::Error(DesktopError {
                code: DesktopErrorCode::Unavailable,
                message: "Desktop event exceeds subscription capacity".into(),
                retryable: false,
            }))
            .expect("error serializes");
        }
        frame.push(b'\n');
        (frame.into(), shortcut_event)
    }

    pub(super) fn frame(&self) -> Frame {
        let snapshot = self
            .snapshot
            .as_ref()
            .expect("snapshot initialized before subscription");
        // Matches `DesktopResponse::Snapshot` (`tag = "type", content = "payload"`)
        // without cloning the entire snapshot just to serialize it.
        let mut frame = Vec::from(&b"{\"type\":\"snapshot\",\"payload\":"[..]);
        serde_json::to_writer(&mut frame, snapshot).expect("snapshot serializes");
        frame.extend_from_slice(b"}");
        if frame.len() as u64 >= MAX_SNAPSHOT_FRAME_BYTES {
            frame = serde_json::to_vec(&DesktopResponse::Error(DesktopError {
                code: DesktopErrorCode::Unavailable,
                message: "Desktop snapshot exceeds subscription capacity".into(),
                retryable: false,
            }))
            .expect("error serializes");
        }
        frame.push(b'\n');
        frame.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn reloaded_frame(frame: &[u8]) -> DesktopResponse {
        match serde_json::from_slice(frame).unwrap() {
            response @ DesktopResponse::Event(_) => response,
            other => panic!("expected an event frame: {other:?}"),
        }
    }

    #[test]
    fn event_publication_coalesces_pending_events_and_caps_shortcut_queue() {
        let subscriptions = Subscriptions::default();
        let initial = Frame::from(b"{}\n".as_slice());
        let mut queue = SubscriberQueue::new(initial);
        queue.current = None;

        let (frame, is_shortcut) = subscriptions.prepare_event(DesktopEvent::ConfigurationReloaded);
        assert!(!is_shortcut);
        queue.push_event(frame.clone());
        queue.push_event(frame);
        let (writer, mut reader) = UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap();
        assert!(!queue.flush(&writer).unwrap());
        drop(writer);
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(
            reloaded_frame(&bytes),
            DesktopResponse::Event(DesktopEvent::ConfigurationReloaded)
        );

        let mut shortcut_queue = SubscriberQueue::new(Frame::from(b"{}\n".as_slice()));
        shortcut_queue.current = None;
        let (shortcut, is_shortcut) =
            subscriptions.prepare_event(DesktopEvent::GlobalShortcutActivated {
                app_id: "app".into(),
                session_handle: "sess".into(),
                shortcut_id: "id".into(),
            });
        assert!(is_shortcut);
        for _ in 0..MAX_PENDING_SHORTCUT_EVENTS {
            shortcut_queue.push_shortcut_event(shortcut.clone());
        }
        assert_eq!(
            shortcut_queue.shortcut_events.len(),
            MAX_PENDING_SHORTCUT_EVENTS
        );
        shortcut_queue.push_shortcut_event(shortcut);
        assert_eq!(shortcut_queue.shortcut_events.len(), 1);
        let overflow: DesktopResponse =
            serde_json::from_slice(&shortcut_queue.shortcut_events[0]).unwrap();
        assert!(matches!(
            overflow,
            DesktopResponse::Error(DesktopError {
                code: DesktopErrorCode::Unavailable,
                retryable: true,
                ..
            })
        ));
    }

    #[test]
    fn snapshot_and_event_frames_drain_nonblocking_across_wouldblock() {
        let mut subscriptions = Subscriptions::default();
        let snapshot = DesktopSnapshot {
            generation: 0,
            overview_visible: false,
            overview_layout: None,
            workspaces: Vec::new(),
            windows: Vec::new(),
        };
        let initial = subscriptions
            .prepare_snapshot(snapshot)
            .expect("initial snapshot");
        let (writer, mut reader) = UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap();

        let mut queue = SubscriberQueue::new(initial);
        let (ev, _) = subscriptions.prepare_event(DesktopEvent::ConfigurationReloaded);
        queue.push_event(ev);
        assert!(!queue.flush(&writer).unwrap());
        assert!(!queue.has_pending());

        // Large payload forces non-blocking write to pause at WouldBlock and resume later.
        let large_frame: Frame = vec![b'x'; 2 * 1024 * 1024].into();
        let expected_len = large_frame.len();
        queue.push_snapshot(large_frame);
        let would_block = queue.flush(&writer).unwrap();
        assert!(would_block);
        assert!(queue.has_pending());

        reader.set_nonblocking(true).unwrap();
        let mut drained = Vec::new();
        let mut buf = [0u8; 65536];
        loop {
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => drained.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("unexpected read error: {e}"),
                }
            }
            if !queue.flush(&writer).unwrap() {
                break;
            }
        }
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => drained.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("unexpected read error: {e}"),
            }
        }
        assert!(!queue.has_pending());
        assert!(drained.len() > expected_len);
    }

    #[test]
    fn visibility_only_changes_publish_snapshot_and_bump_generation() {
        let mut subscriptions = Subscriptions::default();
        let mut snapshot = DesktopSnapshot {
            generation: 0,
            overview_visible: false,
            overview_layout: None,
            workspaces: Vec::new(),
            windows: Vec::new(),
        };
        assert!(subscriptions.prepare_snapshot(snapshot.clone()).is_some());

        for (visible, generation) in [(true, 2), (false, 3)] {
            snapshot.overview_visible = visible;
            let frame = subscriptions
                .prepare_snapshot(snapshot.clone())
                .expect("visibility change emits snapshot");
            let mut expected = serde_json::to_vec(&DesktopResponse::Snapshot(DesktopSnapshot {
                generation,
                ..snapshot.clone()
            }))
            .unwrap();
            expected.push(b'\n');
            assert_eq!(&*frame, expected.as_slice());
            let DesktopResponse::Snapshot(published) = serde_json::from_slice(&frame).unwrap()
            else {
                panic!("expected a snapshot");
            };
            assert_eq!(published.overview_visible, visible);
            assert_eq!(published.generation, generation);
            assert!(subscriptions.prepare_snapshot(snapshot.clone()).is_none());
            assert_eq!(
                subscriptions.snapshot.as_ref().unwrap().generation,
                generation
            );
        }
    }
}
