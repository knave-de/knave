//! Knave-owned Wayland layer-shell and wgpu runtime.

mod application;
mod clipboard;
pub mod color_picker;
mod cursor;
mod focused_app;
mod gpu;
mod harness_ready;
mod ime;
pub mod notifications;
pub mod quick_settings;
pub mod session_lock;
mod shm_layer;
mod snapshot;
mod theme;
pub mod tray;
pub mod tray_menu;
pub use application::{
    Application, HostRequest, HostSurface, KeyboardMode, SurfaceLayer, SurfaceOptions,
    SurfacePosition, Waker, run_application, run_application_on_output, run_application_with_theme,
    run_host,
};
use gpu::GpuContext;
use knave_ui::toolkit::{Input, KeyModifiers};
pub use shm_layer::{ShmLayerApp, run_shm_layer};
use snapshot::SnapshotWorker;

use std::{
    io::Cursor,
    num::NonZeroU32,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use base64::Engine;
use knave_desktop_api::{
    ClientError, DesktopClient, DesktopCommand, DesktopQuery, DesktopRequest, DesktopResponse,
    DesktopSnapshot, OverviewPane, WorkspaceId, WorkspacePreview,
};
use knave_renderer::{RenderList, WgpuPainter};
use knave_shell_ui::{MAX_SEARCH_QUERY, UiAction, UiScene, WorkspacePreviewImage};
use knave_ui::UiImage;
use smithay_client_toolkit::reexports::{
    calloop::{EventLoop, channel},
    calloop_wayland_source::WaylandSource,
};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData},
    delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Modifiers, RawModifiers},
        pointer::{
            BTN_LEFT, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer,
        },
    },
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
    shm::{Shm, ShmHandler},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface},
};
use wayland_protocols::wp::{
    fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1},
    viewporter::client::{wp_viewport, wp_viewporter},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellRole {
    Bar,
    Overview,
}

impl ShellRole {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "bar" => Some(Self::Bar),
            "overview" => Some(Self::Overview),
            _ => None,
        }
    }

    fn layer(self) -> Layer {
        match self {
            Self::Bar => Layer::Top,
            Self::Overview => Layer::Overlay,
        }
    }

    fn namespace(self) -> &'static str {
        match self {
            Self::Bar => "knave-shell-bar",
            Self::Overview => "knave-shell-overview",
        }
    }

    fn keyboard_interactivity(self) -> KeyboardInteractivity {
        match self {
            Self::Bar => KeyboardInteractivity::None,
            Self::Overview => KeyboardInteractivity::Exclusive,
        }
    }

    fn requested_size(self) -> (u32, u32) {
        match self {
            Self::Bar => (0, knave_shell_ui::status_bar::STATUS_BAR_HEIGHT as u32),
            Self::Overview => (0, 0),
        }
    }

    fn anchors(self) -> Anchor {
        match self {
            Self::Bar => Anchor::TOP | Anchor::LEFT | Anchor::RIGHT,
            Self::Overview => Anchor::TOP | Anchor::RIGHT | Anchor::BOTTOM | Anchor::LEFT,
        }
    }

    fn exclusive_zone(self) -> i32 {
        match self {
            Self::Bar => knave_shell_ui::status_bar::STATUS_BAR_HEIGHT as i32,
            Self::Overview => -1,
        }
    }

    fn scene(self, revision: u64, width: f32, height: f32, input: SceneInput<'_>) -> UiScene {
        match self {
            Self::Bar => UiScene::bar_with_snapshot(revision, width, height, input.snapshot),
            Self::Overview => UiScene::overview_with_snapshot_and_search(
                revision,
                width,
                height,
                input.snapshot,
                input.query,
                input.selected,
                input.previews,
            ),
        }
    }
}

#[derive(Debug)]
struct SceneInput<'a> {
    snapshot: Option<&'a DesktopSnapshot>,
    query: &'a str,
    selected: usize,
    previews: &'a [WorkspacePreviewImage],
}

