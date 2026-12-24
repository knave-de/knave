//! Session-owned transport and lifecycle for external extensions.

mod bar;
mod registry;

use knave_config::plugins::{PluginGrant, PluginSource, PluginsConfig};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    os::{fd::OwnedFd, unix::net::UnixStream as StdStream},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{broadcast, oneshot},
    task::JoinSet,
};

const MAX_CLIENTS: usize = 32;
const MAX_FRAME: u64 = 8192;
const DEADLINE: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub(super) struct Events {
    notifications: broadcast::Sender<String>,
    requests: Arc<Mutex<BTreeSet<(String, PluginGrant)>>>,
}

impl Events {
    pub fn new() -> Self {
        Self {
            notifications: broadcast::channel(32).0,
            requests: Arc::default(),
        }
    }

    pub fn notification(&self, title: String) {
        let _ = self.notifications.send(title);
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request {
    Hello {
        version: u32,
        plugin: String,
        credential: Option<String>,
    },
    Subscribe {
        grant: PluginGrant,
    },
    CurrentWorkspace,
    SetBarItem {
        text: String,
        icon: Option<String>,
        tooltip: Option<String>,
    },
    ClearBarItem,
    #[serde(rename = "request_grant")]
    Grant {
        grant: PluginGrant,
    },
}

pub struct Service {
    stop: Option<oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Service {
    pub(super) fn start(
        runtime: &Path,
        display: &str,
        desktop: PathBuf,
        events: Events,
        recover: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let config_path = PluginsConfig::default_path()?;
        let config = PluginsConfig::load(&config_path)?;
        let directory = knave_desktop_api::plugin_bar::directory(runtime, display.as_ref());
        let socket = directory.join("clients.sock");
        let mut builder = fs::DirBuilder::new();
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700).recursive(true).create(&directory)?;
        let lock_path = directory.with_extension("lock");
        use std::os::unix::fs::OpenOptionsExt;
        let lock = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(lock_path)?;
        lock.try_lock()?;
        for name in ["clients.sock", "control.sock", "shell.sock"] {
            match fs::remove_file(directory.join(name)) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        let display = display.to_owned();
        let (stop, stopped) = oneshot::channel();
        let thread_directory = directory.clone();
        let thread = thread::Builder::new()
            .name("knave-plugins".into())
            .spawn(move || {
                let _lock = lock;
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .and_then(|runtime| {
                        runtime.block_on(serve(
                            socket,
                            desktop,
                            display,
                            config_path,
                            config,
                            events,
                            stopped,
                            recover,
                        ))
                    });
                if let Err(error) = result {
                    eprintln!("knave-plugins: {error}");
                }
                if let Err(error) = fs::remove_dir_all(thread_directory) {
                    eprintln!("knave-plugins: cleanup: {error}");
                }
            });
        match thread {
            Ok(thread) => Ok(Self {
                stop: Some(stop),
                thread: Some(thread),
            }),
            Err(error) => Err(error.into()),
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn registration_allowed(config: &PluginsConfig, id: &str) -> bool {
    config
        .plugins
        .get(id)
        .is_some_and(|registration| match registration.source {
            PluginSource::Local { .. } => config.developer_mode,
            PluginSource::Registry => registry::command(id).is_ok(),
        })
}

fn credential_path(config: &Path, id: &str) -> PathBuf {
    config.with_file_name("plugin-credentials").join(id)
}

pub fn pair(id: &str) -> Result<String, Box<dyn std::error::Error>> {
    use std::io::Write;
    use std::os::unix::fs::DirBuilderExt;
    let path = PluginsConfig::default_path()?;
    let config = PluginsConfig::load(&path)?;
    if !registration_allowed(&config, id) {
        return Err("plugin must be installed or registered with developer mode enabled".into());
    }
    let destination = credential_path(&path, id);
    let parent = destination
        .parent()
        .expect("credential has a parent directory");
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(parent)?;
    let mut secret = [0_u8; 32];
    fs::File::open("/dev/urandom")?.read_exact(&mut secret)?;
    let secret: String = secret.iter().map(|byte| format!("{byte:02x}")).collect();
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(secret.as_bytes())?;
    temporary.as_file().sync_all()?;
    temporary.persist(destination)?;
    Ok(secret)
}

#[allow(clippy::too_many_arguments)]
async fn serve(
    socket: PathBuf,
    desktop: PathBuf,
    display: String,
    config_path: PathBuf,
    config: PluginsConfig,
    events: Events,
    mut stop: oneshot::Receiver<()>,
    recover: bool,
) -> io::Result<()> {
    let shell_listener = UnixListener::bind(socket.with_file_name("shell.sock"))?;
    let control = UnixListener::bind(socket.with_file_name("control.sock"))?;
    let listener = UnixListener::bind(socket)?;
    let bar = bar::Bar::new();
    let (config_changed, mut changes) = tokio::sync::mpsc::channel(1);
    let _watcher = watch_config(&config_path, config_changed)?;
    let mut shell = JoinSet::new();
    let mut next_id = 0_u64;
    let mut clients = JoinSet::new();
    let mut processes = Processes {
        config: config_path.clone(),
        desktop: desktop.clone(),
        display,
        events: events.clone(),
        bar: bar.clone(),
        children: BTreeMap::new(),
    };
    if !recover {
        for (id, registration) in &config.plugins {
            if registration.autostart {
                if let Err(error) = processes.start(&config, id, next_id) {
                    eprintln!("knave-plugins: {id}: {error}");
                }
                next_id += 1;
            }
        }
    }
    loop {
        tokio::select! {
            _ = &mut stop => break,
            Some(()) = changes.recv() => {
                bar.revalidate(&config_path);
                if let Ok(config) = PluginsConfig::load(&config_path) {
                    events.requests.lock().unwrap().retain(|(id, grant)| config.plugins.get(id).is_some_and(|entry| !entry.grants.contains(grant) && !entry.denied_grants.contains(grant)));
                    processes.suspend_disabled(&config).await;
                }
            }
            connection = control.accept() => {
                let (stream, _) = connection?;
                let mut stream = BufReader::new(stream);
                let result = match tokio::time::timeout(Duration::from_millis(150), control_request(&mut stream)).await {
                    Ok(Ok(request)) => {
                        processes.control(request, next_id).await
                    }
                    _ => Err("invalid plugin control request".into()),
                };
                next_id += 1;
                let _ = send(&mut stream, match result {
                    Ok(result) => result,
                    Err(error) => json!({"type":"error","error":error}),
                }).await;
            }
            connection = shell_listener.accept() => {
                let (stream, _) = connection?;
                if shell.is_empty() {
                    let bar = bar.clone();
                    shell.spawn(async move { bar.shell(stream).await });
                }
            }
            Some(_) = shell.join_next() => {},
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                if clients.len() < MAX_CLIENTS {
                    clients.spawn(client(stream, None, config_path.clone(), desktop.clone(), events.clone(), bar.connection(next_id)));
                    next_id += 1;
                }
            }
            Some(_) = clients.join_next() => {},
        }
    }
    clients.shutdown().await;
    shell.shutdown().await;
    processes.shutdown().await;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn managed(
    id: String,
    command: Vec<String>,
    display: String,
    config_path: PathBuf,
    desktop: PathBuf,
    events: Events,
    mut bar: bar::Connection,
    mut stop: tokio::sync::watch::Receiver<bool>,
) {
    for attempt in 0..=3 {
        if *stop.borrow()
            || !PluginsConfig::load(&config_path)
                .is_ok_and(|config| registration_allowed(&config, &id))
        {
            break;
        }
        let result = async {
            let (host, child) = StdStream::pair()?;
            host.set_nonblocking(true)?;
            let child: OwnedFd = child.into();
            let mut process = tokio::process::Command::new(&command[0])
                .args(&command[1..])
                .env("KNAVE_PLUGIN_FD", "0")
                .env("WAYLAND_DISPLAY", &display)
                .stdin(Stdio::from(child))
                .kill_on_drop(true)
                .spawn()?;
            let stream = UnixStream::from_std(host)?;
            let protocol = client_with_bar(
                stream,
                Some(id.clone()),
                config_path.clone(),
                desktop.clone(),
                events.clone(),
                &mut bar,
            );
            tokio::pin!(protocol);
            let result = tokio::select! {
                status = process.wait() => return status.map(|status| status.success()),
                result = &mut protocol => result,
                _ = stop.changed() => { process.kill().await?; return Ok(true); }
            };
            if result.is_ok()
                && let Ok(status) =
                    tokio::time::timeout(Duration::from_millis(150), process.wait()).await
            {
                return status.map(|status| status.success());
            }
            process.kill().await?;
            result.map(|_| false)
        }
        .await;
        bar.clear();
        match result {
            Ok(true) => break,
            Ok(false) => eprintln!("knave-plugins: {id} disconnected or exited unsuccessfully"),
            Err(error) => eprintln!("knave-plugins: {id}: {error}"),
        }
        if attempt < 3 {
            tokio::select! {
                _ = stop.changed() => break,
                _ = tokio::time::sleep(Duration::from_millis(100 << attempt)) => {}
            }
        }
    }
}

async fn frame(
    stream: &mut BufReader<UnixStream>,
    line: &mut Vec<u8>,
) -> io::Result<Option<Request>> {
    if (&mut *stream)
        .take(MAX_FRAME.saturating_sub(line.len() as u64))
        .read_until(b'\n', line)
        .await?
        == 0
        && line.is_empty()
    {
        return Ok(None);
    }
    if line.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "incomplete or oversized plugin frame",
        ));
    }
    let result = serde_json::from_slice(line)
        .map(Some)
        .map_err(io::Error::other);
    line.clear();
    result
}

async fn send(stream: &mut BufReader<UnixStream>, message: Value) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(&message).map_err(io::Error::other)?;
    bytes.push(b'\n');
    tokio::time::timeout(DEADLINE, stream.get_mut().write_all(&bytes)).await?
}

fn authorized(path: &Path, id: &str, credential: Option<&str>, grant: Option<PluginGrant>) -> bool {
    let Ok(config) = PluginsConfig::load(path) else {
        return false;
    };
    registration_allowed(&config, id)
        && credential.is_none_or(|secret| {
            fs::read_to_string(credential_path(path, id)).is_ok_and(|saved| saved == secret)
        })
        && grant.is_none_or(|grant| {
            let registration = &config.plugins[id];
            registration.grants.contains(&grant)
                && (matches!(registration.source, PluginSource::Local { .. })
                    || registry::allows(id, grant))
        })
}

async fn client(
    stream: UnixStream,
    managed: Option<String>,
    config: PathBuf,
    desktop: PathBuf,
    events: Events,
    mut bar: bar::Connection,
) -> io::Result<()> {
    client_with_bar(stream, managed, config, desktop, events, &mut bar).await
}

async fn client_with_bar(
    stream: UnixStream,
    managed: Option<String>,
    config: PathBuf,
    desktop: PathBuf,
    events: Events,
    bar: &mut bar::Connection,
) -> io::Result<()> {
    let mut stream = BufReader::new(stream);
    let mut line = Vec::new();
    let Some(Request::Hello {
        version: 1,
        plugin,
        credential,
    }) = tokio::time::timeout(DEADLINE, frame(&mut stream, &mut line)).await??
    else {
        return send(
            &mut stream,
            json!({"type": "error", "error": "expected protocol version 1 hello"}),
        )
        .await;
    };
    let credential = match (managed.as_deref(), credential.as_deref()) {
        (Some(id), _) if id == plugin => None,
        (None, Some(secret)) if secret.len() == 64 => Some(secret),
        _ => {
            return send(
                &mut stream,
                json!({"type": "error", "error": "unauthorized"}),
            )
            .await;
        }
    };
    if !authorized(&config, &plugin, credential, None) {
        return send(
            &mut stream,
            json!({"type": "error", "error": "unauthorized"}),
        )
        .await;
    }
    send(&mut stream, json!({"type": "ready", "version": 1})).await?;
    let mut notifications: Option<broadcast::Receiver<String>> = None;
    let mut workspaces = None;
    let mut workspace_frame = Vec::new();
    let mut prior_workspace = None;
    let mut requests = BTreeSet::new();
    loop {
        tokio::select! {
            request = frame(&mut stream, &mut line) => {
                let Some(request) = request? else { return Ok(()); };
                let response = match request {
                    Request::Subscribe { grant: PluginGrant::NotificationTitles }
                        if authorized(&config, &plugin, credential, Some(PluginGrant::NotificationTitles)) => {
                            notifications = Some(events.notifications.subscribe());
                            json!({"type":"subscribed","grant":"notifications.read_titles"})
                        }
                    Request::Subscribe { grant: PluginGrant::Workspaces }
                        if authorized(&config,&plugin,credential,Some(PluginGrant::Workspaces)) => {
                            match desktop_subscription(&desktop).await {
                                Ok((stream, current)) => {
                                    workspaces = Some(stream);
                                    workspace_frame.clear();
                                    prior_workspace = current;
                                    json!({"type":"subscribed","grant":"workspaces.read"})
                                }
                                Err(_) => json!({"type":"error","error":"workspace unavailable"}),
                            }
                        }
                    Request::SetBarItem { text, icon, tooltip } => {
                        if bar.set(&config, &plugin, credential, text, icon, tooltip) {
                            json!({"type":"bar.updated"})
                        } else {
                            json!({"type":"error","error":"bar placement and grant required"})
                        }
                    }
                    Request::ClearBarItem => {
                        bar.clear();
                        json!({"type":"bar.updated"})
                    }
                    Request::Grant { grant } => {
                        let granted = authorized(&config, &plugin, credential, Some(grant));
                        let eligible = PluginsConfig::load(&config).is_ok_and(|settings| {
                            settings.plugins.get(&plugin).is_some_and(|entry| {
                                !entry.denied_grants.contains(&grant)
                                    && (matches!(entry.source, PluginSource::Local { .. })
                                        || registry::allows(&plugin, grant))
                            })
                        });
                        if !granted && eligible && requests.insert(grant) {
                            let mut requested = events.requests.lock().unwrap();
                            if requested.len() < 128 && requested.insert((plugin.clone(), grant)) {
                                eprintln!("knave-plugins: {plugin} requested {grant:?}; review with knave plugin requests");
                            }
                        }
                        json!({"type":"grant","grant":grant,"granted":granted})
                    }
                    Request::CurrentWorkspace
                        if authorized(&config,&plugin,credential,Some(PluginGrant::Workspaces)) => {
                            workspace(&desktop).await
                        }
                    _ => json!({"type":"error","error":"request unavailable or grant required"}),
                };
                send(&mut stream, response).await?;
            }
            click = bar.click() => {
                let click = click.map_err(io::Error::other)?;
                if authorized(&config, &plugin, credential, Some(PluginGrant::StatusBarItem)) {
                    send(&mut stream, json!({"type":"bar.clicked","button":click.button})).await?;
                }
            }
            event = async {
                match &mut workspaces {
                    Some(stream) => desktop_frame(stream, &mut workspace_frame).await,
                    None => std::future::pending().await,
                }
            } => {
                use knave_desktop_api::{DesktopEvent, DesktopResponse};
                if !authorized(&config, &plugin, credential, Some(PluginGrant::Workspaces)) {
                    workspaces = None;
                    send(&mut stream, json!({"type":"error","error":"workspace grant revoked"})).await?;
                } else {
                    let active = match event {
                        Ok(DesktopResponse::Event(DesktopEvent::WorkspaceChanged(id))) => Some(id),
                        Ok(DesktopResponse::Snapshot(snapshot)) => active_workspace(&snapshot.workspaces),
                        Ok(_) => continue,
                        Err(_) => {
                            workspaces = None;
                            send(&mut stream, json!({"type":"error","error":"workspace subscription disconnected"})).await?;
                            continue;
                        }
                    };
                    if active != prior_workspace {
                        prior_workspace = active;
                        send(&mut stream, json!({"type":"workspace.changed","workspace":active})).await?;
                    }
                }
            }
            event = async {
                match &mut notifications {
                    Some(receiver) => receiver.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                let title = event.map_err(io::Error::other)?;
                if authorized(&config, &plugin, credential, Some(PluginGrant::NotificationTitles)) {
                    send(&mut stream, json!({"type":"notification.posted","title":title})).await?;
                } else {
                    notifications = None;
                    send(&mut stream, json!({"type":"error","error":"notification grant revoked"})).await?;
                }
            }
        }
    }
}

async fn workspace(desktop: &Path) -> Value {
    use knave_desktop_api::{DesktopQuery, DesktopRequest, DesktopResponse};
    let result = async {
        let mut stream = BufReader::new(UnixStream::connect(desktop).await?);
        let mut request = serde_json::to_vec(&DesktopRequest::Query(DesktopQuery::Workspaces))
            .map_err(io::Error::other)?;
        request.push(b'\n');
        stream.get_mut().write_all(&request).await?;
        let mut response = Vec::new();
        stream
            .take(knave_desktop_api::MAX_SNAPSHOT_FRAME_BYTES)
            .read_until(b'\n', &mut response)
            .await?;
        serde_json::from_slice::<DesktopResponse>(&response).map_err(io::Error::other)
    };
    match tokio::time::timeout(DEADLINE, result).await {
        Ok(Ok(DesktopResponse::Workspaces(workspaces))) => {
            json!({"type":"workspace.current","workspace":workspaces.iter().find(|workspace| workspace.active).map(|workspace|workspace.workspace)})
        }
        _ => json!({"type":"error","error":"workspace unavailable"}),
    }
}

fn active_workspace(
    workspaces: &[knave_desktop_api::WorkspaceSummary],
) -> Option<knave_desktop_api::WorkspaceId> {
    workspaces
        .iter()
        .find(|workspace| workspace.active)
        .map(|workspace| workspace.workspace)
}

async fn desktop_frame(
    stream: &mut BufReader<UnixStream>,
    line: &mut Vec<u8>,
) -> io::Result<knave_desktop_api::DesktopResponse> {
    let budget = knave_desktop_api::MAX_SNAPSHOT_FRAME_BYTES.saturating_sub(line.len() as u64);
    stream.take(budget).read_until(b'\n', line).await?;
    if line.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "incomplete desktop frame",
        ));
    }
    let response = serde_json::from_slice(line).map_err(io::Error::other);
    line.clear();
    response
}

