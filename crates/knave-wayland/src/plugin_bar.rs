use crate::application::Waker;
use knave_desktop_api::plugin_bar::{Click, Item, directory};
use knave_shell_ui::status_bar::PluginItem;
use std::{
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{mpsc, oneshot},
};

type Latest = Arc<Mutex<Option<Vec<PluginItem>>>>;

pub(crate) struct Client {
    latest: Latest,
    clicks: mpsc::Sender<Click>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Client {
    pub fn start(waker: Waker) -> Option<Self> {
        let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
        let display = std::env::var_os("WAYLAND_DISPLAY")?;
        let socket = directory(&runtime, &display).join("shell.sock");
        let latest = Latest::default();
        let output = Arc::clone(&latest);
        let (clicks, receiver) = mpsc::channel(16);
        let (stop, mut stopped) = oneshot::channel();
        let thread = thread::Builder::new()
            .name("knave-plugin-bar".into())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                runtime.block_on(async {
                    tokio::select! {
                        _ = &mut stopped => {},
                        _ = worker(socket, receiver, &output, &waker) => {
                            *output.lock().unwrap() = Some(Vec::new());
                            waker.wake();
                        }
                    }
                });
            })
            .ok()?;
        Some(Self {
            latest,
            clicks,
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    pub fn take(&self) -> Option<Vec<PluginItem>> {
        self.latest.lock().unwrap().take()
    }

    pub fn click(&self, id: u64, button: u32) {
        let _ = self.clicks.try_send(Click { id, button });
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

async fn worker(
    socket: PathBuf,
    mut clicks: mpsc::Receiver<Click>,
    latest: &Latest,
    waker: &Waker,
) -> io::Result<()> {
    let mut attempts = 0;
    let stream = loop {
        match UnixStream::connect(&socket).await {
            Ok(stream) => break stream,
            Err(_) if attempts < 10 => {
                attempts += 1;
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Err(error) => return Err(error),
        }
    };
    let mut stream = BufReader::new(stream);
    let mut line = Vec::new();
    let mut icons = knave_icons::IconLookup::from_process();
    loop {
        tokio::select! {
            click = clicks.recv() => {
                let Some(click) = click else { return Ok(()) };
                let mut frame = serde_json::to_vec(&click).map_err(io::Error::other)?;
                frame.push(b'\n');
                tokio::time::timeout(Duration::from_secs(1), stream.get_mut().write_all(&frame)).await??;
            }
            read = async { (&mut stream).take(65536_u64.saturating_sub(line.len() as u64)).read_until(b'\n', &mut line).await } => {
                if read? == 0 || line.last() != Some(&b'\n') {
                    return Ok(());
                }
                let items: Vec<Item> = serde_json::from_slice(&line).map_err(io::Error::other)?;
                line.clear();
                let items = items.into_iter().map(|item| {
                    let image = item.icon.as_deref().and_then(|name| {
                        let icon = icons.load(name, 24).ok()??;
                        knave_ui::UiImage::from_rgba(icon.width, icon.height, icon.rgba)
                    });
                    PluginItem { item, image }
                }).collect();
                *latest.lock().unwrap() = Some(items);
                waker.wake();
            }
        }
    }
}