#[derive(Debug, thiserror::Error)]
pub enum WaylandError {
    #[error("invalid surface options: {0}")]
    InvalidOptions(&'static str),
    #[error("could not connect to the Knave Wayland compositor: {0}")]
    Connect(String),
    #[error("could not enumerate Wayland globals: {0}")]
    Globals(String),
    #[error("wl_compositor is unavailable: {0}")]
    Compositor(String),
    #[error("wl_shm is unavailable: {0}")]
    Shm(String),
    #[error("wlr-layer-shell is unavailable: {0}")]
    LayerShell(String),
    #[error("no compatible GPU adapter was found: {0}")]
    Adapter(String),
    #[error("could not create the GPU device: {0}")]
    Device(String),
    #[error("the Wayland surface has no supported configuration")]
    SurfaceConfiguration,
    #[error("Wayland dispatch failed: {0}")]
    Dispatch(String),
    #[error("could not signal desktop harness readiness: {0}")]
    HarnessReadiness(#[source] std::io::Error),
}

const MAX_PREVIEWS: usize = 3;
const MAX_PREVIEW_PIXELS: u64 = 36 * 1024 * 1024;
const MAX_PREVIEW_BASE64_LENGTH: usize = 192 * 1024 * 1024;

enum RuntimeWake {
    Redraw,
}

type WakeSender = channel::SyncSender<RuntimeWake>;

#[derive(Debug)]
struct PreviewUpdate {
    generation: u64,
    previews: Vec<WorkspacePreviewImage>,
}

enum PreviewCommand {
    Refresh {
        generation: u64,
        workspaces: Vec<WorkspaceId>,
        size: [u32; 2],
    },
}

struct PreviewWorker {
    commands: Option<SyncSender<PreviewCommand>>,
    updates: Arc<Mutex<Option<PreviewUpdate>>>,
    thread: Option<JoinHandle<()>>,
}

impl PreviewWorker {
    fn start(wake: WakeSender) -> Self {
        let (commands, command_rx) = mpsc::sync_channel(1);
        let updates = Arc::new(Mutex::new(None));
        let update_slot = Arc::clone(&updates);
        let thread = thread::spawn(move || {
            let mut client = None;
            while let Ok(command) = command_rx.recv() {
                match command {
                    PreviewCommand::Refresh {
                        generation,
                        mut workspaces,
                        size,
                    } => {
                        workspaces.truncate(MAX_PREVIEWS);
                        let previews = query_previews(&mut client, &workspaces, size);
                        if let Ok(mut slot) = update_slot.lock() {
                            *slot = Some(PreviewUpdate {
                                generation,
                                previews,
                            });
                            let _ = wake.try_send(RuntimeWake::Redraw);
                        }
                    }
                }
            }
        });
        Self {
            commands: Some(commands),
            updates,
            thread: Some(thread),
        }
    }

    fn request_refresh(
        &self,
        generation: u64,
        workspaces: Vec<WorkspaceId>,
        size: [u32; 2],
    ) -> bool {
        self.commands
            .as_ref()
            .unwrap()
            .try_send(PreviewCommand::Refresh {
                generation,
                workspaces,
                size,
            })
            .is_ok()
    }

    fn latest(&self) -> Option<PreviewUpdate> {
        self.updates.lock().ok()?.take()
    }
}

impl Drop for PreviewWorker {
    fn drop(&mut self) {
        self.commands.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn query_previews(
    client: &mut Option<DesktopClient>,
    workspaces: &[WorkspaceId],
    size: [u32; 2],
) -> Vec<WorkspacePreviewImage> {
    if workspaces.is_empty() {
        return Vec::new();
    }
    if client.is_none() {
        *client = DesktopClient::connect().ok();
    }
    let Some(_) = client.as_mut() else {
        return Vec::new();
    };

    let mut previews = Vec::with_capacity(workspaces.len().min(MAX_PREVIEWS));
    let mut failed = false;
    for workspace in workspaces.iter().take(MAX_PREVIEWS).copied() {
        let response = client
            .as_mut()
            .expect("preview client was initialized")
            .request(&DesktopRequest::Query(DesktopQuery::WorkspacePreview {
                workspace,
                width: size[0],
                height: size[1],
            }));
        match response {
            Ok(DesktopResponse::WorkspacePreview(preview)) => {
                if let Some(preview) = decode_preview(preview, size) {
                    previews.push(preview);
                }
            }
            Ok(_) => {}
            Err(_) => {
                failed = true;
                break;
            }
        }
    }
    if failed {
        *client = None;
    }
    previews
}

fn decode_preview(preview: WorkspacePreview, size: [u32; 2]) -> Option<WorkspacePreviewImage> {
    if [preview.width, preview.height] != size {
        return None;
    }
    if preview.width == 0
        || preview.height == 0
        || u64::from(preview.width) * u64::from(preview.height) > MAX_PREVIEW_PIXELS
        || preview.png_base64.len() > MAX_PREVIEW_BASE64_LENGTH
    {
        return None;
    }
    let encoded = base64::engine::general_purpose::STANDARD
        .decode(preview.png_base64)
        .ok()?;
    let mut decoder = png::Decoder::new(Cursor::new(encoded));
    decoder.set_limits(png::Limits {
        bytes: MAX_PREVIEW_BASE64_LENGTH,
    });
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let pixel_count =
        u64::from(reader.info().width).checked_mul(u64::from(reader.info().height))?;
    if [reader.info().width, reader.info().height] != size
        || pixel_count == 0
        || pixel_count > MAX_PREVIEW_PIXELS
    {
        return None;
    }
    let max_bytes = usize::try_from(pixel_count.checked_mul(4)?).ok()?;
    let output_size = reader.output_buffer_size()?;
    if output_size > max_bytes {
        return None;
    }
    let mut buffer = vec![0; output_size];
    let info = reader.next_frame(&mut buffer).ok()?;
    if info.width != preview.width || info.height != preview.height {
        return None;
    }
    let data = &buffer[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => {
            buffer.truncate(info.buffer_size());
            buffer
        }
        png::ColorType::Rgb => data
            .chunks(3)
            .filter(|pixel| pixel.len() == 3)
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255])
            .collect(),
        png::ColorType::Grayscale => data
            .iter()
            .flat_map(|value| [*value, *value, *value, 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => data
            .chunks(2)
            .filter(|pixel| pixel.len() == 2)
            .flat_map(|pixel| [pixel[0], pixel[0], pixel[0], pixel[1]])
            .collect(),
        png::ColorType::Indexed => return None,
    };
    Some(WorkspacePreviewImage {
        workspace: preview.workspace,
        image: UiImage::from_rgba(info.width, info.height, rgba)?,
    })
}

/// One bounded IPC worker replaces the PNG preview worker for application overviews.
struct PaneWorker {
    commands: Option<SyncSender<Vec<OverviewPane>>>,
    errors: Receiver<String>,
    acknowledgements: Receiver<Vec<OverviewPane>>,
    thread: Option<JoinHandle<()>>,
}
impl PaneWorker {
    fn start(wake: WakeSender) -> Self {
        let (commands, receiver) = mpsc::sync_channel::<Vec<OverviewPane>>(1);
        let (errors_tx, errors) = mpsc::sync_channel(1);
        let (ack_tx, acknowledgements) = mpsc::sync_channel(1);
        let thread = thread::spawn(move || {
            const INITIAL_BACKOFF: Duration = Duration::from_millis(250);
            const MAX_BACKOFF: Duration = Duration::from_secs(5);
            let mut connection: Option<DesktopClient> = None;
            loop {
                // Release the server's client slot before its two-second idle timeout.
                let mut panes = if connection.is_some() {
                    match receiver.recv_timeout(Duration::from_secs(1)) {
                        Ok(panes) => panes,
                        Err(RecvTimeoutError::Timeout) => {
                            connection = None;
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                } else if let Ok(panes) = receiver.recv() {
                    panes
                } else {
                    return;
                };
                let mut backoff = INITIAL_BACKOFF;
                loop {
                    let reused = connection.is_some();
                    let result = (|| {
                        if connection.is_none() {
                            connection = Some(DesktopClient::connect()?);
                        }
                        let client = connection.as_mut().ok_or(ClientError::Disconnected)?;
                        client.request(&DesktopRequest::SetOverviewPanes {
                            panes: panes.clone(),
                        })
                    })();
                    if let Err(error) = &result
                        && !matches!(error, ClientError::Remote(_))
                    {
                        connection = None;
                        // A stale stream can retry this idempotent replacement once immediately.
                        if reused {
                            continue;
                        }
                    }
                    let retry = match result {
                        Ok(DesktopResponse::Ok) => {
                            let _ = ack_tx.try_send(panes.clone());
                            false
                        }
                        Ok(_) => {
                            let _ =
                                errors_tx.try_send("Unexpected overview pane response".to_owned());
                            false
                        }
                        Err(error) => {
                            let retryable =
                                !matches!(&error, ClientError::Remote(remote) if !remote.retryable);
                            if !retryable {
                                let _ = errors_tx.try_send(error.to_string());
                            }
                            retryable
                        }
                    };
                    if !retry {
                        let _ = wake.try_send(RuntimeWake::Redraw);
                        break;
                    }
                    match receiver.recv_timeout(backoff) {
                        Ok(newer) => {
                            panes = newer;
                            backoff = INITIAL_BACKOFF;
                        }
                        Err(RecvTimeoutError::Timeout) => {
                            backoff = (backoff * 2).min(MAX_BACKOFF);
                        }
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            }
        });
        Self {
            commands: Some(commands),
            errors,
            acknowledgements,
            thread: Some(thread),
        }
    }
    fn update(&self, panes: Vec<OverviewPane>) -> bool {
        self.commands
            .as_ref()
            .is_some_and(|sender| sender.try_send(panes).is_ok())
    }
    fn latest_ack(&self) -> Option<Vec<OverviewPane>> {
        self.acknowledgements.try_iter().last()
    }
    fn latest_error(&self) -> Option<String> {
        self.errors.try_iter().last()
    }
}
impl Drop for PaneWorker {
    fn drop(&mut self) {
        self.commands.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

enum ActionCommand {
    Dispatch(DesktopCommand),
}

struct ActionWorker {
    results: Receiver<Result<(), String>>,
    commands: Option<SyncSender<ActionCommand>>,
    thread: Option<JoinHandle<()>>,
}

impl ActionWorker {
    fn start(wake: WakeSender) -> Self {
        let (commands, command_rx) = mpsc::sync_channel(1);
        let (results_tx, results) = mpsc::sync_channel(1);
        let thread = thread::spawn(move || {
            while let Ok(command) = command_rx.recv() {
                match command {
                    ActionCommand::Dispatch(command) => {
                        let result = dispatch_action(command);
                        if let Err(error) = &result {
                            eprintln!("knave-shell: shell action failed: {error}");
                        }
                        let _ = results_tx.try_send(result);
                        let _ = wake.try_send(RuntimeWake::Redraw);
                    }
                }
            }
        });
        Self {
            results,
            commands: Some(commands),
            thread: Some(thread),
        }
    }

    fn dispatch(&self, command: DesktopCommand) -> Result<(), String> {
        self.commands
            .as_ref()
            .unwrap()
            .try_send(ActionCommand::Dispatch(command))
            .map_err(|_| "Desktop action queue is busy".into())
    }
    fn latest(&self) -> Option<Result<(), String>> {
        self.results.try_iter().last()
    }
}

impl Drop for ActionWorker {
    fn drop(&mut self) {
        self.commands.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn dispatch_action(command: DesktopCommand) -> Result<(), String> {
    // The compositor closes idle command sockets. Actions are infrequent, so
    // use a fresh connection and avoid sending through a stale stream.
    let mut client = DesktopClient::connect().map_err(|error| error.to_string())?;
    match client
        .request(&DesktopRequest::Dispatch(command))
        .map_err(|error| error.to_string())?
    {
        DesktopResponse::Ok => Ok(()),
        _ => Err("Unexpected desktop action response".into()),
    }
}

/// The compositor configures the panel for this output before D-Bus opens it.
fn place_panel(panel: knave_desktop_api::ShellPanel, output: String) -> Result<(), String> {
    dispatch_action(DesktopCommand::PlacePanel { panel, output })
}

/// Output selection for session-managed surfaces.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutputTarget {
    Compositor,
    /// Output position in the compositor's advertised layout order.
    Index(usize),
}

pub fn run(role: ShellRole) -> Result<(), WaylandError> {
    run_with_theme(role, knave_ui::toolkit::Theme::Dark)
}

/// Run a shell surface with the canonical Knave appearance preference applied.
pub fn run_with_theme(
    role: ShellRole,
    theme: knave_ui::toolkit::Theme,
) -> Result<(), WaylandError> {
    run_host(vec![HostSurface::role(role)], theme)
}

/// Outputs in the compositor's layout order, primary first. Outputs it has not
/// listed yet, such as one that was just plugged in, come last.
fn outputs_in_layout_order(
    output_state: &OutputState,
    layout: &[String],
) -> Vec<(wl_output::WlOutput, String)> {
    let mut outputs: Vec<_> = output_state
        .outputs()
        .filter_map(|output| {
            let name = output_state.info(&output).and_then(|info| info.name)?;
            Some((output, name))
        })
        .collect();
    outputs.sort_by_key(|(_, name)| {
        layout
            .iter()
            .position(|known| known == name)
            .unwrap_or(usize::MAX)
    });
    outputs
}

/// The outputs a per-output surface should exist on, given the ones it already
/// has. Until the compositor names the outputs that show the desktop, only the
/// first is used, so mirrored copies never get surfaces of their own.
fn desktop_surface_outputs(
    output_state: &OutputState,
    layout: Option<&[String]>,
    current: &[wl_output::WlOutput],
) -> Vec<wl_output::WlOutput> {
    let Some(layout) = layout.filter(|layout| !layout.is_empty()) else {
        return if current.is_empty() {
            output_state.outputs().take(1).collect()
        } else {
            current.to_vec()
        };
    };
    let mut wanted: Vec<_> = outputs_in_layout_order(output_state, layout)
        .into_iter()
        .filter(|(_, name)| layout.contains(name))
        .map(|(output, _)| output)
        .collect();
    // An output's name can arrive after its first surface was created.
    wanted.extend(
        current
            .iter()
            .filter(|output| {
                output_state
                    .info(output)
                    .and_then(|info| info.name)
                    .is_none()
            })
            .cloned(),
    );
    wanted
}

pub(crate) fn run_host_runtime(
    surfaces: Vec<HostSurface>,
    theme: knave_ui::toolkit::Theme,
) -> Result<(), WaylandError> {
    if surfaces.is_empty() {
        return Err(WaylandError::InvalidOptions(
            "host requires at least one surface",
        ));
    }

    let connection = Connection::connect_to_env().map_err(|error| {
        WaylandError::Connect(format!(
            "{error}; start the Knave compositor and use its WAYLAND_DISPLAY"
        ))
    })?;
    let (globals, event_queue) = registry_queue_init(&connection)
        .map_err(|error| WaylandError::Globals(error.to_string()))?;
    let queue_handle = event_queue.handle();

    let compositor = CompositorState::bind(&globals, &queue_handle)
        .map_err(|error| WaylandError::Compositor(error.to_string()))?;
    let shm =
        Shm::bind(&globals, &queue_handle).map_err(|error| WaylandError::Shm(error.to_string()))?;
    let layer_shell = LayerShell::bind(&globals, &queue_handle)
        .map_err(|error| WaylandError::LayerShell(error.to_string()))?;

    let fractional_scale_manager = globals
        .bind::<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, _, _>(
            &queue_handle,
            1..=1,
            (),
        )
        .ok();
    let viewporter_manager = globals
        .bind::<wp_viewporter::WpViewporter, _, _>(&queue_handle, 1..=1, ())
        .ok();

    // Bind seats before configuring any layer: capabilities must be dispatched
    // before configure can map the first buffer under an already-present pointer.
    let seat_state = SeatState::new(&globals, &queue_handle);
    let output_state = OutputState::new(&globals, &queue_handle);

    let any_uses_theme = surfaces.iter().any(|surface| {
        surface.factory.is_some() || surface.app.as_ref().is_none_or(|app| app.uses_theme())
    });
    let selected_theme = match if any_uses_theme {
        theme::Selection::startup()
    } else {
        Ok(theme::Selection::fallback(theme))
    } {
        Ok(selected) => selected,
        Err(error) => {
            eprintln!("knave-shell: theme: {error}; using toolkit defaults");
            theme::Selection::fallback(theme)
        }
    };

    let mut event_loop: EventLoop<Runtime> =
        EventLoop::try_new().map_err(|error| WaylandError::Dispatch(error.to_string()))?;
    WaylandSource::new(connection.clone(), event_queue)
        .insert(event_loop.handle())
        .map_err(|error| WaylandError::Dispatch(error.to_string()))?;
    let (wake_sender, wake_channel) = channel::sync_channel(1);
    let wake_queue_handle = queue_handle.clone();
    event_loop
        .handle()
        .insert_source(wake_channel, move |event, _, state| match event {
            channel::Event::Msg(RuntimeWake::Redraw) => state.request_draw_all(&wake_queue_handle),
            channel::Event::Closed => state.exit = true,
        })
        .map_err(|error| WaylandError::Dispatch(error.to_string()))?;

    let any_desktop = surfaces.iter().any(|surface| {
        surface.factory.is_some()
            || surface.options.is_none()
            || surface.app.as_ref().is_some_and(|app| app.uses_desktop())
    });
    let any_legacy_overview = surfaces
        .iter()
        .any(|surface| surface.options.is_none() && surface.role == ShellRole::Overview);
    let any_app_overview = surfaces
        .iter()
        .any(|surface| surface.app.is_some() && surface.role == ShellRole::Overview);
    let has_bar = surfaces.iter().any(|surface| {
        (surface.options.is_none() && surface.role == ShellRole::Bar)
            || surface
                .app
                .as_ref()
                .is_some_and(|app| app.uses_status_bar())
    });
    let notification_bar = has_bar
        && std::env::var_os("KNAVE_NOTIFICATIONS_ENABLED").as_deref()
            != Some(std::ffi::OsStr::new("0"));
    let tray_bar = has_bar;

    let mut slots = Vec::with_capacity(surfaces.len());
    let mut per_output_templates = Vec::new();
    let mut next_slot_id = 0usize;
    for surface_spec in surfaces {
        let HostSurface {
            role,
            output: output_target,
            options,
            mut app,
            factory,
        } = surface_spec;
        if factory.is_some() || (role == ShellRole::Bar && options.is_none()) {
            per_output_templates.push(PerOutputTemplate { options, factory });
            continue;
        }
        let slot_id = next_slot_id;
        next_slot_id = next_slot_id.wrapping_add(1);
        let output = match output_target {
            OutputTarget::Compositor => None,
            OutputTarget::Index(index) => {
                Some(output_state.outputs().nth(index).ok_or_else(|| {
                    WaylandError::Globals("the requested output is unavailable".into())
                })?)
            }
        };
        let wl_surface = compositor.create_surface(&queue_handle);
        let (fractional_scale, viewport) = match (
            fractional_scale_manager.as_ref(),
            viewporter_manager.as_ref(),
        ) {
            (Some(scale_manager), Some(viewport_manager)) => (
                Some(scale_manager.get_fractional_scale(&wl_surface, &queue_handle, slot_id)),
                Some(viewport_manager.get_viewport(&wl_surface, &queue_handle, ())),
            ),
            _ => (None, None),
        };
        let layer = layer_shell.create_layer_surface(
            &queue_handle,
            wl_surface,
            options
                .as_ref()
                .map_or_else(|| role.layer(), |options| options.layer.wayland()),
            Some(
                options
                    .as_ref()
                    .map_or(role.namespace(), |o| o.namespace.as_str()),
            ),
            output.as_ref(),
        );
        apply_layer_settings(&layer, role, options.as_ref());
        if fractional_scale.is_some() && viewport.is_some() {
            layer.wl_surface().set_buffer_scale(1);
        }
        layer.commit();

        if let Some(app) = &mut app {
            app.bar_config_changed(&selected_theme.bar);
            if app.uses_theme() {
                app.theme_policy_changed(selected_theme.policy, &selected_theme.css)
                    .map_err(|error| WaylandError::Dispatch(format!("theme: {error}")))?;
            }
            if app.uses_status_bar() {
                app.notifications_enabled(notification_bar);
            }
            app.set_waker(application::Waker::new(wake_sender.clone()));
        }

        let harness_ready = harness_ready::ReadySignal::from_env(
            options
                .as_ref()
                .map_or(role.namespace(), |options| options.namespace.as_str()),
            output_target,
        );
        slots.push(SurfaceSlot {
            id: slot_id,
            template_index: None,
            bound_output: None,
            harness_ready,
            harness_frame: Default::default(),
            role,
            secondary: false,
            bar_hovered: false,
            options,
            app,
            wgpu_surface: None,
            surface_format: None,
            wgpu_configured: false,
            layer,
            fractional_scale,
            viewport,
            surface_output: None,
            app_input_region: None,
            app_keyboard_mode: None,
            integer_scale: 1,
            preferred_scale: 1.0,
            focused_icon_key: None,
            focused_icon_token: 0,
            focused_icon_request: None,
            focused_app_icon: None,
            pane_in_flight: false,
            pane_requested: None,
            pane_acknowledged: None,
            previews: Vec::new(),
            preview_generation: 0,
            preview_requested: Vec::new(),
            preview_size: [0, 0],
            preview_refresh: true,
            search_query: String::new(),
            search_index: 0,
            scene: UiScene::new(0),
            render_list: RenderList::default(),
            scene_dirty: true,
            width: 1,
            height: 1,
            revision: 0,
            frame_pending: false,
            configured: false,
            surface_buffer_attached: false,
            closed: false,
        });
    }

    // Recheck after watch registration so an edit during startup cannot be missed.
    let theme_pending = Arc::new(AtomicBool::new(any_uses_theme));
    let pending = theme_pending.clone();
    let theme_wake = Waker::new(wake_sender.clone());
    let theme_watcher = any_uses_theme
        .then(|| {
            knave_ui::toolkit::theme_file::FileWatcher::start(theme::watch_paths, move || {
                pending.store(true, Ordering::Release);
                theme_wake.wake();
            })
            .map_err(|error| eprintln!("knave-shell: theme reload unavailable: {error}"))
            .ok()
        })
        .flatten();

    let clipboard_manager =
        smithay_client_toolkit::data_device_manager::DataDeviceManagerState::bind(
            &globals,
            &queue_handle,
        )
        .ok();
    let ime_manager = globals
        .bind::<wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3, _, _>(&queue_handle, 1..=1, ())
        .ok();

    let mut state = Runtime {
        harness_error: None,
        wake_sender: wake_sender.clone(),
        slots,
        per_output_templates,
        next_slot_id,
        gpu: None,
        connection: connection.clone(),
        compositor,
        layer_shell,
        shm,
        fractional_scale_manager,
        viewporter_manager,
        cursor: cursor::CursorState::default(),
        ime: ime::Ime::new(ime_manager),
        clipboard: clipboard::Clipboard::new(clipboard_manager),
        loop_handle: event_loop.handle(),
        registry_state: RegistryState::new(&globals),
        output_state,
        seat_state,
        active_seat: None,
        keyboard: None,
        pointer: None,
        pointer_slot: None,
        keyboard_slot: None,
        last_action_slot: None,
        modifiers: KeyModifiers::default(),
        bar_config: selected_theme.bar,
        notification_config: selected_theme.notifications,
        theme_policy: selected_theme.policy,
        user_theme_css: selected_theme.css,
        theme_pending,
        _theme_watcher: theme_watcher,
        notification_client: notification_bar.then(|| {
            notifications::NotificationClient::start_summary(Waker::new(wake_sender.clone()))
        }),
        notification_snapshot: None,
        quick_settings_client: tray_bar
            .then(|| quick_settings::QuickSettingsClient::start(Waker::new(wake_sender.clone()))),
        tray_client: tray_bar.then(|| tray::TrayClient::start(Waker::new(wake_sender.clone()))),
        system_status: Default::default(),
        applets: Vec::new(),
        snapshot_worker: any_desktop.then(|| SnapshotWorker::start(wake_sender.clone())),
        focused_icon_worker: tray_bar
            .then(|| focused_app::Worker::start(Waker::new(wake_sender.clone()))),
        action_worker: any_desktop.then(|| ActionWorker::start(wake_sender.clone())),
        preview_worker: any_legacy_overview.then(|| PreviewWorker::start(wake_sender.clone())),
        pane_worker: (any_desktop && any_app_overview)
            .then(|| PaneWorker::start(wake_sender.clone())),
        snapshot: None,
        exit: false,
    };
    state.sync_per_output_slots(&queue_handle);

    let mut last_minute = None;
    while !state.exit {
        // Hidden Overview gets a fresh clock when it maps again.
        let visible_clock = state
            .slots
            .iter()
            .any(|slot| !slot.closed && slot.is_status_bar() && slot.is_visible());
        let timeout = if visible_clock {
            let elapsed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let minute = elapsed.as_secs() / 60;
            if last_minute.replace(minute).is_some_and(|old| old != minute) {
                for slot in &mut state.slots {
                    if !slot.closed && slot.is_status_bar() {
                        slot.scene_dirty = true;
                    }
                }
                state.request_draw_all(&queue_handle);
                continue;
            }
            Some(
                Duration::from_secs(60 - elapsed.as_secs() % 60)
                    - Duration::from_nanos(elapsed.subsec_nanos().into()),
            )
        } else {
            last_minute = None;
            None
        };
        event_loop
            .dispatch(timeout, &mut state)
            .map_err(|error| WaylandError::Dispatch(error.to_string()))?;
    }

    state.cancel_clipboard();
    if let Some(error) = state.harness_error.take() {
        return Err(WaylandError::HarnessReadiness(error));
    }
    Ok(())
}

/// A surface created once per output. The status bar has no options or factory.
struct PerOutputTemplate {
    options: Option<SurfaceOptions>,
    factory: Option<application::AppFactory>,
}

struct SurfaceSlot {
    id: usize,
    template_index: Option<usize>,
    bound_output: Option<wl_output::WlOutput>,
    harness_ready: harness_ready::ReadySignal,
    harness_frame: harness_ready::ReadySignal,
    role: ShellRole,
    secondary: bool,
    bar_hovered: bool,
    options: Option<SurfaceOptions>,
    app: Option<Box<dyn Application>>,
    // Drop the GPU surface before destroying the backing Wayland layer surface.
    wgpu_surface: Option<wgpu::Surface<'static>>,
    surface_format: Option<wgpu::TextureFormat>,
    wgpu_configured: bool,
    layer: LayerSurface,
    fractional_scale: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    viewport: Option<wp_viewport::WpViewport>,
    surface_output: Option<wl_output::WlOutput>,
    app_input_region: Option<Vec<knave_ui::Rect>>,
    app_keyboard_mode: Option<KeyboardMode>,
    integer_scale: u32,
    preferred_scale: f64,
    focused_icon_key: Option<focused_app::Identity>,
    focused_icon_token: u64,
    focused_icon_request: Option<focused_app::Request>,
    focused_app_icon: Option<UiImage>,
    pane_in_flight: bool,
    pane_requested: Option<Vec<OverviewPane>>,
    pane_acknowledged: Option<Vec<OverviewPane>>,
    previews: Vec<WorkspacePreviewImage>,
    preview_generation: u64,
    preview_requested: Vec<WorkspaceId>,
    preview_size: [u32; 2],
    preview_refresh: bool,
    search_query: String,
    search_index: usize,
    scene: UiScene,
    render_list: RenderList,
    scene_dirty: bool,
    width: u32,
    height: u32,
    revision: u64,
    frame_pending: bool,
    configured: bool,
    surface_buffer_attached: bool,
    closed: bool,
}

impl SurfaceSlot {
    fn uses_desktop(&self) -> bool {
        self.options.is_none() || self.app.as_ref().is_some_and(|app| app.uses_desktop())
    }

    fn is_status_bar(&self) -> bool {
        (self.options.is_none() && self.role == ShellRole::Bar)
            || self.app.as_ref().is_some_and(|app| app.uses_status_bar())
    }

    fn is_legacy_bar(&self) -> bool {
        self.options.is_none() && self.role == ShellRole::Bar
    }

    fn is_legacy_overview(&self) -> bool {
        self.options.is_none() && self.role == ShellRole::Overview
    }

    fn uses_pane_worker(&self) -> bool {
        self.uses_desktop() && self.role == ShellRole::Overview && self.app.is_some()
    }

    fn uses_preview_worker(&self) -> bool {
        self.uses_desktop() && self.role == ShellRole::Overview && self.app.is_none()
    }

    fn is_visible(&self) -> bool {
        !self.closed && self.app.as_ref().is_none_or(|app| app.surface_visible())
    }

    fn releases_gpu_on_unmap(&self) -> bool {
        self.app
            .as_ref()
            .is_some_and(|app| app.release_gpu_on_unmap())
    }

    fn fractional_scaling(&self) -> bool {
        self.fractional_scale.is_some() && self.viewport.is_some()
    }

    fn render_scale(&self) -> f64 {
        if self.fractional_scaling() {
            self.preferred_scale
        } else {
            f64::from(self.integer_scale)
        }
    }

    fn set_viewport_destination(&self) {
        if let Some(viewport) = &self.viewport {
            viewport.set_destination(
                i32::try_from(self.width).unwrap_or(i32::MAX),
                i32::try_from(self.height).unwrap_or(i32::MAX),
            );
        }
    }

    fn surface_output_name(&self, output_state: &OutputState) -> Option<String> {
        self.surface_output
            .as_ref()
            .and_then(|output| output_state.info(output))
            .and_then(|info| info.name)
    }

    fn surface_output_index(&self, output_state: &OutputState) -> usize {
        self.surface_output
            .as_ref()
            .and_then(|output| {
                output_state
                    .outputs()
                    .position(|candidate| &candidate == output)
            })
            .unwrap_or(0)
    }

    pub(crate) fn cursor_shape(
        &self,
        pointer_position: [f32; 2],
    ) -> knave_ui::toolkit::CursorShape {
        self.app.as_ref().map_or_else(
            || {
                if self
                    .scene
                    .hit_test(pointer_position[0], pointer_position[1])
                    .is_some()
                {
                    knave_ui::toolkit::CursorShape::Pointer
                } else {
                    knave_ui::toolkit::CursorShape::Default
                }
            },
            |app| app.cursor(),
        )
    }
}

struct Runtime {
    harness_error: Option<std::io::Error>,
    // Keep the wake source alive even when no desktop workers are needed.
    wake_sender: WakeSender,
    // Drop layer surfaces before the GPU context and Wayland connection.
    slots: Vec<SurfaceSlot>,
    per_output_templates: Vec<PerOutputTemplate>,
    next_slot_id: usize,
    gpu: Option<GpuContext>,
    connection: Connection,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    fractional_scale_manager: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    viewporter_manager: Option<wp_viewporter::WpViewporter>,
    cursor: cursor::CursorState,
    ime: ime::Ime,
    clipboard: clipboard::Clipboard,
    loop_handle: smithay_client_toolkit::reexports::calloop::LoopHandle<'static, Self>,
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    active_seat: Option<wl_seat::WlSeat>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<ThemedPointer>,
    pointer_slot: Option<usize>,
    keyboard_slot: Option<usize>,
    last_action_slot: Option<usize>,
    modifiers: KeyModifiers,
    bar_config: knave_config::bar::BarConfig,
    notification_config: knave_config::notifications::NotificationConfig,
    theme_policy: knave_ui::toolkit::ThemePolicy,
    user_theme_css: String,
    theme_pending: Arc<AtomicBool>,
    _theme_watcher: Option<knave_ui::toolkit::theme_file::FileWatcher>,
    notification_client: Option<notifications::NotificationClient>,
    notification_snapshot: Option<knave_desktop_api::notifications::NotificationSnapshot>,
    quick_settings_client: Option<quick_settings::QuickSettingsClient>,
    tray_client: Option<tray::TrayClient>,
    system_status: knave_shell_ui::status_icons::SystemStatus,
    applets: Vec<knave_shell_ui::status_bar::Applet>,
    snapshot_worker: Option<SnapshotWorker>,
    focused_icon_worker: Option<focused_app::Worker>,
    action_worker: Option<ActionWorker>,
    preview_worker: Option<PreviewWorker>,
    pane_worker: Option<PaneWorker>,
    snapshot: Option<DesktopSnapshot>,
    exit: bool,
}

fn apply_bar(
    layer: &LayerSurface,
    config: &knave_config::bar::BarConfig,
    secondary: bool,
    hovered: bool,
) {
    use knave_config::bar::{BarOutputs, BarPosition};
    let bottom = config.position == BarPosition::Bottom;
    let disabled = secondary && config.outputs == BarOutputs::Primary;
    let height = i32::from(config.height);
    // Keep a two-pixel pointer target without reserving workspace when hidden.
    let margin = if disabled {
        -height
    } else if config.autohide && !hovered {
        2 - height
    } else {
        0
    };
    layer.set_anchor(
        Anchor::LEFT | Anchor::RIGHT | if bottom { Anchor::BOTTOM } else { Anchor::TOP },
    );
    layer.set_margin(
        if bottom { 0 } else { margin },
        0,
        if bottom { margin } else { 0 },
        0,
    );
    layer.set_size(0, height as u32);
    layer.set_exclusive_zone(if disabled || config.autohide {
        -1
    } else {
        height
    });
}

fn apply_layer_settings(layer: &LayerSurface, role: ShellRole, options: Option<&SurfaceOptions>) {
    if let Some(options) = options {
        layer.set_anchor(if options.size.is_none() {
            Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT
        } else {
            options.position.anchors()
        });
        layer.set_keyboard_interactivity(match options.keyboard {
            KeyboardMode::None => KeyboardInteractivity::None,
            KeyboardMode::OnDemand => KeyboardInteractivity::OnDemand,
            KeyboardMode::Exclusive => KeyboardInteractivity::Exclusive,
        });
        layer.set_exclusive_zone(-1);
        let [w, h] = options.size.unwrap_or([0, 0]);
        layer.set_size(w, h);
    } else {
        layer.set_anchor(role.anchors());
        layer.set_keyboard_interactivity(role.keyboard_interactivity());
        layer.set_exclusive_zone(role.exclusive_zone());
        let (width, height) = role.requested_size();
        layer.set_size(width, height);
    }
}

impl Runtime {
    fn slot_for_surface(&self, surface: &wl_surface::WlSurface) -> Option<usize> {
        self.slots
            .iter()
            .position(|slot| !slot.closed && slot.layer.wl_surface() == surface)
    }

    fn close_slot(&mut self, slot_index: usize) {
        if self.slots.len() <= 1 {
            self.exit = true;
            return;
        }
        let Some(slot) = self.slots.get_mut(slot_index) else {
            return;
        };
        if slot.closed {
            return;
        }
        slot.closed = true;
        if let Some(surface) = slot.wgpu_surface.take() {
            drop(surface);
            slot.wgpu_configured = false;
            if let Some(gpu) = &self.gpu {
                gpu.poll_cleanup();
            }
        }
        if slot.surface_buffer_attached {
            slot.layer.wl_surface().attach(None, 0, 0);
            slot.layer.wl_surface().commit();
            slot.surface_buffer_attached = false;
        }
        slot.render_list = RenderList::default();
        slot.app_keyboard_mode = None;
        slot.app_input_region = None;
        if let Some(app) = &mut slot.app {
            app.surface_unmapped();
        }
        if self.pointer_slot == Some(slot_index) {
            self.pointer_slot = None;
        }
        if self.keyboard_slot == Some(slot_index) {
            self.keyboard_slot = None;
        }
        if self.slots.iter().all(|candidate| candidate.closed) {
            self.exit = true;
        }
    }

    fn sync_tray_scale(&self) {
        if let Some(tray) = &self.tray_client {
            let max_scale = self
                .slots
                .iter()
                .filter(|slot| !slot.closed && slot.is_status_bar())
                .map(SurfaceSlot::render_scale)
                .fold(1.0_f64, f64::max);
            tray.set_scale(max_scale);
        }
    }

    fn remove_dynamic_slot(&mut self, slot_index: usize) {
        if slot_index >= self.slots.len() || self.slots[slot_index].template_index.is_none() {
            return;
        }
        let mut slot = self.slots.remove(slot_index);
        slot.closed = true;
        if let Some(surface) = slot.wgpu_surface.take() {
            drop(surface);
            slot.wgpu_configured = false;
            if let Some(gpu) = &self.gpu {
                gpu.poll_cleanup();
            }
        }
        if slot.surface_buffer_attached {
            slot.layer.wl_surface().attach(None, 0, 0);
            slot.layer.wl_surface().commit();
            slot.surface_buffer_attached = false;
        }
        if let Some(app) = &mut slot.app {
            app.surface_unmapped();
        }
        if let Some(fractional_scale) = slot.fractional_scale.take() {
            fractional_scale.destroy();
        }
        if let Some(viewport) = slot.viewport.take() {
            viewport.destroy();
        }
        let adjust = |target: &mut Option<usize>| {
            *target = match *target {
                Some(index) if index == slot_index => None,
                Some(index) if index > slot_index => Some(index - 1),
                other => other,
            };
        };
        adjust(&mut self.pointer_slot);
        adjust(&mut self.keyboard_slot);
        adjust(&mut self.last_action_slot);
        drop(slot);
    }

    fn sync_per_output_slots(&mut self, qh: &QueueHandle<Self>) {
        if self.per_output_templates.is_empty() {
            return;
        }
        let mut created = false;
        for template_index in 0..self.per_output_templates.len() {
            let is_bar = self.per_output_templates[template_index].factory.is_none();
            let outputs = self.sync_template_outputs(template_index);
            for (output_index, output) in outputs.iter().enumerate() {
                if self.slots.iter().any(|slot| {
                    slot.template_index == Some(template_index)
                        && slot.bound_output.as_ref() == Some(output)
                }) {
                    continue;
                }
                let options = self.per_output_templates[template_index].options.clone();
                let mut app = self.per_output_templates[template_index]
                    .factory
                    .as_mut()
                    .map(|factory| factory());
                if let Some(app) = &mut app {
                    app.bar_config_changed(&self.bar_config);
                    if app.uses_theme()
                        && let Err(error) =
                            app.theme_policy_changed(self.theme_policy, &self.user_theme_css)
                    {
                        eprintln!("knave-shell: banner theme init failed: {error}");
                    }
                    app.set_waker(application::Waker::new(self.wake_sender.clone()));
                }
                let role = if is_bar {
                    ShellRole::Bar
                } else {
                    ShellRole::Overview
                };
                let namespace = options
                    .as_ref()
                    .map_or(role.namespace(), |options| options.namespace.as_str());
                let secondary = is_bar && self.is_secondary_output(output);
                let slot_id = self.next_slot_id;
                self.next_slot_id = self.next_slot_id.wrapping_add(1);
                let wl_surface = self.compositor.create_surface(qh);
                let (fractional_scale, viewport) = match (
                    self.fractional_scale_manager.as_ref(),
                    self.viewporter_manager.as_ref(),
                ) {
                    (Some(scale_manager), Some(viewport_manager)) => (
                        Some(scale_manager.get_fractional_scale(&wl_surface, qh, slot_id)),
                        Some(viewport_manager.get_viewport(&wl_surface, qh, ())),
                    ),
                    _ => (None, None),
                };
                let layer = self.layer_shell.create_layer_surface(
                    qh,
                    wl_surface,
                    options
                        .as_ref()
                        .map_or_else(|| role.layer(), |options| options.layer.wayland()),
                    Some(namespace),
                    Some(output),
                );
                apply_layer_settings(&layer, role, options.as_ref());
                if is_bar {
                    apply_bar(&layer, &self.bar_config, secondary, false);
                }
                if fractional_scale.is_some() && viewport.is_some() {
                    layer.wl_surface().set_buffer_scale(1);
                }
                layer.commit();
                self.slots.push(SurfaceSlot {
                    id: slot_id,
                    template_index: Some(template_index),
                    bound_output: Some(output.clone()),
                    harness_ready: harness_ready::ReadySignal::from_env(
                        namespace,
                        OutputTarget::Index(output_index),
                    ),
                    harness_frame: harness_ready::ReadySignal::default(),
                    role,
                    secondary,
                    bar_hovered: false,
                    options,
                    app,
                    wgpu_surface: None,
                    surface_format: None,
                    wgpu_configured: false,
                    layer,
                    fractional_scale,
                    viewport,
                    surface_output: Some(output.clone()),
                    app_input_region: None,
                    app_keyboard_mode: None,
                    integer_scale: 1,
                    preferred_scale: 1.0,
                    focused_icon_key: None,
                    focused_icon_token: 0,
                    focused_icon_request: None,
                    focused_app_icon: None,
                    pane_in_flight: false,
                    pane_requested: None,
                    pane_acknowledged: None,
                    previews: Vec::new(),
                    preview_generation: 0,
                    preview_requested: Vec::new(),
                    preview_size: [0, 0],
                    preview_refresh: true,
                    search_query: String::new(),
                    search_index: 0,
                    scene: UiScene::new(0),
                    render_list: RenderList::default(),
                    scene_dirty: true,
                    width: 1,
                    height: 1,
                    revision: 0,
                    frame_pending: false,
                    configured: false,
                    surface_buffer_attached: false,
                    closed: false,
                });
                created = true;
            }
        }
        self.update_secondary_bars();
        if created {
            self.sync_banner_outputs(qh);
        }
    }

    fn layout(&self) -> Option<&[String]> {
        self.snapshot
            .as_ref()
            .map(|snapshot| snapshot.outputs.as_slice())
    }

    /// Drop surfaces from outputs that stopped showing the desktop and return
    /// the outputs that need one.
    fn sync_template_outputs(&mut self, template_index: usize) -> Vec<wl_output::WlOutput> {
        let current: Vec<_> = self
            .slots
            .iter()
            .filter(|slot| slot.template_index == Some(template_index))
            .filter_map(|slot| slot.bound_output.clone())
            .collect();
        let wanted = desktop_surface_outputs(&self.output_state, self.layout(), &current);
        while let Some(index) = self.slots.iter().position(|slot| {
            slot.template_index == Some(template_index)
                && slot
                    .bound_output
                    .as_ref()
                    .is_some_and(|output| !wanted.contains(output))
        }) {
            self.remove_dynamic_slot(index);
        }
        wanted
    }

    fn is_secondary_output(&self, output: &wl_output::WlOutput) -> bool {
        outputs_in_layout_order(&self.output_state, self.layout().unwrap_or_default())
            .first()
            .is_some_and(|(primary, _)| primary != output)
    }

    /// Unplugging the primary display makes another one primary.
    fn update_secondary_bars(&mut self) {
        for index in 0..self.slots.len() {
            let slot = &self.slots[index];
            if slot.closed || !slot.is_legacy_bar() {
                continue;
            }
            let Some(output) = &slot.bound_output else {
                continue;
            };
            let secondary = self.is_secondary_output(output);
            let slot = &mut self.slots[index];
            if slot.secondary != secondary {
                slot.secondary = secondary;
                apply_bar(&slot.layer, &self.bar_config, secondary, slot.bar_hovered);
                slot.layer.commit();
            }
        }
    }

    fn sync_banner_outputs(&mut self, qh: &QueueHandle<Self>) {
        if self.per_output_templates.is_empty() {
            return;
        }
        let ordered =
            outputs_in_layout_order(&self.output_state, self.layout().unwrap_or_default());
        let focused = self.snapshot.as_ref().and_then(|snapshot| {
            snapshot
                .workspaces
                .iter()
                .find(|workspace| workspace.active)
                .and_then(|workspace| workspace.output.as_deref())
        });
        // In mirror mode only the primary output carries a visible workspace;
        // filtering to active workspace outputs avoids mapping unused banners.
        let mut visible_outputs: Vec<&str> = Vec::new();
        if let Some(snapshot) = &self.snapshot {
            for workspace in &snapshot.workspaces {
                if let Some(output) = workspace.output.as_deref()
                    && !visible_outputs.contains(&output)
                {
                    visible_outputs.push(output);
                }
            }
        }
        let candidate_names: Vec<&str> = if visible_outputs.is_empty() {
            ordered.iter().map(|(_, name)| name.as_str()).collect()
        } else {
            ordered
                .iter()
                .map(|(_, name)| name.as_str())
                .filter(|name| visible_outputs.contains(name))
                .collect()
        };
        let allowed =
            self.notification_config
                .resolve_banner_outputs(&candidate_names, focused, false);
        let mut changed = Vec::new();
        for (slot_index, slot) in self.slots.iter_mut().enumerate() {
            if slot.closed || slot.template_index.is_none() {
                continue;
            }
            let output_name = slot.bound_output.as_ref().and_then(|bound| {
                ordered
                    .iter()
                    .find(|(candidate, _)| candidate == bound)
                    .map(|(_, name)| name.as_str())
            });
            let active = output_name.is_some_and(|name| allowed.contains(&name));
            if let Some(app) = &mut slot.app
                && app.set_output_active(active)
            {
                slot.scene_dirty = true;
                changed.push(slot_index);
            }
        }
        for slot_index in changed {
            self.request_draw_slot(slot_index, qh);
        }
    }

    fn preferred_scale_changed(
        &mut self,
        slot_id: usize,
        scale_120ths: u32,
        qh: &QueueHandle<Self>,
    ) {
        let scale = fractional_scale_from_protocol(scale_120ths);
        let Some(slot_index) = self.slots.iter().position(|slot| slot.id == slot_id) else {
            return;
        };
        let slot = &mut self.slots[slot_index];
        if slot.closed || slot.preferred_scale == scale {
            return;
        }
        slot.preferred_scale = scale;
        slot.wgpu_configured = false;
        slot.scene_dirty = true;
        slot.set_viewport_destination();
        let configured = slot.configured;
        self.sync_tray_scale();
        if configured {
            self.request_draw_slot(slot_index, qh);
        }
    }

    fn update_focused_app_slot(&mut self, slot_index: usize) {
        use knave_shell_ui::status_bar::CurrentWorkspace;
        let Some(slot) = self.slots.get_mut(slot_index) else {
            return;
        };
        if slot.closed {
            return;
        }
        let output = slot.surface_output_name(&self.output_state);
        let current = if slot.app.is_none() && slot.role == ShellRole::Bar {
            CurrentWorkspace::Output(
                output.as_deref(),
                slot.focused_icon_key.as_ref().map(|key| key.0),
            )
        } else {
            CurrentWorkspace::Focused
        };
        let next = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| focused_app::identity_for(snapshot, current));
        if next == slot.focused_icon_key {
            return;
        }
        slot.focused_icon_key = next;
        slot.focused_icon_token = slot.focused_icon_token.wrapping_add(1);
        if let Some(worker) = &self.focused_icon_worker {
            worker.cancel_slot_before(slot_index, slot.focused_icon_token);
        }
        slot.focused_app_icon = None;
        slot.focused_icon_request =
            focused_app::request(slot.focused_icon_key.as_ref(), slot.focused_icon_token);
        if let Some(app) = &mut slot.app {
            app.focused_app_icon(None, None);
        }
        slot.scene_dirty = true;
    }

    fn process_shared_updates(&mut self, qh: &QueueHandle<Self>) {
        if self.exit {
            return;
        }
        if self.theme_pending.swap(false, Ordering::AcqRel) {
            let result = theme::Selection::load().and_then(|selected| {
                let bar_changed = self.bar_config != selected.bar;
                let notifications_changed = self.notification_config != selected.notifications;
                if bar_changed {
                    self.bar_config = selected.bar.clone();
                }
                if notifications_changed {
                    self.notification_config = selected.notifications.clone();
                }
                for slot in &mut self.slots {
                    if slot.closed {
                        continue;
                    }
                    if let Some(app) = &mut slot.app {
                        if app.uses_theme() {
                            app.theme_policy_changed(selected.policy, &selected.css)
                                .map_err(|error| error.to_string())?;
                        }
                        if bar_changed {
                            app.bar_config_changed(&self.bar_config);
                        }
                    } else if bar_changed && slot.is_legacy_bar() {
                        apply_bar(
                            &slot.layer,
                            &self.bar_config,
                            slot.secondary,
                            slot.bar_hovered,
                        );
                        slot.layer.commit();
                    }
                    slot.scene_dirty = true;
                }
                self.theme_policy = selected.policy;
                self.user_theme_css = selected.css;
                Ok(notifications_changed)
            });
            match result {
                Ok(true) => self.sync_banner_outputs(qh),
                Ok(false) => {}
                Err(error) => {
                    eprintln!("knave-shell: theme reload: {error}; keeping previous theme");
                }
            }
        }

        if let Some(error) = self.pane_worker.as_ref().and_then(PaneWorker::latest_error) {
            for slot in &mut self.slots {
                if !slot.closed
                    && slot.uses_pane_worker()
                    && let Some(app) = &mut slot.app
                {
                    app.host_error(&format!("Live workspace preview unavailable: {error}"));
                    slot.pane_in_flight = false;
                    slot.pane_acknowledged = slot.pane_requested.take();
                    slot.scene_dirty = true;
                }
            }
        }
        if let Some(ack) = self.pane_worker.as_ref().and_then(PaneWorker::latest_ack) {
            for slot in &mut self.slots {
                if !slot.closed && slot.uses_pane_worker() {
                    slot.pane_in_flight = false;
                    slot.pane_acknowledged = slot
                        .pane_requested
                        .take()
                        .filter(|requested| *requested == ack);
                    slot.scene_dirty = true;
                }
            }
        }

        for slot_index in 0..self.slots.len() {
            if let Some(slot) = self.slots.get_mut(slot_index)
                && !slot.closed
                && let Some(app) = &mut slot.app
            {
                app.update();
            }
        }

        if let Some(update) = self
            .notification_client
            .as_ref()
            .and_then(notifications::NotificationClient::latest)
        {
            self.notification_snapshot = update.ok();
            for slot in &mut self.slots {
                if !slot.closed && slot.is_status_bar() {
                    if let Some(app) = &mut slot.app {
                        app.notification_snapshot(self.notification_snapshot.as_ref());
                    }
                    slot.scene_dirty = true;
                }
            }
        }

        if let Some(update) = self
            .quick_settings_client
            .as_ref()
            .and_then(quick_settings::QuickSettingsClient::latest)
        {
            let status = update
                .as_ref()
                .map(knave_shell_ui::status_icons::SystemStatus::from)
                .unwrap_or_default();
            if self.system_status != status {
                self.system_status = status;
                for slot in &mut self.slots {
                    if !slot.closed && slot.is_status_bar() {
                        if let Some(app) = &mut slot.app {
                            app.system_status(status);
                        }
                        slot.scene_dirty = true;
                    }
                }
            }
        }

        if let Some(update) = self.tray_client.as_ref().and_then(tray::TrayClient::latest) {
            self.applets = match update {
                Ok(items) => items,
                Err(error) => {
                    eprintln!("knave-shell: applets unavailable: {error}");
                    Vec::new()
                }
            };
            for slot in &mut self.slots {
                if !slot.closed && slot.is_status_bar() {
                    if let Some(app) = &mut slot.app {
                        app.applets(&self.applets);
                    }
                    slot.scene_dirty = true;
                }
            }
        }

        if let Some(update) = self
            .snapshot_worker
            .as_ref()
            .and_then(SnapshotWorker::latest)
        {
            match update {
                Ok(snapshot) => {
                    for slot in &mut self.slots {
                        if !slot.closed && slot.uses_desktop() {
                            if let Some(app) = &mut slot.app {
                                app.desktop_snapshot(&snapshot);
                            }
                            // Every frame is a change or reconnect initialization. A restarted
                            // compositor may reuse identical metadata with different pixels.
                            slot.preview_refresh = true;
                            slot.scene_dirty = true;
                        }
                    }
                    let outputs_changed = self
                        .snapshot
                        .replace(snapshot)
                        .map(|previous| previous.outputs)
                        .as_deref()
                        != self.layout();
                    if outputs_changed {
                        self.sync_per_output_slots(qh);
                    }
                    self.sync_banner_outputs(qh);
                }
                Err(_) => {
                    self.snapshot = None;
                    for slot in &mut self.slots {
                        if !slot.closed && slot.uses_desktop() {
                            slot.preview_refresh = true;
                            slot.pane_requested = None;
                            slot.pane_acknowledged = None;
                            if let Some(app) = &mut slot.app {
                                app.desktop_unavailable();
                            }
                            slot.scene_dirty = true;
                        }
                    }
                    self.sync_banner_outputs(qh);
                }
            }
        }

        if self.focused_icon_worker.is_some() {
            for slot_index in 0..self.slots.len() {
                if !self.slots[slot_index].closed
                    && self.slots[slot_index].is_status_bar()
                    && self.slots[slot_index].scene_dirty
                {
                    self.update_focused_app_slot(slot_index);
                }
            }
            if let Some(worker) = &self.focused_icon_worker {
                for (slot_index, result) in worker.drain() {
                    if let Some(slot) = self.slots.get_mut(slot_index)
                        && !slot.closed
                        && focused_app::matches(
                            slot.focused_icon_key.as_ref(),
                            slot.focused_icon_token,
                            &result,
                        )
                    {
                        slot.focused_app_icon = result.image;
                        if let Some(app) = &mut slot.app {
                            app.focused_app_icon(
                                Some(&result.app_id),
                                slot.focused_app_icon.as_ref(),
                            );
                        }
                        slot.scene_dirty = true;
                    }
                }
            }
            for slot_index in 0..self.slots.len() {
                let slot = &mut self.slots[slot_index];
                if !slot.closed
                    && let Some(request) = slot.focused_icon_request.take()
                    && !self
                        .focused_icon_worker
                        .as_ref()
                        .is_some_and(|worker| worker.submit_slot(slot_index, request.clone()))
                {
                    slot.focused_icon_request = Some(request);
                }
            }
        }

        if let Some(result) = self.action_worker.as_ref().and_then(ActionWorker::latest)
            && let Some(slot_index) = self.last_action_slot.take()
            && let Some(slot) = self.slots.get_mut(slot_index)
            && !slot.closed
            && let Some(app) = &mut slot.app
        {
            app.desktop_action_finished(result);
            let closed = app.should_close();
            slot.scene_dirty = true;
            if closed {
                self.close_slot(slot_index);
            }
        }

        if self.exit {
            return;
        }
        // Lifecycle requests must progress even when surfaces are unmapped.
        for slot_index in 0..self.slots.len() {
            if !self.slots[slot_index].closed {
                self.application_requests(slot_index, qh);
            }
        }
    }

    fn request_draw_all(&mut self, qh: &QueueHandle<Self>) {
        self.process_shared_updates(qh);
        for slot_index in 0..self.slots.len() {
            if self.exit {
                break;
            }
            self.draw_slot(slot_index, qh);
        }
    }

    fn request_draw_slot(&mut self, slot_index: usize, qh: &QueueHandle<Self>) {
        self.process_shared_updates(qh);
        for idx in 0..self.slots.len() {
            if self.exit {
                break;
            }
            if idx == slot_index || self.slots[idx].scene_dirty || !self.slots[idx].is_visible() {
                self.draw_slot(idx, qh);
            }
        }
    }

    fn draw_slot(&mut self, slot_index: usize, qh: &QueueHandle<Self>) {
        if self.exit || slot_index >= self.slots.len() {
            return;
        }
        if self.slots[slot_index].closed
            || !self.slots[slot_index].configured
            || self.slots[slot_index].frame_pending
        {
            return;
        }

        if !self.slots[slot_index].is_visible() {
            let slot = &mut self.slots[slot_index];
            slot.pane_requested = None;
            slot.pane_acknowledged = None;
            let had_surface = slot.surface_buffer_attached || slot.wgpu_surface.is_some();
            if let Some(surface) = slot.wgpu_surface.take() {
                drop(surface);
                slot.wgpu_configured = false;
                if let Some(gpu) = &self.gpu {
                    gpu.poll_cleanup();
                }
            }
            if slot.surface_buffer_attached {
                slot.layer.wl_surface().attach(None, 0, 0);
                slot.layer.wl_surface().commit();
                slot.surface_buffer_attached = false;
                slot.frame_pending = false;
                slot.configured = false;
                slot.app_keyboard_mode = None;
                slot.app_input_region = None;
                // Unmapping resets the layer role. Reapply its settings in a
                // bufferless commit and wait for configure before presenting.
                apply_layer_settings(&slot.layer, slot.role, slot.options.as_ref());
                slot.layer.commit();
                if let Some(app) = &mut slot.app {
                    app.surface_unmapped();
                }
            } else if had_surface && let Some(app) = &mut slot.app {
                app.surface_unmapped();
            }
            slot.render_list = RenderList::default();
            let release_gpu = slot.releases_gpu_on_unmap();
            slot.scene_dirty = false;
            if release_gpu && self.slots.iter().all(|s| s.wgpu_surface.is_none()) {
                self.gpu = None;
            }
            self.notify_harness_ready_slot(slot_index);
            return;
        }

        let slot = &mut self.slots[slot_index];
        // Output configure and desktop snapshots arrive on separate transports.
        // Wait for both before painting Overview or publishing pane coordinates.
        if slot.uses_pane_worker()
            && self
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.overview_layout.as_ref())
                .is_some_and(|layout| {
                    layout.width != slot.width as i32 || layout.height != slot.height as i32
                })
        {
            return;
        }

        if slot.uses_preview_worker()
            && let Some(worker) = &self.preview_worker
        {
            let mut desired = slot
                .app
                .as_ref()
                .and_then(|app| app.preview_workspaces())
                .unwrap_or_else(|| {
                    self.snapshot.as_ref().map_or_else(Vec::new, |s| {
                        s.workspaces
                            .iter()
                            .take(MAX_PREVIEWS)
                            .map(|w| w.workspace)
                            .collect()
                    })
                });
            desired.truncate(MAX_PREVIEWS);
            let preview_scale = slot.render_scale();
            let preview_size = [
                scaled_buffer_dimension(slot.width, preview_scale),
                scaled_buffer_dimension(slot.height, preview_scale),
            ];
            if slot.preview_refresh
                || desired != slot.preview_requested
                || preview_size != slot.preview_size
            {
                let generation = slot.preview_generation.wrapping_add(1);
                // On a full queue retry when the existing job wakes us; never lose the newest selection.
                if worker.request_refresh(generation, desired.clone(), preview_size) {
                    slot.preview_generation = generation;
                    slot.preview_requested = desired;
                    slot.preview_size = preview_size;
                    slot.preview_refresh = false;
                }
            }
            if let Some(update) = worker.latest()
                && slot.preview_generation == update.generation
            {
                slot.previews = update.previews;
                if let Some(app) = &mut slot.app {
                    app.workspace_previews(&slot.previews);
                }
                slot.scene_dirty = true;
            }
        }

        let mut should_render = slot.scene_dirty
            || slot.wgpu_surface.is_none()
            || !slot.wgpu_configured
            || slot.app.as_ref().is_some_and(|app| app.needs_frame());

        if slot.app.is_none() && slot.scene_dirty {
            if slot.role == ShellRole::Bar {
                let output_name = slot.surface_output_name(&self.output_state);
                let mut bar = knave_shell_ui::status_bar::StatusBar::with_config(
                    slot.revision,
                    slot.width as f32,
                    slot.height as f32,
                    self.snapshot.as_ref(),
                    self.notification_client.is_some(),
                    self.notification_snapshot.as_ref(),
                    &self.applets,
                    slot.focused_app_icon.as_ref(),
                    knave_shell_ui::status_bar::CurrentWorkspace::Output(
                        output_name.as_deref(),
                        slot.focused_icon_key.as_ref().map(|key| key.0),
                    ),
                    self.system_status,
                    &self.bar_config,
                );
                bar.set_user_policy(self.theme_policy, &self.user_theme_css)
                    .expect("bundled shell theme stylesheet is valid");
                slot.scene = bar.scene;
                slot.render_list = bar.display;
            } else {
                let mut scene = slot.role.scene(
                    slot.revision,
                    slot.width as f32,
                    slot.height as f32,
                    SceneInput {
                        snapshot: self.snapshot.as_ref(),
                        query: &slot.search_query,
                        selected: slot.search_index,
                        previews: &slot.previews,
                    },
                );
                scene.set_theme_policy(self.theme_policy);
                slot.scene = scene;
                slot.render_list = slot.scene.display_list();
            }
            slot.scene_dirty = false;
            should_render = true;
        }
        if !should_render {
            return;
        }

        // Lazily initialize the shared GPU context and per-slot surface only when
        // a slot actually maps and needs to render.
        let gpu = match &mut self.gpu {
            Some(gpu) => gpu,
            None => match GpuContext::open(&self.connection, slot.layer.wl_surface()) {
                Ok((gpu, wgpu_surface)) => {
                    slot.wgpu_surface = Some(wgpu_surface);
                    slot.wgpu_configured = false;
                    self.gpu.insert(gpu)
                }
                Err(error) => {
                    eprintln!("knave-shell: cannot initialize GPU context: {error}");
                    self.exit = true;
                    return;
                }
            },
        };
        if slot.wgpu_surface.is_none() {
            match gpu.create_surface(slot.layer.wl_surface()) {
                Ok(wgpu_surface) => {
                    slot.wgpu_surface = Some(wgpu_surface);
                    slot.wgpu_configured = false;
                }
                Err(error) => {
                    eprintln!("knave-shell: cannot create GPU surface: {error}");
                    self.exit = true;
                    return;
                }
            }
        }
        if !slot.wgpu_configured {
            let scale = slot.render_scale();
            let pixel_w = scaled_buffer_dimension(slot.width.max(1), scale);
            let pixel_h = scaled_buffer_dimension(slot.height.max(1), scale);
            let Some(surface) = slot.wgpu_surface.as_ref() else {
                return;
            };
            let Some(config) = gpu.surface_config(surface, pixel_w, pixel_h) else {
                self.exit = true;
                return;
            };
            surface.configure(&gpu.device, &config);
            if let Err(error) = gpu.ensure_painter(config.format) {
                eprintln!("knave-shell: {error}");
                self.exit = true;
                return;
            }
            slot.surface_format = Some(config.format);
            slot.wgpu_configured = true;
            slot.scene_dirty = true;
        }

        if let Some(app) = &mut slot.app {
            if app.should_close() {
                self.close_slot(slot_index);
                return;
            }
            if let Some(format) = slot.surface_format {
                match gpu.ensure_painter(format) {
                    Ok(painter) => {
                        slot.render_list = app
                            .frame([slot.width as f32, slot.height as f32], painter)
                            .clone();
                    }
                    Err(error) => {
                        eprintln!("knave-shell: {error}");
                        self.exit = true;
                        return;
                    }
                }
            }
            slot.scene_dirty = false;
        }

        let slot = &mut self.slots[slot_index];
        if let Some(panes) = slot.app.as_ref().and_then(|app| app.overview_panes())
            && let Some(worker) = &self.pane_worker
            && (slot.pane_in_flight || slot.pane_acknowledged.as_ref() != Some(&panes))
        {
            // Only one layout may be in flight. After its acknowledgement,
            // rebuild against the latest snapshot before committing any buffer.
            if !slot.pane_in_flight && worker.update(panes.clone()) {
                slot.pane_in_flight = true;
                slot.pane_requested = Some(panes);
            }
            return;
        }
        if let Some(app) = &slot.app {
            let mode = app.keyboard_mode();
            if mode != slot.app_keyboard_mode {
                if let Some(mode) = mode {
                    slot.layer.set_keyboard_interactivity(match mode {
                        KeyboardMode::None => KeyboardInteractivity::None,
                        KeyboardMode::OnDemand => KeyboardInteractivity::OnDemand,
                        KeyboardMode::Exclusive => KeyboardInteractivity::Exclusive,
                    });
                }
                slot.app_keyboard_mode = mode;
            }
            let input = app.input_region();
            if input != slot.app_input_region {
                if let Some(rects) = &input {
                    match smithay_client_toolkit::compositor::Region::new(&self.compositor) {
                        Ok(region) => {
                            for r in rects {
                                region.add(
                                    r.x.floor() as i32,
                                    r.y.floor() as i32,
                                    r.width.ceil() as i32,
                                    r.height.ceil() as i32,
                                );
                            }
                            slot.layer
                                .wl_surface()
                                .set_input_region(Some(region.wl_region()));
                        }
                        Err(error) => {
                            eprintln!("knave-shell: input region unavailable: {error}");
                            self.exit = true;
                            return;
                        }
                    }
                } else {
                    slot.layer.wl_surface().set_input_region(None);
                }
                slot.app_input_region = input;
            }
        }
        self.sync_ime();
        self.sync_cursor();
        self.application_requests(slot_index, qh);

        let slot = &mut self.slots[slot_index];
        let Some(gpu) = &mut self.gpu else {
            return;
        };
        let scale = slot.render_scale();
        let scaled;
        let render_list = if scale > 1.0 {
            scaled = scale_list(&slot.render_list, scale as f32);
            &scaled
        } else {
            &slot.render_list
        };
        let [red, green, blue, alpha] = render_list.clear_color.to_linear_rgba();
        let clear_color = wgpu::Color {
            r: f64::from(red),
            g: f64::from(green),
            b: f64::from(blue),
            a: f64::from(alpha),
        };

        let Some(wgpu_surface) = slot.wgpu_surface.as_ref() else {
            return;
        };
        let frame = match wgpu_surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                slot.scene_dirty = true;
                slot.wgpu_configured = false;
                let pixel_w = scaled_buffer_dimension(slot.width.max(1), scale);
                let pixel_h = scaled_buffer_dimension(slot.height.max(1), scale);
                if let Some(config) = gpu.surface_config(wgpu_surface, pixel_w, pixel_h) {
                    wgpu_surface.configure(&gpu.device, &config);
                    slot.surface_format = Some(config.format);
                    slot.wgpu_configured = true;
                }
                return;
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                slot.scene_dirty = true;
                return;
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                eprintln!("knave-shell: GPU surface validation failed");
                self.exit = true;
                return;
            }
        };

        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let opaque_root = render_list.clear_color.alpha == u8::MAX;
        let text_view = if opaque_root && gpu.supports_surface_view_formats() {
            slot.surface_format
                .and_then(WgpuPainter::paired_text_format)
                .map(|format| {
                    frame.texture.create_view(&wgpu::TextureViewDescriptor {
                        format: Some(format),
                        ..Default::default()
                    })
                })
        } else {
            None
        };
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("knave-shell-frame"),
            });
        {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("knave-shell-clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear_color),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }
        let viewport = (
            scaled_buffer_dimension(slot.width, scale),
            scaled_buffer_dimension(slot.height, scale),
        );
        gpu.encode_frame(
            &mut encoder,
            &view,
            text_view.as_ref(),
            viewport,
            render_list,
        );
        if !slot.surface_buffer_attached {
            let namespace = slot
                .options
                .as_ref()
                .map_or(slot.role.namespace(), |options| options.namespace.as_str());
            slot.harness_frame = harness_ready::ReadySignal::overview_frame(namespace);
        }
        slot.frame_pending = true;
        slot.layer
            .wl_surface()
            .frame(qh, FrameCallbackData(slot.layer.wl_surface().clone()));
        gpu.queue.submit(Some(encoder.finish()));
        gpu.queue.present(frame);
        slot.surface_buffer_attached = true;
        slot.revision = slot.revision.wrapping_add(1);
    }
}

impl Runtime {
    fn notify_harness_ready_slot(&mut self, slot_index: usize) {
        let Some(slot) = self.slots.get_mut(slot_index) else {
            return;
        };
        if slot.closed {
            return;
        }
        let painter_ready = self
            .gpu
            .as_ref()
            .is_some_and(|gpu| gpu.painter_format().is_some());
        if harness_ready_satisfied(
            slot.configured,
            slot.is_visible(),
            slot.surface_buffer_attached,
            slot.uses_desktop(),
            self.snapshot.is_some(),
            painter_ready,
        ) && let Err(error) = slot.harness_ready.notify()
        {
            self.harness_error = Some(error);
            self.exit = true;
        }
    }

    fn handle_key(&mut self, slot_index: usize, qh: &QueueHandle<Self>, event: KeyEvent) {
        let Some(slot) = self.slots.get_mut(slot_index) else {
            return;
        };
        if slot.closed || slot.role != ShellRole::Overview {
            return;
        }

        let raw_keysym = event.keysym.raw();
        match raw_keysym {
            0xff1b => {
                self.close_slot(slot_index);
                return;
            }
            0xff0d => {
                if let Some(action) = slot.scene.search_action(slot.search_index) {
                    self.dispatch_ui_action(slot_index, action);
                }
                return;
            }
            0xff51 | 0xff52 => {
                slot.search_index = slot.search_index.saturating_sub(1);
                slot.scene_dirty = true;
                self.request_draw_slot(slot_index, qh);
                return;
            }
            0xff53 | 0xff54 => {
                let result_count = slot.scene.search_result_count();
                if result_count > 0 {
                    slot.search_index = (slot.search_index + 1).min(result_count - 1);
                }
                slot.scene_dirty = true;
                self.request_draw_slot(slot_index, qh);
                return;
            }
            0xff08 => {
                if slot.search_query.pop().is_some() {
                    slot.search_index = 0;
                    slot.scene_dirty = true;
                    self.request_draw_slot(slot_index, qh);
                }
                return;
            }
            0x31..=0x39 if slot.search_query.is_empty() => {
                self.dispatch_ui_action(
                    slot_index,
                    UiAction::FocusWorkspace(WorkspaceId(raw_keysym - 0x30)),
                );
                return;
            }
            0x30 if slot.search_query.is_empty() => {
                self.dispatch_ui_action(slot_index, UiAction::FocusWorkspace(WorkspaceId(10)));
                return;
            }
            _ => {}
        }

        if let Some(text) = event.utf8 {
            let mut changed = false;
            for character in text.chars().filter(|character| !character.is_control()) {
                if slot.search_query.chars().count() >= MAX_SEARCH_QUERY {
                    break;
                }
                slot.search_query.push(character);
                changed = true;
            }
            if changed {
                slot.search_index = 0;
                slot.scene_dirty = true;
                self.request_draw_slot(slot_index, qh);
            }
        }
    }
}

impl Runtime {
    fn dispatch_ui_action(&mut self, slot_index: usize, action: UiAction) {
        let Some(slot) = self.slots.get(slot_index) else {
            return;
        };
        let command = match action {
            UiAction::Applet(id) => {
                if let Some((bounds, _)) = slot
                    .scene
                    .hit_targets()
                    .find(|(_, action)| *action == UiAction::Applet(id))
                {
                    self.tray_action(
                        slot_index,
                        id,
                        tray::Action::Activate,
                        (bounds.x + bounds.width / 2.) as i32,
                        (bounds.y + bounds.height / 2.) as i32,
                    );
                }
                return;
            }
            UiAction::ToggleQuickSettings => {
                let output_name = slot.surface_output_name(&self.output_state);
                if let Some(client) = &self.quick_settings_client
                    && let Err(error) = client.toggle_on_output(output_name)
                {
                    eprintln!("knave-shell: {error}");
                }
                return;
            }
            UiAction::ToggleNotifications => {
                let output_name = slot.surface_output_name(&self.output_state);
                if let Some(client) = &self.notification_client
                    && let Err(error) = client.toggle_on_output(output_name)
                {
                    eprintln!("knave-shell: {error}");
                }
                return;
            }
            UiAction::CloseOverview => {
                self.close_slot(slot_index);
                return;
            }
            UiAction::OpenOverview => DesktopCommand::SetOverviewVisible {
                visible: !self
                    .snapshot
                    .as_ref()
                    .is_some_and(|snapshot| snapshot.overview_visible),
            },
            UiAction::FocusWorkspace(workspace) => DesktopCommand::FocusWorkspace { workspace },
            UiAction::FocusWindow(window) => DesktopCommand::FocusWindow { window },
            UiAction::RestoreWindow(window) => DesktopCommand::RestoreWindow { window },
        };
        let legacy_overview = slot.is_legacy_overview();
        match self
            .action_worker
            .as_ref()
            .expect("desktop role owns an action worker")
            .dispatch(command)
        {
            Ok(()) => {
                self.last_action_slot = Some(slot_index);
                if legacy_overview {
                    self.close_slot(slot_index);
                }
            }
            Err(error) => eprintln!("knave-shell: shell action rejected: {error}"),
        }
    }

    fn tray_action(&self, slot_index: usize, id: u64, action: tray::Action, x: i32, y: i32) {
        let output_index = self
            .slots
            .get(slot_index)
            .map_or(0, |slot| slot.surface_output_index(&self.output_state));
        if let Some(client) = &self.tray_client
            && let Err(error) = client.command(id, action, x, y, output_index)
        {
            eprintln!("knave-shell: {error}");
        }
    }

    fn handle_pointer(&mut self, slot_index: usize, x: f32, y: f32) {
        if let Some(action) = self
            .slots
            .get(slot_index)
            .and_then(|slot| slot.scene.hit_test(x, y))
        {
            self.dispatch_ui_action(slot_index, action);
        }
    }
}

impl SeatHandler for Runtime {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if self
            .active_seat
            .as_ref()
            .is_some_and(|active| *active != seat)
        {
            return;
        }
        self.active_seat = Some(seat.clone());
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            if let Some(manager) = &self.ime.manager {
                self.ime.proxy = Some(manager.get_text_input(&seat, qh, ()));
            }
            if let Some(manager) = &self.clipboard.manager {
                self.clipboard.device = Some(manager.get_data_device(qh, &seat));
            }
            let keyboard = if self.slots.iter().any(|slot| slot.app.is_some()) {
                let repeat_qh = qh.clone();
                self.seat_state.get_keyboard_with_repeat(
                    qh,
                    &seat,
                    None,
                    self.loop_handle.clone(),
                    Box::new(move |state, _, event| {
                        if let Some(slot_index) = state.keyboard_slot
                            && state
                                .slots
                                .get(slot_index)
                                .is_some_and(|slot| !slot.closed && slot.app.is_some())
                        {
                            state.app_key(slot_index, &repeat_qh, event, true, true);
                        }
                    }),
                )
            } else {
                self.seat_state.get_keyboard(qh, &seat, None)
            };
            match keyboard {
                Ok(keyboard) => self.keyboard = Some(keyboard),
                Err(error) => eprintln!("knave-shell: could not acquire shell keyboard: {error}"),
            }
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            let surface = self.compositor.create_surface(qh);
            match self.seat_state.get_pointer_with_theme::<_, ()>(
                qh,
                &seat,
                self.shm.wl_shm(),
                surface.clone(),
                ThemeSpec::System,
            ) {
                Ok(pointer) => self.pointer = Some(pointer),
                Err(error) => {
                    surface.destroy();
                    eprintln!("knave-shell: could not acquire shell pointer: {error}");
                }
            }
        }
    }

    fn remove_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if self.active_seat.as_ref() != Some(&seat) {
            return;
        }
        if capability == Capability::Keyboard {
            if let Some(slot_index) = self.keyboard_slot.take() {
                self.app_input_slot(slot_index, Input::Cancel);
                self.app_input_slot(slot_index, Input::FocusLost);
            }
            self.cancel_clipboard();
            self.clipboard.clear_seat();
            self.ime.clear_seat();
            self.modifiers = KeyModifiers::default();
            if let Some(keyboard) = self.keyboard.take() {
                keyboard.release();
            }
        }
        if capability == Capability::Pointer {
            if let Some(slot_index) = self.pointer_slot.take() {
                self.app_input_slot(slot_index, Input::Cancel);
            }
            self.pointer = None; // ThemedPointer owns pointer, shape-device and cursor-surface cleanup.
            self.cursor = cursor::CursorState::default();
        }
        self.request_draw_all(qh);
    }

    fn remove_seat(&mut self, conn: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        if self.active_seat.as_ref() == Some(&seat) {
            self.remove_capability(conn, qh, seat.clone(), Capability::Keyboard);
            self.remove_capability(conn, qh, seat, Capability::Pointer);
            self.active_seat = None;
        }
    }
}

impl KeyboardHandler for Runtime {
    fn enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _serial: u32,
        _raw: &[u32],
        _keysyms: &[smithay_client_toolkit::seat::keyboard::Keysym],
    ) {
        self.keyboard_slot = self.slot_for_surface(surface);
        if let Some(slot_index) = self.keyboard_slot {
            self.app_input_slot(slot_index, Input::FocusGained);
        }
        self.sync_ime();
    }

    fn leave(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _serial: u32,
    ) {
        let left_slot = self.slot_for_surface(surface).or(self.keyboard_slot);
        if self.keyboard_slot == left_slot {
            self.keyboard_slot = None;
        }
        if let Some(slot_index) = left_slot {
            self.app_input_slot(slot_index, Input::FocusLost);
            self.request_draw_slot(slot_index, qh);
        }
    }

    fn press_key(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        self.clipboard.serial = Some(serial);
        let Some(slot_index) = self.keyboard_slot else {
            return;
        };
        if self
            .slots
            .get(slot_index)
            .is_some_and(|slot| slot.app.is_some())
        {
            self.app_key(slot_index, qh, event, true, false);
        } else {
            self.handle_key(slot_index, qh, event);
        }
    }

    fn repeat_key(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        let Some(slot_index) = self.keyboard_slot else {
            return;
        };
        if self
            .slots
            .get(slot_index)
            .is_some_and(|slot| slot.app.is_some())
        {
            self.app_key(slot_index, qh, event, true, true);
        }
    }

    fn release_key(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        let Some(slot_index) = self.keyboard_slot else {
            return;
        };
        if self
            .slots
            .get(slot_index)
            .is_some_and(|slot| slot.app.is_some())
        {
            self.app_key(slot_index, qh, event, false, false);
        }
    }

    fn update_modifiers(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        modifiers: Modifiers,
        _raw: RawModifiers,
        _layout: u32,
    ) {
        self.modifiers = KeyModifiers {
            shift: modifiers.shift,
            control: modifiers.ctrl,
            alt: modifiers.alt,
            logo: modifiers.logo,
        };
    }
}

impl PointerHandler for Runtime {
    fn pointer_frame(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let mut dirty_slots = Vec::new();
        for event in events {
            let Some(slot_index) = self.slot_for_surface(&event.surface) else {
                continue;
            };
            self.pointer_slot = Some(slot_index);
            self.cursor.pointer_event(
                &event.kind,
                [event.position.0 as f32, event.position.1 as f32],
            );
            if let PointerEventKind::Press { serial, .. } = &event.kind {
                self.clipboard.serial = Some(*serial);
            }
            let p = [event.position.0 as f32, event.position.1 as f32];
            let slot = &mut self.slots[slot_index];
            if slot.is_legacy_bar() && self.bar_config.autohide {
                let hovered = match event.kind {
                    PointerEventKind::Enter { .. } => true,
                    PointerEventKind::Leave { .. } => false,
                    _ => slot.bar_hovered,
                };
                if hovered != slot.bar_hovered {
                    slot.bar_hovered = hovered;
                    apply_bar(&slot.layer, &self.bar_config, slot.secondary, hovered);
                    slot.layer.commit();
                }
            }
            let applet = if let Some(app) = &slot.app {
                app.bar_applet_at(p)
            } else if let Some(UiAction::Applet(id)) = slot.scene.hit_test(p[0], p[1]) {
                Some(id)
            } else {
                None
            };
            if let Some(id) = applet {
                let action = match &event.kind {
                    PointerEventKind::Press { button: 272, .. } => Some(tray::Action::Activate),
                    PointerEventKind::Press { button: 273, .. } => Some(tray::Action::ContextMenu),
                    PointerEventKind::Press { button: 274, .. } => {
                        Some(tray::Action::SecondaryActivate)
                    }
                    PointerEventKind::Axis { vertical, .. } if !vertical.is_none() => {
                        let delta = if vertical.value120 != 0 {
                            vertical.value120
                        } else if vertical.discrete != 0 {
                            vertical.discrete.saturating_mul(120)
                        } else {
                            vertical.absolute.round() as i32
                        };
                        (delta != 0).then_some(tray::Action::Scroll(delta))
                    }
                    _ => None,
                };
                if let Some(action) = action {
                    self.tray_action(slot_index, id, action, p[0] as i32, p[1] as i32);
                    if matches!(event.kind, PointerEventKind::Leave { .. })
                        && self.pointer_slot == Some(slot_index)
                    {
                        self.pointer_slot = None;
                    }
                    continue;
                }
                if matches!(event.kind, PointerEventKind::Release { .. }) {
                    continue;
                }
            }
            let is_app = self.slots[slot_index].app.is_some();
            if is_app {
                let input = match &event.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        Some(Input::PointerMove(p))
                    }
                    PointerEventKind::Leave { .. } => Some(Input::PointerLeave),
                    PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                        Some(Input::PointerDown(p))
                    }
                    PointerEventKind::Press { button, .. } if matches!(*button, 0x111 | 3) => {
                        Some(Input::ContextMenu(p))
                    }
                    PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                        Some(Input::PointerUp(p))
                    }
                    PointerEventKind::Axis {
                        horizontal,
                        vertical,
                        ..
                    } => Some(Input::Scroll {
                        position: p,
                        delta: [horizontal.absolute as f32, vertical.absolute as f32],
                    }),
                    _ => None,
                };
                if let Some(input) = input {
                    self.app_input_slot(slot_index, input);
                    if !dirty_slots.contains(&slot_index) {
                        dirty_slots.push(slot_index);
                    }
                }
            } else if let PointerEventKind::Press { button, .. } = &event.kind
                && *button == BTN_LEFT
            {
                self.handle_pointer(slot_index, p[0], p[1]);
                if !dirty_slots.contains(&slot_index) {
                    dirty_slots.push(slot_index);
                }
            }
            if matches!(event.kind, PointerEventKind::Leave { .. })
                && self.pointer_slot == Some(slot_index)
            {
                self.pointer_slot = None;
            }
        }
        self.sync_cursor();
        if !dirty_slots.is_empty() {
            self.sync_ime();
            for &slot_index in &dirty_slots {
                self.application_requests(slot_index, qh);
            }
            self.request_draw_all(qh);
        }
    }
}