async fn desktop_subscription(
    desktop: &Path,
) -> io::Result<(
    BufReader<UnixStream>,
    Option<knave_desktop_api::WorkspaceId>,
)> {
    use knave_desktop_api::{DesktopRequest, DesktopResponse};
    tokio::time::timeout(DEADLINE, async {
        let mut stream = BufReader::new(UnixStream::connect(desktop).await?);
        let mut request =
            serde_json::to_vec(&DesktopRequest::Subscribe).map_err(io::Error::other)?;
        request.push(b'\n');
        stream.get_mut().write_all(&request).await?;
        match desktop_frame(&mut stream, &mut Vec::new()).await? {
            DesktopResponse::Snapshot(snapshot) => {
                Ok((stream, active_workspace(&snapshot.workspaces)))
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected initial desktop snapshot",
            )),
        }
    })
    .await?
}

pub fn cli(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    use knave_config::plugins::{PluginBarGroup, edit_registration};
    let path = PluginsConfig::default_path()?;
    match args {
        [action] if action == "list" => registry::list()?,
        [action, id] if action == "pair" => println!("{}", pair(id)?),
        [action, id] if action == "unpair" => fs::remove_file(credential_path_checked(&path, id)?)?,
        [action, id] if action == "install" || action == "update" => {
            registry::install(id)?;
            edit_registration(&path, id, |registration| {
                if matches!(registration.source, PluginSource::Local { .. }) {
                    return Err(knave_config::ConfigError::Invalid("plugin ID is already registered locally".into()));
                }
                Ok(())
            })?;
        }
        [action, id, capability] if action == "grant" || action == "revoke" || action == "deny" => {
            let grant = PluginGrant::parse(capability)?;
            credential_path_checked(&path, id)?;
            edit_registration(&path, id, |registration| {
                if action == "grant" {
                    if matches!(registration.source, PluginSource::Registry) && !registry::allows(id, grant) {
                        return Err(knave_config::ConfigError::Invalid("grant is outside the registry manifest".into()));
                    }
                    registration.denied_grants.remove(&grant);
                    registration.grants.insert(grant);
                } else {
                    registration.grants.remove(&grant);
                    registration.denied_grants.insert(grant);
                }
                Ok(())
            })?;
        }
        [action, id, placement] if action == "place" => {
            credential_path_checked(&path, id)?;
            let group = match placement.as_str() {
                "left" => Some(PluginBarGroup::Left),
                "center" => Some(PluginBarGroup::Center),
                "right" => Some(PluginBarGroup::Right),
                "hidden" => None,
                _ => return Err("expected left, center, right or hidden".into()),
            };
            edit_registration(&path, id, |registration| { registration.bar_group = group; Ok(()) })?;
        }
        [action] if action == "requests" => {
            let response = control_command(json!({"action":action,"id":""}))?;
            for request in response["requests"].as_array().ok_or("invalid request list")? {
                println!("{}\t{}", request["plugin"].as_str().unwrap_or_default(), request["grant"].as_str().unwrap_or_default());
            }
        }
        [action, id] if action == "restart" || action == "stop" => {
            control_command(json!({"action":action,"id":id}))?;
        }
        _ => return Err("usage: knave plugin list | requests | install <id> | update <id> | pair <id> | unpair <id> | grant <id> <capability> | revoke <id> <capability> | deny <id> <capability> | restart <id> | stop <id> | place <id> <group>".into()),
    }
    Ok(())
}

