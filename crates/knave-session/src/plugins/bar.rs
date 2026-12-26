use knave_config::plugins::{PluginBarGroup, PluginGrant, PluginsConfig};
use knave_desktop_api::plugin_bar::{Click, Group, Item};
use std::{
    collections::BTreeMap,
    io,
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{broadcast, watch},
};

#[derive(Clone)]
pub(super) struct Bar {
    entries: Arc<Mutex<BTreeMap<u64, Entry>>>,
    items: watch::Sender<Vec<Item>>,
    clicks: broadcast::Sender<Click>,
}

struct Entry {
    plugin: String,
    credential: Option<String>,
    item: Item,
}

impl Bar {
    pub fn new() -> Self {
        Self {
            entries: Arc::default(),
            items: watch::channel(Vec::new()).0,
            clicks: broadcast::channel(32).0,
        }
    }

    pub fn connection(&self, id: u64) -> Connection {
        Connection {
            bar: self.clone(),
            id,
            clicks: self.clicks.subscribe(),
        }
    }

    pub fn revalidate(&self, config: &Path) {
        let mut entries = self.entries.lock().unwrap();
        entries.retain(|_, entry| {
            if let Some(group) = group(config, &entry.plugin, entry.credential.as_deref()) {
                entry.item.group = group;
                true
            } else {
                false
            }
        });
        self.publish(&entries);
    }

    fn publish(&self, entries: &BTreeMap<u64, Entry>) {
        let items: Vec<_> = entries.values().map(|entry| entry.item.clone()).collect();
        self.items.send_if_modified(|old| {
            if *old == items {
                return false;
            }
            *old = items;
            true
        });
    }

    pub async fn shell(&self, stream: UnixStream) -> io::Result<()> {
        let mut stream = BufReader::new(stream);
        let mut items = self.items.subscribe();
        let mut line = Vec::new();
        loop {
            let snapshot = items.borrow_and_update().clone();
            let mut data = serde_json::to_vec(&snapshot).map_err(io::Error::other)?;
            data.push(b'\n');
            tokio::time::timeout(super::DEADLINE, stream.get_mut().write_all(&data)).await??;
            loop {
                tokio::select! {
                    changed = items.changed() => {
                        changed.map_err(io::Error::other)?;
                        break;
                    }
                    read = async { (&mut stream).take(256_u64.saturating_sub(line.len() as u64)).read_until(b'\n', &mut line).await } => {
                        if read? == 0 || line.last() != Some(&b'\n') {
                            return Ok(());
                        }
                        let click: Click = serde_json::from_slice(&line).map_err(io::Error::other)?;
                        line.clear();
                        let _ = self.clicks.send(click);
                    }
                }
            }
        }
    }
}

pub(super) struct Connection {
    bar: Bar,
    id: u64,
    clicks: broadcast::Receiver<Click>,
}

impl Connection {
    pub fn set(
        &self,
        config: &Path,
        plugin: &str,
        credential: Option<&str>,
        text: String,
        icon: Option<String>,
        tooltip: Option<String>,
    ) -> bool {
        let Some(group) = group(config, plugin, credential) else {
            return false;
        };
        let mut entries = self.bar.entries.lock().unwrap();
        entries.insert(
            self.id,
            Entry {
                plugin: plugin.to_owned(),
                credential: credential.map(str::to_owned),
                item: Item {
                    id: self.id,
                    group,
                    text: label(&text, 32),
                    icon: icon.filter(|name| {
                        name.len() <= 96
                            && name
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                    }),
                    tooltip: tooltip.map(|text| label(&text, 120)),
                },
            },
        );
        self.bar.publish(&entries);
        true
    }

    pub fn clear(&self) {
        let mut entries = self.bar.entries.lock().unwrap();
        entries.remove(&self.id);
        self.bar.publish(&entries);
    }

    pub async fn click(&mut self) -> Result<Click, broadcast::error::RecvError> {
        loop {
            let click = self.clicks.recv().await?;
            if click.id == self.id && self.bar.entries.lock().unwrap().contains_key(&self.id) {
                return Ok(click);
            }
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.clear();
    }
}

fn group(config: &Path, plugin: &str, credential: Option<&str>) -> Option<Group> {
    if !super::authorized(config, plugin, credential, Some(PluginGrant::StatusBarItem)) {
        return None;
    }
    let config = PluginsConfig::load(config).ok()?;
    match config.plugins.get(plugin)?.bar_group? {
        PluginBarGroup::Left => Some(Group::Left),
        PluginBarGroup::Center => Some(Group::Center),
        PluginBarGroup::Right => Some(Group::Right),
    }
}

fn label(text: &str, max: usize) -> String {
    text.chars()
        .filter(|ch| !ch.is_control())
        .take(max)
        .collect()
}