impl CompositorHandler for Runtime {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if self
            .pointer
            .as_ref()
            .is_some_and(|pointer| pointer.surface() == surface)
        {
            self.cursor.invalidate();
            self.sync_cursor();
            return;
        }
        let Some(slot_index) = self.slot_for_surface(surface) else {
            return;
        };
        let slot = &mut self.slots[slot_index];
        let old_scale = slot.render_scale();
        slot.integer_scale = new_factor.clamp(1, 8) as u32;
        if slot.fractional_scaling() {
            slot.layer.wl_surface().set_buffer_scale(1);
            return;
        }
        slot.layer
            .wl_surface()
            .set_buffer_scale(slot.integer_scale as i32);
        if old_scale != slot.render_scale() {
            slot.wgpu_configured = false;
            slot.scene_dirty = true;
            let configured = slot.configured;
            self.sync_tray_scale();
            if configured {
                self.request_draw_slot(slot_index, qh);
            }
        }
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        let Some(slot_index) = self.slot_for_surface(surface) else {
            return;
        };
        if self.slots[slot_index].surface_buffer_attached {
            self.notify_harness_ready_slot(slot_index);
            if let Err(error) = self.slots[slot_index].harness_frame.notify() {
                self.harness_error = Some(error);
                self.exit = true;
            }
        }
        self.slots[slot_index].frame_pending = false;
        self.request_draw_slot(slot_index, qh);
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        let Some(slot_index) = self.slot_for_surface(surface) else {
            return;
        };
        let slot = &mut self.slots[slot_index];
        if slot.role == ShellRole::Bar && slot.surface_output.as_ref() != Some(output) {
            slot.surface_output = Some(output.clone());
            slot.scene_dirty = true;
            self.request_draw_slot(slot_index, qh);
        }
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        let Some(slot_index) = self.slot_for_surface(surface) else {
            return;
        };
        let slot = &mut self.slots[slot_index];
        if slot.surface_output.as_ref() == Some(output) {
            slot.surface_output = None;
            slot.scene_dirty = true;
            self.request_draw_slot(slot_index, qh);
        }
    }
}

