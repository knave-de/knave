//! Private process messages and transport for one coordinated Knave build.
//! External tools use the `knave` CLI; these wire shapes are not a public API.

pub mod notifications;
pub mod quick_settings;

use std::{
    env,
    ffi::OsStr,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::unix::fs::FileTypeExt,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const SOCKET_ENVIRONMENT_VARIABLE: &str = "KNAVE_SOCKET";
pub const EGL_VENDOR_FILENAMES: &str = "__EGL_VENDOR_LIBRARY_FILENAMES";
pub const AUTO_EGL_VENDOR: &str = "KNAVE_AUTO_EGL_VENDOR";
pub const MESA_BO_REUSE: &str = "bo_reuse";
pub const AUTO_MESA_BO_REUSE: &str = "KNAVE_AUTO_MESA_BO_REUSE";

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct WindowId(pub u64);

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct WorkspaceId(pub u32);

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkspaceSummary {
    pub workspace: WorkspaceId,
    /// One-based workspace number within its output, or globally when shared.
    pub number: u32,
    /// Owning output in extended mode, including for hidden workspaces.
    pub owner: Option<String>,
    /// Whether this is the keyboard-focused workspace; exactly one is active.
    pub active: bool,
    /// Name of the `wl_output` currently displaying this workspace, or `None`
    /// when hidden. With several outputs, several workspaces carry an output.
    pub output: Option<String>,
    pub window_count: u32,
    pub visible_window_count: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WindowGeometry {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WindowSummary {
    /// Local client process at window creation, when available.
    pub pid: Option<u32>,
    /// Mapped window geometry in global logical pixels.
    pub geometry: Option<WindowGeometry>,
    pub id: WindowId,
    pub title: String,
    pub app_id: String,
    pub workspace: WorkspaceId,
    pub focused: bool,
    pub minimized: bool,
    pub floating: bool,
    pub fullscreen: bool,
    /// Saved maximization state; fullscreen takes precedence while active.
    pub maximized: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkspacePreview {
    pub workspace: WorkspaceId,
    pub width: u32,
    pub height: u32,
    pub png_base64: String,
}

/// A device reported by the compositor's libinput seat.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DeviceSummary {
    pub name: String,
    /// Whether libinput currently delivers events from the device.
    pub enabled: bool,
    /// Capabilities reported by libinput, for example "keyboard" or "pointer".
    pub capabilities: Vec<String>,
    /// Index of the last `[[compositor.device]]` rule that matched, if any.
    pub matched_rule: Option<usize>,
}

/// An effective compositor key or mouse binding.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeybindSummary {
    pub raw_keys: String,
    pub keys: String,
    pub dispatch: String,
    pub args: Vec<String>,
    pub custom: bool,
}

/// A portal-registered global shortcut currently held by the compositor.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct GlobalShortcutSummary {
    pub app_id: String,
    pub session_handle: String,
    pub shortcut_id: String,
    pub raw_keys: String,
    pub keys: String,
}

/// Active primary modifier, effective compositor bindings, and registered global shortcuts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeybindsInfo {
    pub modkey: String,
    pub bindings: Vec<KeybindSummary>,
    pub global_shortcuts: Vec<GlobalShortcutSummary>,
}

/// Maximum accepted CSS-derived logical-pixel corner radius for a pane.
pub const MAX_OVERVIEW_PANE_RADIUS: u16 = 64;

/// A logical-output rectangle where the compositor displays one workspace.
/// Window surfaces are visual only; the shell keeps all pointer and keyboard input.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct OverviewPane {
    pub workspace: WorkspaceId,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    /// CSS-derived logical-pixel corner radius for the Shell workspace card.
    pub corner_radius: u16,
}

