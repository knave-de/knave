//! Keep filesystem events off the compositor thread and coalesce save bursts.
use super::{ConfigDocument, Connection, DesktopCommand, Duration, desktop};
use notify::{Event, EventKind, RecursiveMode, Watcher};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};
use tokio::sync::Notify;

fn relevant(event: &Event, path: &Path, target: &Path) -> bool {
    matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_) | EventKind::Any
    ) && event.paths.iter().any(|p| p == path || p == target)
}

pub(super) async fn run(connection: Connection) {
    if let Err(error) = listen(connection).await {
        eprintln!("knave-session: automatic configuration reload unavailable: {error}");
    }
}

async fn listen(connection: Connection) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let path = std::path::absolute(ConfigDocument::default_path()?)?;
    let parent = path.parent().ok_or("configuration has no parent")?;
    std::fs::create_dir_all(parent)?;
    let wake = Arc::new(Notify::new());
    let target = Arc::new(RwLock::new(path.clone()));
    let mut watcher = notify::recommended_watcher({
        let path = path.clone();
        let target = target.clone();
        let wake = wake.clone();
        move |event: notify::Result<Event>| match event {
            Ok(e)
                if e.need_rescan()
                    || relevant(&e, &path, &target.read().unwrap_or_else(|e| e.into_inner())) =>
            {
                wake.notify_one()
            }
            Ok(_) => {}
            Err(error) => eprintln!("knave-session: configuration watch error: {error}"),
        }
    })?;
    watcher.watch(parent, RecursiveMode::NonRecursive)?;
    let mut extra: Option<PathBuf> = None;
    let mut initial = true;
    loop {
        let resolved = path.canonicalize().unwrap_or_else(|_| path.clone());
        let next = resolved
            .parent()
            .filter(|p| *p != parent)
            .map(Path::to_owned);
        if next != extra {
            if let Some(dir) = extra.take()
                && let Err(e) = watcher.unwatch(&dir)
            {
                eprintln!("knave-session: could not release config watch: {e}");
            }
            if let Some(dir) = next {
                match watcher.watch(&dir, RecursiveMode::NonRecursive) {
                    Ok(()) => extra = Some(dir),
                    Err(e) => eprintln!("knave-session: cannot watch configuration target: {e}"),
                }
            }
        }
        *target.write().unwrap_or_else(|e| e.into_inner()) = resolved;
        // An editor may temporarily unlink the file. Keep the active settings until it returns.
        if !initial
            && path.is_file()
            && let Err(e) = desktop(DesktopCommand::ReloadConfiguration).await
        {
            eprintln!("knave-session: configuration reload failed: {e}");
            let hints: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
            let body = (
                "Knave",
                0u32,
                "knave",
                "Configuration reload failed",
                "Check the file with knave config check and save it again.",
                Vec::<String>::new(),
                hints,
                6000i32,
            );
            let notice = connection.call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &body,
            );
            if !matches!(
                tokio::time::timeout(Duration::from_secs(1), notice).await,
                Ok(Ok(_))
            ) {
                eprintln!("knave-session: could not display reload failure");
            }
        }
        initial = false;
        wake.notified().await;
        while tokio::time::timeout(Duration::from_millis(250), wake.notified())
            .await
            .is_ok()
        {}
    }
}

#[test]
fn matches_rename_destinations_and_targets_but_ignores_reads() {
    use notify::event::{AccessKind, ModifyKind, RenameMode};
    let path = Path::new("/test/config.toml");
    let target = Path::new("/other/source");
    let rename = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
        .add_path("/test/tmp".into());
    assert!(!relevant(&rename, path, target));
    for p in [path, target] {
        assert!(relevant(&rename.clone().add_path(p.into()), path, target));
        assert!(!relevant(
            &Event::new(EventKind::Access(AccessKind::Read)).add_path(p.into()),
            path,
            target
        ));
    }
}