impl OutputHandler for Runtime {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        self.sync_per_output_slots(qh);
        self.update_output(conn, qh, output);
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        // The bar resolves its output name on each rebuild.
        let mut any_dirty = false;
        for slot in &mut self.slots {
            if !slot.closed && slot.surface_output.as_ref() == Some(&output) {
                slot.scene_dirty = true;
                any_dirty = true;
            }
        }
        self.sync_banner_outputs(qh);
        if any_dirty {
            self.request_draw_all(qh);
        }
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        while let Some(index) = self.slots.iter().position(|slot| {
            slot.template_index.is_some() && slot.bound_output.as_ref() == Some(&output)
        }) {
            self.remove_dynamic_slot(index);
        }
        let mut any_dirty = false;
        for slot in &mut self.slots {
            if !slot.closed && slot.surface_output.as_ref() == Some(&output) {
                slot.surface_output = None;
                slot.scene_dirty = true;
                any_dirty = true;
            }
        }
        self.sync_banner_outputs(qh);
        if any_dirty {
            self.request_draw_all(qh);
        }
    }
}

impl LayerShellHandler for Runtime {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, layer: &LayerSurface) {
        if let Some(slot_index) = self.slot_for_surface(layer.wl_surface()) {
            if self.slots[slot_index].template_index.is_some() {
                self.remove_dynamic_slot(slot_index);
            } else {
                self.close_slot(slot_index);
            }
        }
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        let Some(slot_index) = self.slot_for_surface(layer.wl_surface()) else {
            return;
        };
        let slot = &mut self.slots[slot_index];
        if slot.closed {
            return;
        }
        let requested = slot
            .options
            .as_ref()
            .and_then(|o| o.size)
            .map(|s| (s[0], s[1]))
            .unwrap_or_else(|| slot.role.requested_size());
        slot.pane_requested = None;
        slot.pane_acknowledged = None;
        slot.width =
            NonZeroU32::new(configure.new_size.0).map_or(requested.0.max(1), NonZeroU32::get);
        slot.height =
            NonZeroU32::new(configure.new_size.1).map_or(requested.1.max(1), NonZeroU32::get);
        slot.set_viewport_destination();
        slot.wgpu_configured = false;
        slot.scene_dirty = true;
        slot.configured = true;
        self.process_shared_updates(qh);
        if let Some(slot_index) = self.slot_for_surface(layer.wl_surface()) {
            self.draw_slot(slot_index, qh);
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, usize> for Runtime {
    fn event(
        state: &mut Self,
        _proxy: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        slot_index: &usize,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            state.preferred_scale_changed(*slot_index, scale, qh);
        }
    }
}

delegate_noop!(Runtime: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
delegate_noop!(Runtime: ignore wp_viewporter::WpViewporter);
delegate_noop!(Runtime: ignore wp_viewport::WpViewport);

delegate_registry!(Runtime);

impl ProvidesRegistryState for Runtime {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState, SeatState];
}

smithay_client_toolkit::delegate_dispatch2!(Runtime);

impl Runtime {
    pub(crate) fn app_input_slot(&mut self, slot_index: usize, event: Input) {
        let Some(slot) = self.slots.get_mut(slot_index) else {
            return;
        };
        if slot.closed {
            return;
        }
        let mut closed = false;
        if let Some(app) = &mut slot.app {
            app.input(event);
            closed = app.should_close();
        }
        if closed {
            self.close_slot(slot_index);
        }
    }