fn control_command(command: Value) -> Result<Value, Box<dyn std::error::Error>> {
    use std::io::{BufRead, Write};
    let runtime =
        PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?);
    let display = std::env::var_os("WAYLAND_DISPLAY").ok_or("WAYLAND_DISPLAY is not set")?;
    let socket = knave_desktop_api::plugin_bar::directory(&runtime, &display).join("control.sock");
    let mut stream = StdStream::connect(socket)?;
    stream.set_read_timeout(Some(DEADLINE))?;
    stream.set_write_timeout(Some(DEADLINE))?;
    serde_json::to_writer(&mut stream, &command)?;
    stream.write_all(b"\n")?;
    let mut line = String::new();
    std::io::BufReader::new(stream).read_line(&mut line)?;
    let result: Value = serde_json::from_str(&line)?;
    if result["type"] != "ok" {
        return Err(result["error"]
            .as_str()
            .unwrap_or("invalid plugin control response")
            .to_owned()
            .into());
    }
    Ok(result)
}

fn credential_path_checked(path: &Path, id: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    if !PluginsConfig::load(path)?.plugins.contains_key(id) {
        return Err("plugin is not registered".into());
    }
    Ok(credential_path(path, id))
}

fn watch_config(
    config: &Path,
    changed: tokio::sync::mpsc::Sender<()>,
) -> io::Result<notify::RecommendedWatcher> {
    use notify::{RecursiveMode, Watcher};
    use std::os::unix::fs::DirBuilderExt;
    let parent = config.parent().expect("plugin config has a parent");
    let credentials = config.with_file_name("plugin-credentials");
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&credentials)?;
    let target = fs::canonicalize(config).ok().filter(|path| path != config);
    let watched_config = config.to_path_buf();
    let watched_credentials = credentials.clone();
    let watched_target = target.clone();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let relevant = match event {
            Ok(event) => {
                !matches!(event.kind, notify::EventKind::Access(_))
                    && event.paths.iter().any(|path| {
                        path == &watched_config
                            || path.starts_with(&watched_credentials)
                            || watched_target.as_ref() == Some(path)
                    })
            }
            Err(_) => true,
        };
        if relevant {
            let _ = changed.try_send(());
        }
    })
    .map_err(io::Error::other)?;
    watcher
        .watch(parent, RecursiveMode::NonRecursive)
        .map_err(io::Error::other)?;
    watcher
        .watch(&credentials, RecursiveMode::NonRecursive)
        .map_err(io::Error::other)?;
    if let Some(parent) = target.as_deref().and_then(Path::parent)
        && parent != config.parent().expect("plugin config has a parent")
    {
        watcher
            .watch(parent, RecursiveMode::NonRecursive)
            .map_err(io::Error::other)?;
    }
    Ok(watcher)
}

