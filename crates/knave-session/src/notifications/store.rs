use knave_desktop_api::notifications::NotificationImage;
use knave_desktop_api::notifications::{
    MAX_IMAGE_EDGE, MAX_NOTIFICATION_RECORD_BYTES, MAX_TOTAL_IMAGE_BYTES, Notification,
};
use rusqlite::{Connection, params};
use std::collections::HashMap;
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) struct Store {
    db: Connection,
    _lock: fs::File,
    // Tracks cached byte sizes on disk without retaining decoded pixel buffers in RAM.
    image_bytes: HashMap<u64, usize>,
}
impl Store {
    pub fn path() -> Result<PathBuf, String> {
        let base = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state")))
            .ok_or("neither XDG_STATE_HOME nor HOME is available")?;
        Ok(base.join("knave/notifications.sqlite3"))
    }
    pub fn open(path: &Path) -> Result<Self, String> {
        let parent = path.parent().ok_or("history path has no parent")?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|e| e.to_string())?;
        // Do not follow a substituted database symlink; SQLite sidecars inherit private directory access.
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
        let lock = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .map_err(|e| e.to_string())?;
        use std::os::fd::AsRawFd;
        // Brief contention (a restarting session's dying file descriptors) is not a
        // second owner; wait it out briefly before reporting the history as owned.
        let mut owned = true;
        for _ in 0..10 {
            if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                owned = false;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if owned {
            return Err("notification history is already owned by another session".into());
        }
        lock.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
        let mut db = Connection::open(path).map_err(|e| e.to_string())?;
        db.busy_timeout(Duration::from_millis(100))
            .map_err(|e| e.to_string())?;
        db.execute_batch(
            "PRAGMA journal_mode=DELETE; PRAGMA secure_delete=ON; PRAGMA max_page_count=8192; PRAGMA cache_size=-512;
            CREATE TABLE IF NOT EXISTS history(id INTEGER PRIMARY KEY, json TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS state(key TEXT PRIMARY KEY, value INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS notification_images(id INTEGER PRIMARY KEY, json TEXT NOT NULL);",
        )
        .map_err(|e| e.to_string())?;
        let mut image_bytes = HashMap::new();
        let mut invalid = Vec::new();
        {
            #[derive(serde::Deserialize)]
            struct Dimensions {
                width: u32,
                height: u32,
            }

            let mut stmt = db
                .prepare("SELECT id, json FROM notification_images")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, u64>(0)?, r.get::<_, String>(1)?)))
                .map_err(|e| e.to_string())?;
            for row in rows {
                let (id, json) = row.map_err(|e| e.to_string())?;
                if json.len() <= MAX_NOTIFICATION_RECORD_BYTES
                    && let Ok(image) = serde_json::from_str::<Dimensions>(&json)
                    && (1..=MAX_IMAGE_EDGE).contains(&image.width)
                    && (1..=MAX_IMAGE_EDGE).contains(&image.height)
                {
                    image_bytes.insert(id, image.width as usize * image.height as usize * 4);
                } else {
                    invalid.push(id);
                }
            }
        }
        if !invalid.is_empty() {
            let tx = db.transaction().map_err(|e| e.to_string())?;
            for id in invalid {
                tx.execute("DELETE FROM notification_images WHERE id=?", [id])
                    .map_err(|e| e.to_string())?;
            }
            tx.commit().map_err(|e| e.to_string())?;
        }
        Ok(Self {
            db,
            _lock: lock,
            image_bytes,
        })
    }
    pub fn load_metadata(&self) -> Result<(Vec<Notification>, bool, u64), String> {
        let mut statement = self
            .db
            .prepare("SELECT json FROM history ORDER BY id DESC LIMIT 500")
            .map_err(|e| e.to_string())?;
        let rows = statement
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut entries = Vec::new();
        for row in rows {
            let json = row.map_err(|e| e.to_string())?;
            if json.len() > MAX_NOTIFICATION_RECORD_BYTES {
                return Err("oversized history record".into());
            }
            let mut n: Notification =
                serde_json::from_str(&json).map_err(|e| format!("invalid history: {e}"))?;
            n.image = None;
            n.live = false;
            n.banner = false;
            n.actions.clear();
            entries.push(n);
        }
        entries.sort_by_key(|n| std::cmp::Reverse((n.created_ms, n.id)));
        let read = |key: &str, default: u64| {
            self.db
                .query_row("SELECT value FROM state WHERE key=?", [key], |r| {
                    r.get::<_, u64>(0)
                })
                .or_else(|e| {
                    if matches!(e, rusqlite::Error::QueryReturnedNoRows) {
                        Ok(default)
                    } else {
                        Err(e)
                    }
                })
                .map_err(|e| e.to_string())
        };
        Ok((entries, read("dnd", 0)? != 0, read("next", 1)?))
    }
    pub fn load_images(&mut self, ids: &[u64]) -> Result<HashMap<u64, NotificationImage>, String> {
        let mut images = HashMap::new();
        if ids.is_empty() || self.image_bytes.is_empty() {
            return Ok(images);
        }
        let mut statement = self
            .db
            .prepare_cached("SELECT json FROM notification_images WHERE id=?")
            .map_err(|e| e.to_string())?;
        let mut image_bytes = 0usize;
        for &id in ids {
            if !self.image_bytes.contains_key(&id) || images.contains_key(&id) {
                continue;
            }
            let json = match statement.query_row([id], |r| r.get::<_, String>(0)) {
                Ok(json) => json,
                Err(rusqlite::Error::QueryReturnedNoRows) => continue,
                Err(e) => return Err(e.to_string()),
            };
            let image: NotificationImage = match (json.len() <= MAX_NOTIFICATION_RECORD_BYTES)
                .then(|| serde_json::from_str(&json).ok())
                .flatten()
            {
                Some(image) => image,
                None => {
                    eprintln!("knave-session: removing invalid cached notification image {id}");
                    self.db
                        .execute("DELETE FROM notification_images WHERE id=?", [id])
                        .map_err(|e| e.to_string())?;
                    self.image_bytes.remove(&id);
                    continue;
                }
            };
            if image_bytes + image.pixels().len() <= MAX_TOTAL_IMAGE_BYTES {
                image_bytes += image.pixels().len();
                images.insert(id, image);
            }
        }
        Ok(images)
    }
    #[cfg(test)]
    pub fn load(&mut self) -> Result<(Vec<Notification>, bool, u64), String> {
        let (mut entries, dnd, next) = self.load_metadata()?;
        let ids: Vec<u64> = entries
            .iter()
            .filter(|n| self.image_bytes.contains_key(&n.id))
            .map(|n| n.id)
            .collect();
        let mut images = self.load_images(&ids)?;
        for entry in &mut entries {
            entry.image = images.remove(&entry.id);
        }
        Ok((entries, dnd, next))
    }
    #[cfg(test)]
    pub fn save(&mut self, entries: &[Notification], dnd: bool, next: u64) -> Result<(), String> {
        let updates: Vec<(u64, Option<NotificationImage>)> = entries
            .iter()
            .filter_map(|entry| {
                if let Some(image) = &entry.image {
                    Some((entry.id, Some(image.clone())))
                } else if self.image_bytes.contains_key(&entry.id) {
                    Some((entry.id, None))
                } else {
                    None
                }
            })
            .collect();
        self.save_with_image_updates(entries, &updates, dnd, next)
    }
    pub fn save_with_image_updates(
        &mut self,
        entries: &[Notification],
        image_updates: &[(u64, Option<NotificationImage>)],
        dnd: bool,
        next: u64,
    ) -> Result<(), String> {
        let tx = self.db.transaction().map_err(|e| e.to_string())?;
        let keep: Vec<_> = entries.iter().map(|n| n.id).collect();
        if keep.is_empty() {
            tx.execute("DELETE FROM history", [])
                .map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM notification_images", [])
                .map_err(|e| e.to_string())?;
        } else {
            let placeholders = vec!["?"; keep.len()].join(",");
            tx.execute(
                &format!("DELETE FROM history WHERE id NOT IN ({placeholders})"),
                rusqlite::params_from_iter(keep.iter()),
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                &format!("DELETE FROM notification_images WHERE id NOT IN ({placeholders})"),
                rusqlite::params_from_iter(keep.iter()),
            )
            .map_err(|e| e.to_string())?;
        }
        let mut next_bytes = self.image_bytes.clone();
        next_bytes.retain(|id, _| keep.contains(id));
        for (id, update) in image_updates {
            if !keep.contains(id) {
                continue;
            }
            if let Some(image) = update {
                tx.execute(
                    "INSERT INTO notification_images(id,json) VALUES (?,?) ON CONFLICT(id) DO UPDATE SET json=excluded.json WHERE notification_images.json != excluded.json",
                    params![*id, serde_json::to_string(image).map_err(|e| e.to_string())?],
                )
                .map_err(|e| e.to_string())?;
                next_bytes.insert(*id, image.pixels().len());
            } else {
                tx.execute("DELETE FROM notification_images WHERE id=?", [*id])
                    .map_err(|e| e.to_string())?;
                next_bytes.remove(id);
            }
        }
        let mut total_image_bytes = 0usize;
        for entry in entries {
            if let Some(&len) = next_bytes.get(&entry.id) {
                if total_image_bytes + len <= MAX_TOTAL_IMAGE_BYTES {
                    total_image_bytes += len;
                } else {
                    tx.execute("DELETE FROM notification_images WHERE id=?", [entry.id])
                        .map_err(|e| e.to_string())?;
                    next_bytes.remove(&entry.id);
                }
            }
            let mut archived = entry.clone();
            archived.image = None;
            archived.actions.clear();
            archived.live = false;
            archived.banner = false;
            tx.execute(
                "INSERT INTO history(id,json) VALUES (?,?) ON CONFLICT(id) DO UPDATE SET json=excluded.json WHERE history.json != excluded.json",
                params![
                    archived.id,
                    serde_json::to_string(&archived).map_err(|e| e.to_string())?
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        for (key, value) in [("dnd", u64::from(dnd)), ("next", next)] {
            tx.execute(
                "INSERT INTO state(key,value) VALUES (?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value WHERE state.value != excluded.value",
                params![key, value],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        self.image_bytes = next_bytes;
        Ok(())
    }
}