    fn app_key(
        &mut self,
        slot_index: usize,
        qh: &QueueHandle<Self>,
        event: KeyEvent,
        pressed: bool,
        repeat: bool,
    ) {
        self.app_input_slot(
            slot_index,
            Input::Key {
                key: application::key(event.keysym.raw()),
                pressed,
                repeat,
                modifiers: self.modifiers,
            },
        );
        if let Some(slot) = self.slots.get_mut(slot_index)
            && !slot.closed
            && let Some(app) = &mut slot.app
            && app.wants_raw_keys()
        {
            let keysym =
                xkbcommon::xkb::keysym_get_name(xkbcommon::xkb::Keysym::new(event.keysym.raw()));
            app.raw_key(&keysym, pressed, repeat, self.modifiers);
        }
        if pressed
            && !self.modifiers.control
            && !self.modifiers.alt
            && !self.modifiers.logo
            && let Some(text) = event.utf8
            && text.chars().any(|c| !c.is_control())
        {
            self.app_input_slot(slot_index, Input::Text(text));
        }
        self.sync_ime();
        self.sync_cursor();
        self.application_requests(slot_index, qh);
        self.request_draw_slot(slot_index, qh);
    }
}

fn harness_ready_satisfied(
    configured: bool,
    visible: bool,
    buffer_attached: bool,
    uses_desktop: bool,
    snapshot_ready: bool,
    painter_ready: bool,
) -> bool {
    if !configured {
        return false;
    }
    if uses_desktop && !snapshot_ready {
        return false;
    }
    if !visible {
        return true;
    }
    buffer_attached && painter_ready
}
fn fractional_scale_from_protocol(scale_120ths: u32) -> f64 {
    f64::from(scale_120ths.clamp(120, 480)) / 120.0
}

fn scaled_buffer_dimension(logical: u32, scale: f64) -> u32 {
    let scale = if scale.is_finite() {
        scale.clamp(1.0, 8.0)
    } else {
        1.0
    };
    (f64::from(logical.max(1)) * scale)
        .round()
        .clamp(1.0, f64::from(u32::MAX)) as u32
}

fn scale_list(list: &RenderList, scale: f32) -> RenderList {
    use knave_ui::{DisplayCommand, Transform2D};
    let mut result = list.clone();
    for command in &mut result.commands {
        let (transform, clip) = match command {
            DisplayCommand::Shape {
                transform, clip, ..
            }
            | DisplayCommand::Text {
                transform, clip, ..
            }
            | DisplayCommand::RichText {
                transform, clip, ..
            }
            | DisplayCommand::Image {
                transform, clip, ..
            } => (transform, clip),
            // Marker commands such as opacity scopes have no geometry to scale.
            _ => continue,
        };
        *transform = Transform2D::scale(scale, scale).compose(*transform);
        *clip = clip.map(|r| Transform2D::scale(scale, scale).transform_rect_bounds(r));
    }
    result
}

impl ShmHandler for Runtime {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_scale_uses_protocol_units_and_logical_destination_rounding() {
        assert_eq!(fractional_scale_from_protocol(150), 1.25);
        assert_eq!(fractional_scale_from_protocol(180), 1.5);
        assert_eq!(fractional_scale_from_protocol(0), 1.0);
        assert_eq!(fractional_scale_from_protocol(u32::MAX), 4.0);