#[derive(Deserialize)]
struct ControlRequest {
    action: String,
    id: String,
}

async fn control_request(stream: &mut BufReader<UnixStream>) -> io::Result<ControlRequest> {
    let mut line = Vec::new();
    stream.take(512).read_until(b'\n', &mut line).await?;
    if line.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "incomplete plugin control request",
        ));
    }
    serde_json::from_slice(&line).map_err(io::Error::other)
}

struct Processes {
    config: PathBuf,
    desktop: PathBuf,
    display: String,
    events: Events,
    bar: bar::Bar,
    children: BTreeMap<
        String,
        (
            tokio::sync::watch::Sender<bool>,
            tokio::task::JoinHandle<()>,
        ),
    >,
}

impl Processes {
    fn start(&mut self, config: &PluginsConfig, id: &str, connection: u64) -> Result<(), String> {
        self.children.retain(|_, (_, task)| !task.is_finished());
        if self.children.len() >= MAX_CLIENTS {
            return Err("too many managed plugins".into());
        }
        let registration = config.plugins.get(id).ok_or("plugin is not registered")?;
        let command = match &registration.source {
            PluginSource::Local { command } if config.developer_mode => command.clone(),
            PluginSource::Local { .. } => return Err("developer mode is disabled".into()),
            PluginSource::Registry => vec![
                registry::command(id)
                    .map_err(|error| error.to_string())?
                    .into_os_string()
                    .into_string()
                    .map_err(|_| "plugin path is not UTF-8")?,
            ],
        };
        let (stop, receive) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(managed(
            id.to_owned(),
            command,
            self.display.clone(),
            self.config.clone(),
            self.desktop.clone(),
            self.events.clone(),
            self.bar.connection(connection),
            receive,
        ));
        self.children.insert(id.to_owned(), (stop, task));
        Ok(())
    }

