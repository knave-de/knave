//! Session-bus StatusNotifier watcher and host. One cancellable worker owns all
//! transport, icon decoding and action calls; the frame thread sees snapshots.
use crate::Waker;
use crate::tray_menu::MenuRow;
use futures_util::StreamExt;
use knave_icons::IconLookup;
use knave_shell_ui::status_bar::Applet;
use knave_ui::UiImage;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::Duration,
};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use zbus::{Connection, MessageStream, Proxy, message::Header};

const PATH: &str = "/StatusNotifierWatcher";
const KDE: &str = "org.kde.StatusNotifierWatcher";
const FDO: &str = "org.freedesktop.StatusNotifierWatcher";
const MAX_ITEMS: usize = 32;
const BASE_ICON_SIZE: u32 = 22;
const TIMEOUT: Duration = Duration::from_secs(2);
const ITEM_REFRESH_TIMEOUT: Duration = Duration::from_millis(700);
const MENU_CACHE_TIMEOUT: Duration = Duration::from_millis(350);
const MAX_MENU_CACHE_ARG_BYTES: usize = 64 * 1024;
type Update = Result<Vec<Applet>, String>;
type Pixmaps = Vec<(i32, i32, Vec<u8>)>;

fn icon_pixel_size(scale: f64) -> u32 {
    let factor = if scale.is_finite() {
        scale.clamp(1.0, 8.0)
    } else {
        1.0
    };
    ((f64::from(BASE_ICON_SIZE) * factor).round() as u32).clamp(BASE_ICON_SIZE, 256)
}

struct IconCache {
    process: IconLookup,
    theme_paths: HashMap<PathBuf, IconLookup>,
}

impl IconCache {
    fn new() -> Self {
        Self {
            process: IconLookup::from_process(),
            theme_paths: HashMap::new(),
        }
    }

    fn load(&mut self, name: &str, theme_path: Option<&str>, size: u32) -> Option<UiImage> {
        if let Some(raw) = theme_path.filter(|path| !path.is_empty()) {
            let dir = PathBuf::from(raw);
            if dir.is_absolute() && dir.is_dir() {
                if !self.theme_paths.contains_key(&dir) && self.theme_paths.len() >= MAX_ITEMS {
                    self.theme_paths.clear();
                }
                let lookup = self
                    .theme_paths
                    .entry(dir.clone())
                    .or_insert_with(|| IconLookup::new(vec![dir.clone()], vec![dir]));
                if let Ok(Some(icon)) = lookup.load(name, size) {
                    return UiImage::from_rgba(icon.width, icon.height, icon.rgba);
                }
            }
        }
        let icon = self.process.load(name, size).ok()??;
        UiImage::from_rgba(icon.width, icon.height, icon.rgba)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Activate,
    ContextMenu,
    SecondaryActivate,
    Scroll(i32),
}
#[derive(Clone, Copy, Debug)]
struct Command {
    id: u64,
    action: Action,
    x: i32,
    y: i32,
    output: usize,
}
struct AbortTask<T>(tokio::task::JoinHandle<T>);
type RefreshResult = zbus::Result<(Vec<Endpoint>, u64, IconCache)>;
type RefreshTask = AbortTask<RefreshResult>;
impl<T> Drop for AbortTask<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}
#[derive(Clone)]
struct Endpoint {
    id: u64,
    owner: String,
    path: String,
    menu_only: bool,
    registration: String,
    item_interface: String,
    menu_path: Option<String>,
    menu_rows: Option<Vec<MenuRow>>,
    applet: Option<Applet>,
}
#[derive(Default)]
struct Registry {
    items: Vec<Endpoint>,
    next_id: u64,
}
#[derive(Clone, Default)]
struct Watcher {
    registry: Arc<Mutex<Registry>>,
    changed: Arc<Notify>,
}