        assert_eq!(scaled_buffer_dimension(101, 1.25), 126);
        assert_eq!(scaled_buffer_dimension(102, 1.25), 128);
        assert_eq!(scaled_buffer_dimension(101, 1.5), 152);
        assert_eq!(scaled_buffer_dimension(0, 1.5), 2);
        assert_eq!(scaled_buffer_dimension(u32::MAX, 8.0), u32::MAX);
    }

    #[test]
    fn roles_have_independent_layer_contracts() {
        assert_ne!(ShellRole::Bar.layer(), ShellRole::Overview.layer());
        assert_eq!(ShellRole::Bar.exclusive_zone(), 36);
        assert_eq!(ShellRole::Overview.exclusive_zone(), -1);
        assert_eq!(ShellRole::parse("bar"), Some(ShellRole::Bar));
        assert_eq!(ShellRole::parse("unknown"), None);
    }

    #[test]
    fn preview_decoder_accepts_bounded_rgba_png() {
        const PREVIEW_WIDTH: u32 = 1920;
        const PREVIEW_HEIGHT: u32 = 1080;
        let mut encoded = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut encoded, PREVIEW_WIDTH, PREVIEW_HEIGHT);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer
                .write_image_data(&vec![17; (PREVIEW_WIDTH * PREVIEW_HEIGHT * 4) as usize])
                .unwrap();
        }
        let preview = decode_preview(
            WorkspacePreview {
                workspace: WorkspaceId(1),
                width: PREVIEW_WIDTH,
                height: PREVIEW_HEIGHT,
                png_base64: base64::engine::general_purpose::STANDARD.encode(encoded),
            },
            [PREVIEW_WIDTH, PREVIEW_HEIGHT],
        )
        .unwrap();