/// Logical output geometry for the active preview, in front-to-back order.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct OverviewLayout {
    pub workspace: WorkspaceId,
    pub width: i32,
    pub height: i32,
    pub windows: Vec<OverviewWindow>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct OverviewWindow {
    pub id: WindowId,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DesktopSnapshot {
    pub generation: u64,
    /// Whether the session-owned Overview layer should currently be mapped.
    pub overview_visible: bool,
    pub overview_layout: Option<OverviewLayout>,
    /// Connector names of the outputs that show the desktop, primary first.
    /// Mirrored copies are left out.
    pub outputs: Vec<String>,
    pub workspaces: Vec<WorkspaceSummary>,
    pub windows: Vec<WindowSummary>,
}

/// A drag target is resolved once, when the interaction starts.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "window", rename_all = "kebab-case")]
pub enum WindowTarget {
    #[default]
    Focused,
    Pointer,
    Window(WindowId),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResizeEdge {
    Top,
    Bottom,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}
impl std::str::FromStr for ResizeEdge {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "top" => Ok(Self::Top),
            "bottom" => Ok(Self::Bottom),
            "left" => Ok(Self::Left),
            "right" => Ok(Self::Right),
            "top-left" => Ok(Self::TopLeft),
            "top-right" => Ok(Self::TopRight),
            "bottom-left" => Ok(Self::BottomLeft),
            "bottom-right" => Ok(Self::BottomRight),
            _ => Err(format!("invalid resize edge: {value}")),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum OverviewWindowAction {
    ToggleFloating,
    Minimize,
    ToggleMaximize,
    Close,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScreenshotMode {
    Region,
    Output,
    Window,
}
impl std::str::FromStr for ScreenshotMode {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, String> {
        match value {
            "region" => Ok(Self::Region),
            "output" => Ok(Self::Output),
            "window" => Ok(Self::Window),
            _ => Err(format!("expected region or output or window, got {value}")),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScreenshotDestination {
    Save,
    Clipboard,
}
impl std::str::FromStr for ScreenshotDestination {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, String> {
        match value {
            "save" => Ok(Self::Save),
            "clipboard" => Ok(Self::Clipboard),
            _ => Err(format!("expected save or clipboard, got {value}")),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FocusCycleDirection {
    Next,
    Previous,
}
impl std::str::FromStr for FocusCycleDirection {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, String> {
        match value {
            "next" => Ok(Self::Next),
            "previous" => Ok(Self::Previous),
            _ => Err(format!("expected next or previous, got {value}")),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum MasterPosition {
    Left,
    Right,
    Top,
    Bottom,
}
impl std::str::FromStr for MasterPosition {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, String> {
        match value {
            "left" => Ok(Self::Left),
            "right" => Ok(Self::Right),
            "top" => Ok(Self::Top),
            "bottom" => Ok(Self::Bottom),
            _ => Err(format!("expected left, right, top, or bottom, got {value}")),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CardinalDirection {
    Left,
    Right,
    Up,
    Down,
}
impl std::str::FromStr for CardinalDirection {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, String> {
        match value {
            "left" => Ok(Self::Left),
            "right" => Ok(Self::Right),
            "up" => Ok(Self::Up),
            "down" => Ok(Self::Down),
            _ => Err(format!("expected left or right or up or down, got {value}")),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum DesktopCommand {
    Screenshot {
        mode: ScreenshotMode,
        destination: ScreenshotDestination,
    },
    MoveFocusedToWorkspace {
        workspace: WorkspaceId,
    },
    MoveFocusedToNextMonitor,
    MoveFocusedToPreviousMonitor,
    FocusNextMonitor,
    FocusPreviousMonitor,
    FocusCycle {
        direction: FocusCycleDirection,
    },
    FocusDirection {
        direction: CardinalDirection,
    },
    MoveDirection {
        direction: CardinalDirection,
    },
    ResizeMaster {
        delta: i16,
    },
    SetMasterPosition {
        position: MasterPosition,
    },
    CycleMasterPosition {
        direction: FocusCycleDirection,
    },
    PromoteMaster,
    ResetLayout,
    ToggleOverview,
    PreviousWorkspace,
    NextWorkspace,
    LastWorkspace,
    ResetMaster,
    PlacePanel {
        panel: ShellPanel,
        output: String,
    },
    SetNightLight {
        temperature: Option<u16>,
    },
    /// Override Game Mode at runtime (`None` clears back to config policy).
    SetGameMode {
        enabled: Option<bool>,
    },
    ToggleGameMode,
    ToggleFloatingFocused,
    ControlOverviewWindow {
        window: WindowId,
        control: OverviewWindowAction,
    },
    /// Move a window from the active Overview preview to another existing
    /// workspace. Both workspaces are named so a stale drag cannot move the
    /// window from, or to, a workspace other than the one the user saw.
    MoveOverviewWindowToWorkspace {
        window: WindowId,
        source: WorkspaceId,
        destination: WorkspaceId,
    },
    MoveWindow {
        #[serde(default)]
        target: WindowTarget,
    },
    ResizeWindow {
        #[serde(default)]
        target: WindowTarget,
        #[serde(default)]
        edge: Option<ResizeEdge>,
    },
    ReloadConfiguration,
    CloseFocused,
    MinimizeFocused,
    MaximizeFocused,
    UnmaximizeFocused,
    ToggleMaximizeFocused,
    RestoreLastMinimized,
    FocusWorkspace {
        workspace: WorkspaceId,
    },
    FocusWindow {
        window: WindowId,
    },
    RestoreWindow {
        window: WindowId,
    },
    Spawn {
        argv: Vec<String>,
    },
    Lock,
    Quit,
    SetOverviewVisible {
        visible: bool,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ShellPanel {
    QuickSettings,
    Notifications,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "query", rename_all = "kebab-case")]
pub enum DesktopQuery {
    Snapshot,
    XWaylandStatus,
    Windows,
    Workspaces,
    Devices,
    Keybinds,
    ActiveWindow,
    ActiveWorkspace,
    WorkspacePreview {
        workspace: WorkspaceId,
        width: u32,
        height: u32,
    },
    Version,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum DesktopRequest {
    Dispatch(DesktopCommand),
    Query(DesktopQuery),
    /// Converts a dedicated connection to a stream of replacement snapshots.
    Subscribe,
    /// Replace rendered Overview panes immediately; an empty list clears them.
    SetOverviewPanes {
        panes: Vec<OverviewPane>,
    },
    /// Register an application shortcut in the compositor. The key trigger is
    /// expressed using the XDG shortcuts specification (for example `CTRL+F9`).
    RegisterGlobalShortcut {
        app_id: String,
        session_handle: String,
        shortcut_id: String,
        trigger: String,
    },
    /// Atomically replace a registered shortcut trigger, leaving the old
    /// binding in place if the new trigger conflicts.
    ReplaceGlobalShortcut {
        app_id: String,
        session_handle: String,
        shortcut_id: String,
        trigger: String,
    },
    /// Remove a shortcut previously registered by the same application.
    UnregisterGlobalShortcut {
        app_id: String,
        session_handle: String,
        shortcut_id: String,
    },
}

/// Interleaved notification frames. Subscription connections emit a snapshot
/// before any event. State-change events coalesce; global shortcut transitions
/// are queued so quick press/release pairs are both delivered.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum DesktopResponse {
    Ok,
    Snapshot(DesktopSnapshot),
    XWaylandStatus(XWaylandStatus),
    /// An interleaved `DesktopEvent` on a subscription connection.
    Event(DesktopEvent),
    Windows(Vec<WindowSummary>),
    Workspaces(Vec<WorkspaceSummary>),
    Devices(Vec<DeviceSummary>),
    Keybinds(KeybindsInfo),
    ActiveWindow(Option<WindowSummary>),
    ActiveWorkspace(WorkspaceId),
    WorkspacePreview(WorkspacePreview),
    Version {
        component: String,
    },
    /// The compositor accepted a global shortcut and reports its active trigger.
    GlobalShortcutRegistered {
        trigger: String,
    },
    Error(DesktopError),
}

/// XWayland readiness and display name for session-launched applications.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum XWaylandStatus {
    Starting,
    Available { display: String },
    Unavailable,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "event", content = "payload", rename_all = "kebab-case")]
pub enum DesktopEvent {
    /// The compositor published a replacement desktop snapshot.
    SnapshotChanged {
        generation: u64,
    },
    WindowOpened(WindowSummary),
    WindowClosed(WindowId),
    WindowFocused(Option<WindowId>),
    WindowMinimized(WindowId),
    WindowRestored(WindowId),
    WorkspaceChanged(WorkspaceId),
    /// A completed compositor configuration reload, emitted after Villain has
    /// applied the revalidated settings. Sent only to open subscriptions;
    /// events are not replayed to later subscribers.
    ConfigurationReloaded,
    /// A registered system wide shortcut was activated.
    GlobalShortcutActivated {
        app_id: String,
        session_handle: String,
        shortcut_id: String,
    },
    /// A registered system wide shortcut was released.
    GlobalShortcutDeactivated {
        app_id: String,
        session_handle: String,
        shortcut_id: String,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DesktopError {
    pub code: DesktopErrorCode,
    pub message: String,
    pub retryable: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DesktopErrorCode {
    InvalidRequest,
    NotFound,
    Unavailable,
    Internal,
}

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("{0} is not set")]
    MissingEnvironment(&'static str),
    #[error("multiple active Knave desktop sockets found; set WAYLAND_DISPLAY or KNAVE_SOCKET")]
    AmbiguousDesktopSocket,
    #[error("no active Knave desktop socket found; set WAYLAND_DISPLAY or KNAVE_SOCKET")]
    NoDesktopSocket,
    #[error("desktop IPC I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("desktop IPC JSON failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Knave closed the IPC connection")]
    Disconnected,
    #[error("Knave returned an error: {0:?}")]
    Remote(DesktopError),
    #[error("unexpected desktop subscription response")]
    UnexpectedResponse,
    #[error("desktop snapshot exceeds the subscription frame limit")]
    FrameTooLarge,
}

/// Resolve the Knave control socket from an explicit override or session env.
/// When `WAYLAND_DISPLAY` is missing, discovery succeeds only for one live session.
pub fn socket_path() -> Result<PathBuf, ClientError> {
    if let Some(path) = env::var_os(SOCKET_ENVIRONMENT_VARIABLE) {
        return Ok(path.into());
    }
    let runtime =
        env::var_os("XDG_RUNTIME_DIR").ok_or(ClientError::MissingEnvironment("XDG_RUNTIME_DIR"))?;
    if let Some(display) = env::var_os("WAYLAND_DISPLAY") {
        return Ok(socket_path_for_display(runtime.as_ref(), display.as_ref()));
    }

    discover_socket(&PathBuf::from(runtime.as_os_str()))
}

/// Discover one live control socket when a process lacks `WAYLAND_DISPLAY`.
///
/// This only selects a socket when the runtime directory contains exactly one
/// live Knave session, avoiding guesses when multiple desktops are running.
fn discover_socket(runtime_path: &Path) -> Result<PathBuf, ClientError> {
    let control_dir = runtime_path.join("knave");
    let entries = match fs::read_dir(control_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(ClientError::NoDesktopSocket);
        }
        Err(error) => return Err(ClientError::Io(error)),
    };
    let mut candidates = Vec::new();
    for entry in entries {
        let entry = entry.map_err(ClientError::Io)?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(display) = name
            .strip_prefix("desktop-")
            .and_then(|name| name.strip_suffix(".sock"))
        else {
            continue;
        };
        let control_is_socket = match entry.file_type() {
            Ok(file_type) => file_type.is_socket(),
            // The compositor may have removed this entry during discovery.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(ClientError::Io(error)),
        };
        if !control_is_socket || !is_socket_path(&runtime_path.join(display))? {
            continue;
        }

        // A socket inode can remain after an unclean compositor exit. Probe
        // the listener before counting it; never unlink paths while discovery
        // is running because a compositor may be binding or restarting them.
        match UnixStream::connect(entry.path()) {
            Ok(stream) => drop(stream),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                ) =>
            {
                continue;
            }
            Err(error) => return Err(ClientError::Io(error)),
        }
        candidates.push(entry.path());
    }
    let Some(path) = candidates.pop() else {
        return Err(ClientError::NoDesktopSocket);
    };
    if !candidates.is_empty() {
        return Err(ClientError::AmbiguousDesktopSocket);
    }
    Ok(path)
}

fn is_socket_path(path: &Path) -> Result<bool, ClientError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.file_type().is_socket()),
        // Concurrent compositor shutdown makes this pair unavailable.
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(ClientError::Io(error)),
    }
}

pub fn socket_path_for_display(runtime: &OsStr, display: &OsStr) -> PathBuf {
    let display = display.to_string_lossy().replace(['/', '\\'], "_");
    PathBuf::from(runtime)
        .join("knave")
        .join(format!("desktop-{display}.sock"))
}

pub struct DesktopClient {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl DesktopClient {
    pub fn connect() -> Result<Self, ClientError> {
        Self::connect_to_path(&socket_path()?)
    }

    pub fn connect_to_path(path: &Path) -> Result<Self, ClientError> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        Ok(Self {
            reader: BufReader::new(stream.try_clone()?),
            writer: stream,
        })
    }

    pub fn request(&mut self, request: &DesktopRequest) -> Result<DesktopResponse, ClientError> {
        serde_json::to_writer(&mut self.writer, request)?;
        self.writer.write_all(b"\n")?;
        self.writer.flush()?;

        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Err(ClientError::Disconnected);
        }
        let response: DesktopResponse = serde_json::from_str(&line)?;
        match response {
            DesktopResponse::Error(error) => Err(ClientError::Remote(error)),
            response => Ok(response),
        }
    }
}

/// Maximum UTF-8 bytes in one subscription snapshot, including its newline.
pub const MAX_SNAPSHOT_FRAME_BYTES: u64 = 16 * 1024 * 1024;

/// Dropping the stream disconnects; this handle also interrupts a blocked reader.
pub struct SubscriptionCancel(UnixStream);
impl SubscriptionCancel {
    pub fn cancel(&self) -> io::Result<()> {
        self.0.shutdown(Shutdown::Both)
    }
}

/// Subscription stream. The first frame is a complete initial state;
/// subsequent frames replace it. Intermediate states may be coalesced.
/// Event frames are interleaved and carry no snapshot state. Shortcut
/// activated/deactivated pairs are preserved in a bounded queue; other events
/// may coalesce. Consume them with `next_event`, or let `next_snapshot` skip
/// them. Use a separate DesktopClient for commands and preview requests.
pub struct DesktopSubscription {
    reader: BufReader<UnixStream>,
    initial: Option<DesktopSnapshot>,
    poisoned: bool,
}
impl DesktopSubscription {
    pub fn connect() -> Result<Self, ClientError> {
        Self::connect_to_path(&socket_path()?)
    }

    /// Waits for the next frame, whether a snapshot or an event.
    pub fn next_update(&mut self) -> Result<DesktopResponse, ClientError> {
        if let Some(snapshot) = self.initial.take() {
            return Ok(DesktopResponse::Snapshot(snapshot));
        }
        match self.read_frame()? {
            update @ (DesktopResponse::Snapshot(_) | DesktopResponse::Event(_)) => Ok(update),
            _ => Err(ClientError::UnexpectedResponse),
        }
    }

    /// Connects to an explicit desktop socket, for session-owned consumers
    /// that resolve the compositor display themselves instead of through
    /// the environment.
    pub fn connect_to_path(path: &Path) -> Result<Self, ClientError> {
        let mut stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        serde_json::to_writer(&mut stream, &DesktopRequest::Subscribe)?;
        stream.write_all(b"\n")?;
        let mut subscription = Self {
            reader: BufReader::new(stream),
            initial: None,
            poisoned: false,
        };
        subscription.initial = Some(subscription.next_snapshot()?);
        // A healthy idle desktop sends nothing. Cancellation shuts down this socket.
        subscription.reader.get_ref().set_read_timeout(None)?;
        Ok(subscription)
    }

    pub fn cancel_handle(&self) -> Result<SubscriptionCancel, ClientError> {
        Ok(SubscriptionCancel(self.reader.get_ref().try_clone()?))
    }

    pub fn next_snapshot(&mut self) -> Result<DesktopSnapshot, ClientError> {
        match self.initial.take() {
            Some(snapshot) => Ok(snapshot),
            None => loop {
                match self.read_frame()? {
                    DesktopResponse::Event(_) => continue,
                    DesktopResponse::Snapshot(snapshot) => break Ok(snapshot),
                    _ => break Err(ClientError::UnexpectedResponse),
                }
            },
        }
    }

    /// Blocks until an event frame arrives, skipping snapshot frames. Events
    /// raise while any earlier event unread are coalesced by the sender, so
    /// this returns the newest pending event, not a sequence.
    pub fn next_event(&mut self) -> Result<DesktopEvent, ClientError> {
        loop {
            match self.read_frame()? {
                DesktopResponse::Event(event) => break Ok(event),
                DesktopResponse::Snapshot(_) => continue,
                _ => break Err(ClientError::UnexpectedResponse),
            }
        }
    }

    fn read_frame(&mut self) -> Result<DesktopResponse, ClientError> {
        next_response(&mut self.reader, &mut self.poisoned)
    }
}

/// Reads one newline-terminated JSON response frame. The caller owns the
/// poisoned flag because an oversized frame cannot be recovered from a stream.
fn next_response<R: BufRead>(
    reader: &mut R,
    poisoned: &mut bool,
) -> Result<DesktopResponse, ClientError> {
    if *poisoned {
        return Err(ClientError::FrameTooLarge);
    }
    let mut line = String::new();
    let mut taken = reader.by_ref().take(MAX_SNAPSHOT_FRAME_BYTES + 1);
    let bytes = taken.read_line(&mut line)?;
    if bytes == 0 {
        return Err(ClientError::Disconnected);
    }
    if bytes as u64 > MAX_SNAPSHOT_FRAME_BYTES {
        // The unread tail still belongs to this frame; it cannot be parsed safely.
        *poisoned = true;
        return Err(ClientError::FrameTooLarge);
    }
    if !line.ends_with('\n') {
        return Err(ClientError::Disconnected);
    }
    match serde_json::from_str(&line)? {
        DesktopResponse::Error(error) => Err(ClientError::Remote(error)),
        response => Ok(response),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn interaction_commands_roundtrip_and_default_target() {
        for command in [
            DesktopCommand::Screenshot {
                mode: ScreenshotMode::Region,
                destination: ScreenshotDestination::Save,
            },
            DesktopCommand::Screenshot {
                mode: ScreenshotMode::Window,
                destination: ScreenshotDestination::Clipboard,
            },
            DesktopCommand::MoveFocusedToWorkspace {
                workspace: WorkspaceId(2),
            },
            DesktopCommand::MoveFocusedToNextMonitor,
            DesktopCommand::MoveFocusedToPreviousMonitor,
            DesktopCommand::FocusNextMonitor,
            DesktopCommand::FocusPreviousMonitor,
            DesktopCommand::ResizeMaster { delta: -80 },
            DesktopCommand::SetMasterPosition {
                position: MasterPosition::Top,
            },
            DesktopCommand::CycleMasterPosition {
                direction: FocusCycleDirection::Next,
            },
            DesktopCommand::CycleMasterPosition {
                direction: FocusCycleDirection::Previous,
            },
            DesktopCommand::PromoteMaster,
            DesktopCommand::ResetLayout,
            DesktopCommand::ToggleOverview,
            DesktopCommand::PreviousWorkspace,
            DesktopCommand::NextWorkspace,
            DesktopCommand::LastWorkspace,
            DesktopCommand::ResetMaster,
            DesktopCommand::FocusCycle {
                direction: FocusCycleDirection::Next,
            },
            DesktopCommand::FocusCycle {
                direction: FocusCycleDirection::Previous,
            },
            DesktopCommand::FocusDirection {
                direction: CardinalDirection::Left,
            },
            DesktopCommand::FocusDirection {
                direction: CardinalDirection::Right,
            },
            DesktopCommand::FocusDirection {
                direction: CardinalDirection::Up,
            },
            DesktopCommand::FocusDirection {
                direction: CardinalDirection::Down,
            },
            DesktopCommand::MoveDirection {
                direction: CardinalDirection::Left,
            },
            DesktopCommand::MoveDirection {
                direction: CardinalDirection::Right,
            },
            DesktopCommand::MoveDirection {
                direction: CardinalDirection::Up,
            },
            DesktopCommand::MoveDirection {
                direction: CardinalDirection::Down,
            },
            DesktopCommand::MoveWindow {
                target: WindowTarget::Pointer,
            },
            DesktopCommand::ResizeWindow {
                target: WindowTarget::Window(WindowId(4)),
                edge: Some(ResizeEdge::BottomRight),
            },
            DesktopCommand::ToggleFloatingFocused,
            DesktopCommand::ControlOverviewWindow {
                window: WindowId(4),
                control: OverviewWindowAction::ToggleFloating,
            },
            DesktopCommand::MoveOverviewWindowToWorkspace {
                window: WindowId(4),
                source: WorkspaceId(1),
                destination: WorkspaceId(3),
            },
        ] {
            let wire = serde_json::to_value(&command).unwrap();
            assert_eq!(
                serde_json::from_value::<DesktopCommand>(wire).unwrap(),
                command
            );
        }
        assert_eq!(
            serde_json::from_str::<DesktopCommand>(r#"{"action":"move-window"}"#).unwrap(),
            DesktopCommand::MoveWindow {
                target: WindowTarget::Focused
            }
        );
        assert!(
            serde_json::from_str::<DesktopCommand>(r#"{"action":"resize-window","edge":"bogus"}"#)
                .is_err()
        );
    }

    #[test]
    fn overview_window_move_names_window_and_both_workspaces() {
        assert_eq!(
            serde_json::to_string(&DesktopCommand::MoveOverviewWindowToWorkspace {
                window: WindowId(4),
                source: WorkspaceId(1),
                destination: WorkspaceId(3),
            })
            .unwrap(),
            r#"{"action":"move-overview-window-to-workspace","window":4,"source":1,"destination":3}"#
        );
    }

    #[test]
    fn explicit_socket_connect_reports_missing_server() {
        let directory = tempfile::tempdir().unwrap();
        let error = DesktopSubscription::connect_to_path(&directory.path().join("absent.sock"))
            .err()
            .expect("connect to an absent socket fails");
        assert!(!matches!(error, ClientError::MissingEnvironment(_)));
    }

    #[test]
    fn request_is_one_json_line() {
        let request = DesktopRequest::Dispatch(DesktopCommand::FocusWorkspace {
            workspace: WorkspaceId(2),
        });
        let encoded = serde_json::to_string(&request).unwrap();
        assert_eq!(
            encoded,
            r#"{"type":"dispatch","payload":{"action":"focus-workspace","workspace":2}}"#
        );
        assert_eq!(
            serde_json::from_str::<DesktopRequest>(&encoded).unwrap(),
            request
        );
    }

    #[test]
    fn subscription_request_has_no_api_version() {
        assert_eq!(
            serde_json::to_string(&DesktopRequest::Subscribe).unwrap(),
            r#"{"type":"subscribe"}"#
        );
    }

    #[test]
    fn xwayland_status_round_trips() {
        let statuses = [
            XWaylandStatus::Starting,
            XWaylandStatus::Available {
                display: ":3".into(),
            },
            XWaylandStatus::Unavailable,
        ];
        for status in statuses {
            let response = DesktopResponse::XWaylandStatus(status);
            let encoded = serde_json::to_string(&response).unwrap();
            assert_eq!(
                serde_json::from_str::<DesktopResponse>(&encoded).unwrap(),
                response
            );
        }
        assert_eq!(
            serde_json::to_string(&DesktopRequest::Query(DesktopQuery::XWaylandStatus)).unwrap(),
            r#"{"type":"query","payload":{"query":"x-wayland-status"}}"#
        );
    }

    #[test]
    fn version_response_reports_only_the_component_package() {
        let response = DesktopResponse::Version {
            component: "villain 0.1.0".into(),
        };
        let encoded = serde_json::to_string(&response).unwrap();
        assert_eq!(
            encoded,
            r#"{"type":"version","payload":{"component":"villain 0.1.0"}}"#
        );
        assert!(!encoded.contains("protocol"));
    }

    #[test]
    fn keybinds_query_and_response_round_trip() {
        let query = DesktopRequest::Query(DesktopQuery::Keybinds);
        let encoded_query = serde_json::to_string(&query).unwrap();
        assert_eq!(
            encoded_query,
            r#"{"type":"query","payload":{"query":"keybinds"}}"#
        );
        assert_eq!(
            serde_json::from_str::<DesktopRequest>(&encoded_query).unwrap(),
            query
        );

        let response = DesktopResponse::Keybinds(KeybindsInfo {
            modkey: "Super".into(),
            bindings: vec![KeybindSummary {
                raw_keys: "MOD+Q".into(),
                keys: "Super+Q".into(),
                dispatch: "close".into(),
                args: Vec::new(),
                custom: false,
            }],
            global_shortcuts: vec![GlobalShortcutSummary {
                app_id: "com.example.Dictation".into(),
                session_handle: "/org/freedesktop/portal/desktop/session/1".into(),
                shortcut_id: "dictation-F10".into(),
                raw_keys: "F10".into(),
                keys: "F10".into(),
            }],
        });
        let encoded_response = serde_json::to_string(&response).unwrap();
        assert_eq!(
            serde_json::from_str::<DesktopResponse>(&encoded_response).unwrap(),
            response
        );
    }

    #[test]
    fn event_frames_are_one_json_line() {
        let encoded =
            serde_json::to_string(&DesktopResponse::Event(DesktopEvent::ConfigurationReloaded))
                .unwrap();
        assert_eq!(
            encoded,
            r#"{"type":"event","payload":{"event":"configuration-reloaded"}}"#
        );
        assert_eq!(
            serde_json::from_str::<DesktopResponse>(&encoded).unwrap(),
            DesktopResponse::Event(DesktopEvent::ConfigurationReloaded)
        );
    }

    #[test]
    fn snapshot_readers_skip_interleaved_event_frames() {
        let snapshot = DesktopSnapshot {
            outputs: Vec::new(),
            generation: 2,
            overview_visible: false,
            overview_layout: None,
            workspaces: Vec::new(),
            windows: Vec::new(),
        };
        let (mut writer, reader) = UnixStream::pair().unwrap();
        for frame in [
            DesktopResponse::Event(DesktopEvent::ConfigurationReloaded),
            DesktopResponse::Snapshot(snapshot.clone()),
        ] {
            serde_json::to_writer(&writer, &frame).unwrap();
            writer.write_all(b"\n").unwrap();
        }
        let mut subscription = DesktopSubscription {
            reader: BufReader::new(reader),
            initial: Some(snapshot),
            poisoned: false,
        };
        assert_eq!(subscription.next_snapshot().unwrap().generation, 2);
        assert!(subscription.next_event().unwrap() == DesktopEvent::ConfigurationReloaded);
    }

    #[test]
    fn maximize_commands_have_distinct_wire_actions() {
        for (command, action) in [
            (DesktopCommand::MaximizeFocused, "maximize-focused"),
            (DesktopCommand::UnmaximizeFocused, "unmaximize-focused"),
            (
                DesktopCommand::ToggleMaximizeFocused,
                "toggle-maximize-focused",
            ),
        ] {
            let value = serde_json::to_value(&command).unwrap();
            assert_eq!(value["action"], action);
            assert_eq!(
                serde_json::from_value::<DesktopCommand>(value).unwrap(),
                command
            );
        }
    }

    #[test]
    fn socket_is_scoped_to_knave_and_wayland_display() {
        assert_eq!(
            socket_path_for_display(OsStr::new("/run/user/1000"), OsStr::new("wayland-2")),
            PathBuf::from("/run/user/1000/knave/desktop-wayland-2.sock")
        );
    }

    #[test]
    fn missing_display_discovers_the_unique_live_knave_socket() {
        let runtime = tempfile::tempdir().unwrap();
        let control = runtime.path().join("knave");
        fs::create_dir(&control).unwrap();
        let _wayland = UnixListener::bind(runtime.path().join("wayland-7")).unwrap();
        let _desktop = UnixListener::bind(control.join("desktop-wayland-7.sock")).unwrap();

        assert_eq!(
            discover_socket(runtime.path()).unwrap(),
            control.join("desktop-wayland-7.sock")
        );
    }

    #[test]
    fn missing_display_rejects_multiple_live_knave_sockets() {
        let runtime = tempfile::tempdir().unwrap();
        let control = runtime.path().join("knave");
        fs::create_dir(&control).unwrap();
        let _wayland_1 = UnixListener::bind(runtime.path().join("wayland-1")).unwrap();
        let _desktop_1 = UnixListener::bind(control.join("desktop-wayland-1.sock")).unwrap();
        let _wayland_2 = UnixListener::bind(runtime.path().join("wayland-2")).unwrap();
        let _desktop_2 = UnixListener::bind(control.join("desktop-wayland-2.sock")).unwrap();

        assert!(matches!(
            discover_socket(runtime.path()),
            Err(ClientError::AmbiguousDesktopSocket)
        ));
    }

    #[test]
    fn missing_display_ignores_stale_socket_pairs() {
        let runtime = tempfile::tempdir().unwrap();
        let control = runtime.path().join("knave");
        fs::create_dir(&control).unwrap();
        let stale_wayland_path = runtime.path().join("wayland-stale");
        let stale_control_path = control.join("desktop-wayland-stale.sock");
        drop(UnixListener::bind(&stale_wayland_path).unwrap());
        drop(UnixListener::bind(&stale_control_path).unwrap());
        let _wayland = UnixListener::bind(runtime.path().join("wayland-live")).unwrap();
        let _desktop = UnixListener::bind(control.join("desktop-wayland-live.sock")).unwrap();

        assert!(
            fs::symlink_metadata(stale_wayland_path)
                .unwrap()
                .file_type()
                .is_socket()
        );
        assert!(
            fs::symlink_metadata(stale_control_path)
                .unwrap()
                .file_type()
                .is_socket()
        );
        assert_eq!(
            discover_socket(runtime.path()).unwrap(),
            control.join("desktop-wayland-live.sock")
        );
    }

    #[test]
    fn display_name_cannot_escape_runtime_directory() {
        assert_eq!(
            socket_path_for_display(OsStr::new("/tmp/runtime"), OsStr::new("../wayland-2")),
            PathBuf::from("/tmp/runtime/knave/desktop-.._wayland-2.sock")
        );
    }
    #[test]
    fn native_arguments_parse() {
        assert_eq!("region".parse(), Ok(ScreenshotMode::Region));
        assert_eq!("output".parse(), Ok(ScreenshotMode::Output));
        assert_eq!("window".parse(), Ok(ScreenshotMode::Window));
        assert!("invalid".parse::<ScreenshotMode>().is_err());
        assert_eq!("save".parse(), Ok(ScreenshotDestination::Save));
        assert_eq!("clipboard".parse(), Ok(ScreenshotDestination::Clipboard));
        assert!("invalid".parse::<ScreenshotDestination>().is_err());
        assert_eq!("next".parse(), Ok(FocusCycleDirection::Next));
        assert_eq!("previous".parse(), Ok(FocusCycleDirection::Previous));
        assert!("invalid".parse::<FocusCycleDirection>().is_err());
        assert_eq!("left".parse(), Ok(CardinalDirection::Left));
        assert_eq!("right".parse(), Ok(CardinalDirection::Right));
        assert_eq!("up".parse(), Ok(CardinalDirection::Up));
        assert_eq!("down".parse(), Ok(CardinalDirection::Down));
        assert!("invalid".parse::<CardinalDirection>().is_err());
    }
}