impl Watcher {
    async fn register(
        &self,
        service: &str,
        header: Header<'_>,
        conn: &Connection,
    ) -> zbus::fdo::Result<()> {
        let sender = header
            .sender()
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("missing sender".into()))?;
        let (name, path) = if service.starts_with('/') {
            (sender.as_str(), service)
        } else {
            (service, "/StatusNotifierItem")
        };
        zbus::zvariant::ObjectPath::try_from(path)
            .map_err(|e| zbus::fdo::Error::InvalidArgs(e.to_string()))?;
        let bus = zbus::fdo::DBusProxy::new(conn).await?;
        let name = zbus::names::BusName::try_from(name)
            .map_err(|e| zbus::fdo::Error::InvalidArgs(e.to_string()))?;
        let owner = bus.get_name_owner(name.clone()).await?.to_string();
        let key = format!("{owner}{path}");
        {
            let mut registry = self.registry.lock().unwrap();
            if registry
                .items
                .iter()
                .any(|i| i.owner == owner && i.path == path)
            {
                return Ok(());
            }
            if registry.items.len() >= MAX_ITEMS {
                return Err(zbus::fdo::Error::LimitsExceeded(
                    "tray item limit reached".into(),
                ));
            }
            registry.next_id += 1;
            let id = registry.next_id;
            registry.items.push(Endpoint {
                id,
                owner,
                path: path.into(),
                menu_only: false,
                registration: name.to_string(),
                item_interface: "org.kde.StatusNotifierItem".into(),
                menu_path: None,
                menu_rows: None,
                applet: None,
            });
        }
        emit(conn, "StatusNotifierItemRegistered", &(key,)).await;
        self.changed.notify_one();
        Ok(())
    }
    fn items(&self) -> Vec<String> {
        self.registry
            .lock()
            .unwrap()
            .items
            .iter()
            .map(|i| format!("{}{}", i.owner, i.path))
            .collect()
    }
}

// Both wire dialects are used by real applications; they share one registry.
macro_rules! watcher_interface {
    ($ty:ident, $interface:literal) => {
        struct $ty(Watcher);
        #[zbus::interface(name = $interface)]
        impl $ty {
            async fn register_status_notifier_item(
                &self,
                service: &str,
                #[zbus(header)] header: Header<'_>,
                #[zbus(connection)] conn: &Connection,
            ) -> zbus::fdo::Result<()> {
                self.0.register(service, header, conn).await
            }
            async fn register_status_notifier_host(
                &self,
                service: &str,
                #[zbus(connection)] conn: &Connection,
            ) -> zbus::fdo::Result<()> {
                let name = zbus::names::BusName::try_from(service)
                    .map_err(|e| zbus::fdo::Error::InvalidArgs(e.to_string()))?;
                zbus::fdo::DBusProxy::new(conn)
                    .await?
                    .get_name_owner(name)
                    .await?;
                emit(conn, "StatusNotifierHostRegistered", &()).await;
                Ok(())
            }
            #[zbus(property)]
            fn registered_status_notifier_items(&self) -> Vec<String> {
                self.0.items()
            }
            #[zbus(property)]
            fn is_status_notifier_host_registered(&self) -> bool {
                true
            }
            #[zbus(property)]
            fn protocol_version(&self) -> i32 {
                0
            }
            #[allow(dead_code)]
            #[zbus(signal)]
            async fn status_notifier_item_registered(
                emitter: &zbus::object_server::SignalEmitter<'_>,
                service: &str,
            ) -> zbus::Result<()>;
            #[allow(dead_code)]
            #[zbus(signal)]
            async fn status_notifier_item_unregistered(
                emitter: &zbus::object_server::SignalEmitter<'_>,
                service: &str,
            ) -> zbus::Result<()>;
            #[allow(dead_code)]
            #[zbus(signal)]
            async fn status_notifier_host_registered(
                emitter: &zbus::object_server::SignalEmitter<'_>,
            ) -> zbus::Result<()>;
        }
    };
}
watcher_interface!(KdeWatcher, "org.kde.StatusNotifierWatcher");
watcher_interface!(FdoWatcher, "org.freedesktop.StatusNotifierWatcher");