        assert_eq!(preview.workspace, WorkspaceId(1));
        assert_eq!(preview.image.width(), PREVIEW_WIDTH);
        assert_eq!(preview.image.height(), PREVIEW_HEIGHT);
        assert_eq!(
            preview.image.pixels().len(),
            (PREVIEW_WIDTH * PREVIEW_HEIGHT * 4) as usize
        );
    }

    #[test]
    fn preview_decoder_rejects_unrequested_dimensions() {
        assert!(
            decode_preview(
                WorkspacePreview {
                    workspace: WorkspaceId(1),
                    width: 64,
                    height: 36,
                    png_base64: String::new(),
                },
                [1920, 1080]
            )
            .is_none()
        );
    }

    #[test]
    fn run_host_rejects_empty_and_invalid_surfaces_before_connecting() {
        assert!(matches!(
            run_host(Vec::new(), knave_ui::toolkit::Theme::Dark),
            Err(WaylandError::InvalidOptions(_))
        ));

        struct DummyApp;
        impl Application for DummyApp {
            fn input(&mut self, _event: Input) {}
            fn needs_frame(&self) -> bool {
                false
            }
            fn frame(
                &mut self,
                _size: [f32; 2],
                _text: &mut dyn knave_ui::toolkit::TextMeasurer,
            ) -> &knave_ui::DisplayList {
                unimplemented!()
            }
        }
        let invalid = SurfaceOptions {
            namespace: String::new(),
            layer: SurfaceLayer::Top,
            position: SurfacePosition::Center,
            keyboard: KeyboardMode::None,
            size: Some([100, 100]),
        };
        assert!(matches!(
            run_host(
                vec![HostSurface::application(invalid, DummyApp)],
                knave_ui::toolkit::Theme::Dark
            ),
            Err(WaylandError::InvalidOptions(_))
        ));
    }

    #[test]
    fn hidden_configured_surfaces_signal_ready_without_gpu_or_buffer() {
        assert!(!harness_ready_satisfied(
            false, false, false, false, false, false
        ));
        // Hidden app without desktop dependency is ready once configured.
        assert!(harness_ready_satisfied(
            true, false, false, false, false, false
        ));
        // Hidden app with desktop dependency waits for snapshot only, not GPU.
        assert!(!harness_ready_satisfied(
            true, false, false, true, false, false
        ));
        assert!(harness_ready_satisfied(
            true, false, false, true, true, false
        ));
        // Visible surface requires buffer attached + GPU painter ready + snapshot.
        assert!(!harness_ready_satisfied(
            true, true, false, true, true, true
        ));
        assert!(!harness_ready_satisfied(
            true, true, true, true, true, false
        ));
        assert!(harness_ready_satisfied(true, true, true, true, true, true));
    }
}