    async fn stop(&mut self, id: &str) {
        if let Some((stop, task)) = self.children.remove(id) {
            let _ = stop.send(true);
            let _ = task.await;
        }
    }

    async fn suspend_disabled(&mut self, config: &PluginsConfig) {
        let disabled: Vec<_> = self
            .children
            .keys()
            .filter(|id| !registration_allowed(config, id))
            .cloned()
            .collect();
        for id in disabled {
            self.stop(&id).await;
        }
    }

    async fn shutdown(self) {
        for (stop, _) in self.children.values() {
            let _ = stop.send(true);
        }
        for (_, task) in self.children.into_values() {
            let _ = task.await;
        }
    }

    async fn control(&mut self, request: ControlRequest, id: u64) -> Result<Value, String> {
        match request.action.as_str() {
            "requests" => {
                let config =
                    PluginsConfig::load(&self.config).map_err(|error| error.to_string())?;
                let mut requests = self.events.requests.lock().unwrap();
                requests.retain(|(id, grant)| {
                    config.plugins.get(id).is_some_and(|entry| {
                        !entry.grants.contains(grant) && !entry.denied_grants.contains(grant)
                    })
                });
                let requests: Vec<_> = requests
                    .iter()
                    .map(|(id, grant)| json!({"plugin":id,"grant":grant}))
                    .collect();
                return Ok(json!({"type":"ok","requests":requests}));
            }
            "stop" => self.stop(&request.id).await,
            "restart" => {
                let config =
                    PluginsConfig::load(&self.config).map_err(|error| error.to_string())?;
                self.stop(&request.id).await;
                self.start(&config, &request.id, id)?;
            }
            _ => return Err("invalid plugin control action".into()),
        }
        Ok(json!({"type":"ok"}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lag_overflow_disconnects_notification_subscriber() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("plugins.toml");
        fs::write(
            &config,
            r#"
developer_mode = true
[plugins.test]
source = { kind = "local", command = ["example"] }
grants = ["notifications.read_titles"]
"#,
        )
        .unwrap();
        let events = Events::new();
        let (host, guest) = UnixStream::pair().unwrap();
        let task = tokio::spawn(client(
            host,
            Some("test".into()),
            config,
            root.path().join("desktop.sock"),
            events.clone(),
            bar::Bar::new().connection(1),
        ));
        let mut guest = BufReader::new(guest);
        send(
            &mut guest,
            json!({"type":"hello", "version":1, "plugin":"test"}),
        )
        .await
        .unwrap();
        send(
            &mut guest,
            json!({"type":"subscribe", "grant":"notifications.read_titles"}),
        )
        .await
        .unwrap();
        let mut response = String::new();
        guest.read_line(&mut response).await.unwrap();
        response.clear();
        guest.read_line(&mut response).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&response).unwrap()["type"],
            "subscribed"
        );
        for _ in 0..64 {
            events.notification("notification".into());
        }
        assert!(
            tokio::time::timeout(DEADLINE, task)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
        assert_eq!(guest.read_line(&mut String::new()).await.unwrap(), 0);
    }
}