async fn emit<B: serde::Serialize + zbus::zvariant::DynamicType>(
    conn: &Connection,
    member: &str,
    body: &B,
) {
    for interface in [KDE, FDO] {
        if let Err(error) = conn
            .emit_signal(None::<&str>, PATH, interface, member, body)
            .await
        {
            eprintln!("knave-shell: tray signal: {error}");
        }
    }
}

pub struct TrayClient {
    commands: mpsc::Sender<Command>,
    icon_size: watch::Sender<u32>,
    updates: Arc<Mutex<Option<Update>>>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}
impl TrayClient {
    pub fn start(waker: Waker) -> Self {
        let (commands, mut jobs) = mpsc::channel(16);
        let (icon_size, mut icon_size_rx) = watch::channel(BASE_ICON_SIZE);
        let updates = Arc::new(Mutex::new(None));
        let output = updates.clone();
        let (stop, mut stopped) = oneshot::channel();
        let thread = std::thread::spawn(move || {
            let publish = |update| {
                *output.lock().unwrap() = Some(update);
                waker.wake();
            };
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    publish(Err(error.to_string()));
                    return;
                }
            };
            runtime.block_on(async {
                let mut backoff = Duration::from_millis(250);
                loop {
                    let result = tokio::select! {
                        _ = &mut stopped => break,
                        result = serve(&mut jobs, &mut icon_size_rx, &publish) => result,
                    };
                    if let Err(error) = result { publish(Err(error.to_string())); }
                    tokio::select! { _ = &mut stopped => break, _ = tokio::time::sleep(backoff) => {} }
                    backoff = (backoff * 2).min(Duration::from_secs(5));
                }
            });
        });
        Self {
            commands,
            icon_size,
            updates,
            stop: Some(stop),
            thread: Some(thread),
        }
    }
    pub fn set_scale(&self, scale: f64) {
        let next = icon_pixel_size(scale);
        self.icon_size.send_if_modified(|current| {
            if *current == next {
                false
            } else {
                *current = next;
                true
            }
        });
    }
    pub fn latest(&self) -> Option<Update> {
        self.updates.lock().unwrap().take()
    }
    pub fn command(
        &self,
        id: u64,
        action: Action,
        x: i32,
        y: i32,
        output: usize,
    ) -> Result<(), String> {
        self.commands
            .try_send(Command {
                id,
                action,
                x,
                y,
                output,
            })
            .map_err(|e| format!("tray action queue unavailable: {e}"))
    }
}
impl Drop for TrayClient {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

async fn serve(
    jobs: &mut mpsc::Receiver<Command>,
    icon_size: &mut watch::Receiver<u32>,
    publish: &impl Fn(Update),
) -> zbus::Result<()> {
    let conn = zbus::connection::Builder::session()?
        .method_timeout(TIMEOUT)
        .build()
        .await?;
    // Subscribe before advertising the watcher, so no registration or exit is lost.
    let mut signals = futures_util::stream::SelectAll::new();
    for interface in [
        KDE,
        FDO,
        "org.kde.StatusNotifierItem",
        "org.freedesktop.StatusNotifierItem",
        "org.freedesktop.DBus.Properties",
        "org.freedesktop.DBus",
    ] {
        let mut rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(interface)?;
        if interface == "org.freedesktop.DBus" {
            rule = rule
                .sender("org.freedesktop.DBus")?
                .member("NameOwnerChanged")?;
        }
        signals.push(MessageStream::for_match_rule(rule.build(), &conn, Some(16)).await?);
    }
    let watcher = Watcher::default();
    conn.object_server()
        .at(PATH, KdeWatcher(watcher.clone()))
        .await?;
    conn.object_server()
        .at(PATH, FdoWatcher(watcher.clone()))
        .await?;
    let flags = zbus::fdo::RequestNameFlags::DoNotQueue.into();
    let own = match conn.request_name_with_flags(KDE, flags).await {
        Ok(_) => true,
        Err(zbus::Error::NameTaken) => false,
        Err(error) => return Err(error),
    };
    if own {
        match conn.request_name_with_flags(FDO, flags).await {
            Ok(_) | Err(zbus::Error::NameTaken) => {}
            Err(error) => return Err(error),
        }
    }
    let host_name = format!("org.kde.StatusNotifierHost.knave.p{}", std::process::id());
    conn.request_name_with_flags(host_name.as_str(), flags)
        .await?;
    let proxy = Proxy::new(&conn, KDE, PATH, KDE).await?;
    proxy
        .call::<_, _, ()>("RegisterStatusNotifierHost", &(host_name.as_str(),))
        .await?;
    let mut endpoints = Vec::new();
    let mut next_id = 0;
    let mut icons = Some(IconCache::new());
    let mut target_size = *icon_size.borrow_and_update();
    let mut size_closed = false;
    let mut refresh_all = true;
    let mut dirty_items: HashSet<(String, String)> = HashSet::new();
    let mut refresh: Option<RefreshTask> = None;
    let mut actions = tokio::task::JoinSet::new();
    let mut menu: Option<tokio::process::Child> = None;
    loop {
        tokio::select! {
            _ = watcher.changed.notified() => refresh_all = true,
            changed = icon_size.changed(), if !size_closed => {
                match changed {
                    Ok(()) => {
                        let next = *icon_size.borrow_and_update();
                        if next != target_size {
                            target_size = next;
                            refresh_all = true;
                        }
                    }
                    Err(_) => size_closed = true,
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(40)), if (refresh_all || !dirty_items.is_empty()) && refresh.is_none() => {
                let all = std::mem::take(&mut refresh_all);
                let only = std::mem::take(&mut dirty_items);
                let cache = icons.take().unwrap_or_else(IconCache::new);
                refresh = Some(AbortTask(tokio::spawn(refresh_items(
                    conn.clone(),
                    endpoints.clone(),
                    next_id,
                    cache,
                    target_size,
                    all,
                    only,
                ))));
            }
            result = async {
                match refresh.as_mut() {
                    Some(task) => (&mut task.0).await,
                    None => std::future::pending().await,
                }
            }, if refresh.is_some() => {
                refresh = None;
                match result {
                    Ok(Ok((fresh, id, cache))) => {
                        icons = Some(cache);
                        next_id = id;
                        endpoints = fresh;
                        publish(Ok(endpoints.iter().filter_map(|e| e.applet.clone()).collect()));
                    }
                    Ok(Err(error)) => {
                        eprintln!("knave-shell: tray refresh failed: {error}");
                        if refresh_all || !dirty_items.is_empty() { continue; }
                    }
                    Err(error) => eprintln!("knave-shell: tray refresh task failed: {error}"),
                }
            }
            _ = actions.join_next(), if !actions.is_empty() => {}
            message = signals.next() => {
                let message = message.ok_or_else(|| zbus::Error::Failure("tray bus disconnected".into()))??;
                let header = message.header();
                let interface = header.interface().map(|i| i.as_str()).unwrap_or("");
                let member = header.member().map(|m| m.as_str()).unwrap_or("");
                if interface == "org.freedesktop.DBus" && member == "NameOwnerChanged" {
                    let (name, old, _new): (String, String, String) = message.body().deserialize()?;
                    if name == KDE && !old.is_empty() { return Err(zbus::Error::Failure("tray watcher changed; reconnecting".into())); }
                    if own && !old.is_empty() {
                        let removed = {
                            let mut registry = watcher.registry.lock().unwrap();
                            let removed: Vec<_> = registry.items.iter().filter(|i| i.owner == name || i.registration == name).map(|i| format!("{}{}", i.owner, i.path)).collect();
                            registry.items.retain(|i| i.owner != name && i.registration != name);
                            removed
                        };
                        for key in &removed { emit(&conn, "StatusNotifierItemUnregistered", &(key,)).await; }
                        refresh_all |= !removed.is_empty();
                    }
                } else if interface == KDE || interface == FDO {
                    refresh_all = true;
                } else if matches!(
                    interface,
                    "org.kde.StatusNotifierItem"
                        | "org.freedesktop.StatusNotifierItem"
                        | "org.freedesktop.DBus.Properties"
                ) && let (Some(sender), Some(path)) = (header.sender(), header.path())
                    && endpoints
                        .iter()
                        .any(|e| e.owner == sender.as_str() && e.path == path.as_str())
                {
                    dirty_items.insert((sender.as_str().to_owned(), path.as_str().to_owned()));
                }
            }
            _ = async { menu.as_mut().unwrap().wait().await }, if menu.is_some() => { menu = None; },
            job = jobs.recv() => {
                let Some(job) = job else { return Ok(()) };
                if let Some(endpoint) = endpoints.iter().find(|e| e.id == job.id) {
                    let opens_menu = matches!(job.action, Action::ContextMenu)
                        || (matches!(job.action, Action::Activate) && endpoint.menu_only);
                    if opens_menu {
                        if let Err(error) = activate(&conn, endpoint, job, &mut menu).await {
                            eprintln!("knave-shell: tray action failed: {error}");
                        }
                    } else if actions.len() < 16 {
                        let conn = conn.clone();
                        let endpoint = endpoint.clone();
                        actions.spawn(async move {
                            if let Err(error) = activate(&conn, &endpoint, job, &mut None).await {
                                eprintln!("knave-shell: tray action failed: {error}");
                            }
                        });
                    } else {
                        eprintln!("knave-shell: tray action queue is full");
                    }
                }
            }
        }
    }
}

async fn refresh_endpoint(
    conn: &Connection,
    endpoint: &mut Endpoint,
    icons: &mut IconCache,
    icon_size: u32,
) {
    match tokio::time::timeout(
        ITEM_REFRESH_TIMEOUT,
        read_item(conn, endpoint, icons, icon_size),
    )
    .await
    {
        Ok(Ok(applet)) => endpoint.applet = applet,
        Ok(Err(error)) => eprintln!("knave-shell: tray item {}: {error}", endpoint.registration),
        Err(_) => eprintln!(
            "knave-shell: tray item {}: refresh timed out",
            endpoint.registration
        ),
    }
    if let Some(menu_path) = endpoint.menu_path.as_deref() {
        match tokio::time::timeout(
            MENU_CACHE_TIMEOUT,
            read_menu_rows(conn, endpoint, menu_path),
        )
        .await
        {
            Ok(Ok(rows)) => endpoint.menu_rows = Some(rows),
            Ok(Err(error)) => {
                eprintln!(
                    "knave-shell: tray item {} menu cache: {error}",
                    endpoint.registration
                )
            }
            Err(_) => {
                eprintln!(
                    "knave-shell: tray item {} menu cache timed out",
                    endpoint.registration
                )
            }
        }
    }
}

async fn refresh_items(
    conn: Connection,
    old_endpoints: Vec<Endpoint>,
    mut next_id: u64,
    mut icons: IconCache,
    icon_size: u32,
    refresh_all: bool,
    dirty_items: HashSet<(String, String)>,
) -> zbus::Result<(Vec<Endpoint>, u64, IconCache)> {
    if !refresh_all {
        let mut endpoints = Vec::with_capacity(old_endpoints.len());
        for mut endpoint in old_endpoints {
            if dirty_items.contains(&(endpoint.owner.clone(), endpoint.path.clone())) {
                refresh_endpoint(&conn, &mut endpoint, &mut icons, icon_size).await;
            }
            endpoints.push(endpoint);
        }
        return Ok((endpoints, next_id, icons));
    }
    let fresh = Proxy::new(&conn, KDE, PATH, KDE).await?;
    let registered: Vec<String> = fresh.get_property("RegisteredStatusNotifierItems").await?;
    let old: HashMap<_, _> = old_endpoints
        .into_iter()
        .map(|endpoint| (endpoint.registration.clone(), endpoint))
        .collect();
    let bus = zbus::fdo::DBusProxy::new(&conn).await?;
    let mut endpoints = Vec::new();
    for key in registered.into_iter().take(MAX_ITEMS) {
        let Some((name, tail)) = key.split_once('/') else {
            continue;
        };
        let path = format!("/{tail}");
        let previous = old.get(&key);
        let id = previous.map(|e| e.id).unwrap_or_else(|| {
            next_id += 1;
            next_id
        });
        let name = match zbus::names::BusName::try_from(name) {
            Ok(name) => name,
            Err(_) => continue,
        };
        let owner = match bus.get_name_owner(name).await {
            Ok(owner) => owner.to_string(),
            Err(_) => {
                if let Some(prior) = previous {
                    endpoints.push(prior.clone());
                }
                continue;
            }
        };
        let prior = previous.filter(|endpoint| endpoint.owner == owner);
        let mut endpoint = Endpoint {
            id,
            owner,
            path,
            menu_only: prior.is_some_and(|e| e.menu_only),
            registration: key.clone(),
            item_interface: prior
                .map(|e| e.item_interface.clone())
                .unwrap_or_else(|| "org.kde.StatusNotifierItem".into()),
            menu_path: prior.and_then(|e| e.menu_path.clone()),
            menu_rows: prior.and_then(|e| e.menu_rows.clone()),
            applet: prior.and_then(|e| e.applet.clone()),
        };
        refresh_endpoint(&conn, &mut endpoint, &mut icons, icon_size).await;
        endpoints.push(endpoint);
    }
    Ok((endpoints, next_id, icons))
}

async fn read_menu_rows(
    conn: &Connection,
    endpoint: &Endpoint,
    menu_path: &str,
) -> zbus::Result<Vec<MenuRow>> {
    let proxy = Proxy::new(
        conn,
        endpoint.owner.as_str(),
        menu_path,
        "com.canonical.dbusmenu",
    )
    .await?;
    let (_, layout): (u32, crate::tray_menu::WireLayout) = proxy
        .call("GetLayout", &(0_i32, 1_i32, Vec::<&str>::new()))
        .await?;
    crate::tray_menu::rows(layout)
}

async fn item_proxy<'a>(conn: &'a Connection, endpoint: &'a Endpoint) -> zbus::Result<Proxy<'a>> {
    let proxy = Proxy::new(
        conn,
        endpoint.owner.as_str(),
        endpoint.path.as_str(),
        endpoint.item_interface.as_str(),
    )
    .await?;
    // The original freedesktop dialect is less common but has the same properties.
    if proxy.get_property::<String>("Status").await.is_ok() {
        return Ok(proxy);
    }
    Proxy::new(
        conn,
        endpoint.owner.as_str(),
        endpoint.path.as_str(),
        "org.freedesktop.StatusNotifierItem",
    )
    .await
}

async fn read_item(
    conn: &Connection,
    endpoint: &mut Endpoint,
    icons: &mut IconCache,
    icon_size: u32,
) -> zbus::Result<Option<Applet>> {
    let proxy = item_proxy(conn, endpoint).await?;
    let item_interface = proxy.interface().to_string();
    let cached_menu_path = endpoint.menu_path.clone();
    let menu_property = proxy
        .get_property::<zbus::zvariant::OwnedObjectPath>("Menu")
        .await
        .ok();
    let menu_path = match menu_property.as_ref() {
        Some(path) if path.as_str() != "/" => Some(path.to_string()),
        Some(_) => None,
        None => cached_menu_path.clone(),
    };
    let clear_menu_cache = menu_property.as_ref().is_some_and(|path| {
        path.as_str() == "/" || Some(path.as_str()) != cached_menu_path.as_deref()
    });
    let status: String = proxy.get_property("Status").await?;
    let menu_only = proxy
        .get_property::<bool>("ItemIsMenu")
        .await
        .unwrap_or(false);
    if status == "Passive" {
        drop(proxy);
        endpoint.item_interface = item_interface;
        endpoint.menu_path = menu_path;
        if clear_menu_cache {
            endpoint.menu_rows = None;
        }
        endpoint.menu_only = menu_only;
        return Ok(None);
    }
    let attention = matches!(status.as_str(), "NeedsAttention" | "RequestingAttention");
    let title: String = proxy
        .get_property("Title")
        .await
        .unwrap_or_else(|_| "Application".into());
    let theme_path = proxy
        .get_property::<String>("IconThemePath")
        .await
        .ok()
        .filter(|path| !path.is_empty());
    let prefix = if attention { "AttentionIcon" } else { "Icon" };
    let mut image = read_icon(&proxy, prefix, theme_path.as_deref(), icon_size, icons).await;
    if image.is_none() && attention {
        image = read_icon(&proxy, "Icon", theme_path.as_deref(), icon_size, icons).await;
    }
    drop(proxy);
    endpoint.item_interface = item_interface;
    endpoint.menu_path = menu_path;
    if clear_menu_cache {
        endpoint.menu_rows = None;
    }
    endpoint.menu_only = menu_only;
    Ok(Some(Applet {
        id: endpoint.id,
        title: title.chars().take(128).collect(),
        image,
        attention,
    }))
}
async fn read_icon(
    proxy: &Proxy<'_>,
    prefix: &str,
    theme_path: Option<&str>,
    size: u32,
    icons: &mut IconCache,
) -> Option<UiImage> {
    if let Ok(name) = proxy.get_property::<String>(&format!("{prefix}Name")).await
        && let Some(image) = icons.load(&name, theme_path, size)
    {
        return Some(image);
    }
    let pixmaps = proxy
        .get_property::<Pixmaps>(&format!("{prefix}Pixmap"))
        .await
        .ok()?;
    decode_pixmap(pixmaps, size)
}
fn decode_pixmap(pixmaps: Pixmaps, target: u32) -> Option<UiImage> {
    let target = target.clamp(8, 512) as i32;
    let (w, h, pixels) = pixmaps
        .into_iter()
        .filter(|(w, h, p)| {
            *w > 0 && *h > 0 && *w <= 512 && *h <= 512 && p.len() == *w as usize * *h as usize * 4
        })
        .min_by_key(|(w, h, _)| (w.abs_diff(target) + h.abs_diff(target), *w < target))?;
    let rgba = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[1], p[2], p[3], p[0]])
        .collect();
    UiImage::from_rgba(w as u32, h as u32, rgba)
}
async fn activate(
    conn: &Connection,
    endpoint: &Endpoint,
    command: Command,
    menu: &mut Option<tokio::process::Child>,
) -> zbus::Result<()> {
    let method = match command.action {
        Action::Activate if endpoint.menu_only => "ContextMenu",
        Action::Activate => "Activate",
        Action::ContextMenu => "ContextMenu",
        Action::SecondaryActivate => "SecondaryActivate",
        Action::Scroll(delta) => {
            let proxy = item_proxy(conn, endpoint).await?;
            return proxy.call("Scroll", &(delta, "vertical")).await;
        }
    };
    if method == "ContextMenu" && endpoint.menu_path.is_some() {
        // Replace and reap the previous popup; no detached children survive the host.
        *menu = None;
        let cached_rows = serialize_menu_rows(endpoint.menu_rows.as_deref().unwrap_or(&[]))?;
        let child = tokio::process::Command::new(
            std::env::current_exe().map_err(|e| zbus::Error::Failure(e.to_string()))?,
        )
        .args([
            "--internal",
            "shell",
            "tray-menu",
            &endpoint.owner,
            &endpoint.path,
            endpoint.menu_path.as_deref().unwrap_or("/"),
            &cached_rows,
            &command.x.to_string(),
            &command.y.to_string(),
            &command.output.to_string(),
        ])
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| zbus::Error::Failure(e.to_string()))?;
        *menu = Some(child);
        return Ok(());
    }
    let proxy = item_proxy(conn, endpoint).await?;
    proxy.call(method, &(command.x, command.y)).await
}

fn serialize_menu_rows(rows: &[MenuRow]) -> zbus::Result<String> {
    let mut rows = rows.to_vec();
    loop {
        let encoded = serde_json::to_string(&rows)
            .map_err(|error| zbus::Error::Failure(error.to_string()))?;
        if encoded.len() <= MAX_MENU_CACHE_ARG_BYTES {
            return Ok(encoded);
        }
        if rows.is_empty() {
            return Err(zbus::Error::Failure(
                "could not fit cached tray menu within argument limit".into(),
            ));
        }
        rows.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pixmaps_validate_size_and_convert_network_argb() {
        assert!(
            decode_pixmap(
                vec![(513, 1, vec![]), (-1, 1, vec![]), (1, 1, vec![0; 3])],
                BASE_ICON_SIZE,
            )
            .is_none()
        );
        let image = decode_pixmap(vec![(1, 1, vec![128, 20, 40, 60])], BASE_ICON_SIZE).unwrap();
        assert_eq!(image.pixels(), &[20, 40, 60, 128]);
    }

    #[test]
    fn pixmaps_prefer_closest_size_for_target_scale() {
        let small = (22, 22, vec![0xff; 22 * 22 * 4]);
        let large = (44, 44, vec![0xaa; 44 * 44 * 4]);
        let at_1x = decode_pixmap(vec![small.clone(), large.clone()], 22).unwrap();
        assert_eq!((at_1x.width(), at_1x.height()), (22, 22));
        let at_2x = decode_pixmap(vec![small, large], 44).unwrap();
        assert_eq!((at_2x.width(), at_2x.height()), (44, 44));
    }

    #[test]
    fn icon_pixel_size_scales_and_clamps() {
        assert_eq!(icon_pixel_size(1.0), 22);
        assert_eq!(icon_pixel_size(1.25), 28);
        assert_eq!(icon_pixel_size(1.5), 33);
        assert_eq!(icon_pixel_size(2.0), 44);
        assert_eq!(icon_pixel_size(0.5), 22);
        assert_eq!(icon_pixel_size(f64::NAN), 22);
        assert_eq!(icon_pixel_size(16.0), 176);
    }

    #[test]
    fn icon_cache_loads_flat_and_themed_icon_theme_path() {
        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let root_path =
            std::env::temp_dir().join(format!("knave-tray-icon-theme-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root_path);
        std::fs::create_dir_all(&root_path).unwrap();
        let root = TempDir(root_path);
        let flat = root.0.join("flat");
        std::fs::create_dir(&flat).unwrap();
        std::fs::write(
            flat.join("flat-badge.svg"),
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><rect width="24" height="24" fill="rgb(10, 200, 30)"/></svg>"#,
        )
        .unwrap();

        let themed = root.0.join("themed");
        let theme_dir = themed.join("hicolor/48x48/apps");
        std::fs::create_dir_all(&theme_dir).unwrap();
        std::fs::write(
            themed.join("hicolor/index.theme"),
            "[Icon Theme]\nName=Hicolor\nDirectories=48x48/apps\n\n[48x48/apps]\nSize=48\nType=Fixed\n",
        )
        .unwrap();
        std::fs::write(
            theme_dir.join("themed-badge.svg"),
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48"><rect width="48" height="48" fill="rgb(240, 120, 20)"/></svg>"#,
        )
        .unwrap();

        let mut cache = IconCache::new();
        let flat_img = cache
            .load("flat-badge", flat.to_str(), 44)
            .expect("flat IconThemePath icon");
        assert_eq!((flat_img.width(), flat_img.height()), (44, 44));
        assert_eq!(&flat_img.pixels()[..4], &[10, 200, 30, 255]);

        let themed_img = cache
            .load("themed-badge", themed.to_str(), 44)
            .expect("themed IconThemePath icon");
        assert_eq!((themed_img.width(), themed_img.height()), (44, 44));
        assert_eq!(&themed_img.pixels()[..4], &[240, 120, 20, 255]);

        // Relative or nonexistent IconThemePath entries are safely ignored.
        assert!(
            cache
                .load("nonexistent-knave-tray-icon", Some("relative/path"), 44)
                .is_none()
        );
        assert!(
            cache
                .load(
                    "nonexistent-knave-tray-icon",
                    root.0.join("missing").to_str(),
                    44,
                )
                .is_none()
        );
    }
}
