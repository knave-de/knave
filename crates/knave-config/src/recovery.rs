//! Read-only session startup recovery. Settings editors always load the original.
use super::{Config, ConfigDocument, ConfigError, DocumentMut, atomic_write_mode};
use std::{
    env,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
};

fn cache_path(path: &Path) -> Option<PathBuf> {
    let base = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state")))?;
    let mut hash = DefaultHasher::new();
    std::path::absolute(path).ok()?.hash(&mut hash);
    Some(
        base.join("knave")
            .join(format!("last-good-{:016x}.toml", hash.finish())),
    )
}

impl ConfigDocument {
    pub fn for_startup() -> Result<Self, ConfigError> {
        let path = Self::default_path()?;
        let cache = cache_path(&path);
        Self::recover_layers(path, cache.as_deref(), super::layers::system_paths())
    }

    #[cfg(test)]
    fn recover(path: PathBuf, cache: Option<&Path>) -> Result<Self, ConfigError> {
        Self::recover_layers(path, cache, Vec::new())
    }

    fn recover_layers(
        path: PathBuf,
        cache: Option<&Path>,
        system: Vec<PathBuf>,
    ) -> Result<Self, ConfigError> {
        match Self::load_layers(path.clone(), system) {
            Ok(doc) => return Ok(doc),
            Err(error @ (ConfigError::Read { .. } | ConfigError::Path(_))) => return Err(error),
            Err(error) => eprintln!("knave: configuration rejected at startup: {error}"),
        }
        let mut doc = cache
            .filter(|p| p.is_file())
            .and_then(|p| {
                Self::load(p)
                    .map_err(|e| eprintln!("knave: unusable recovery copy: {e}"))
                    .ok()
            })
            .unwrap_or_else(|| Self {
                path: path.clone(),
                document: DocumentMut::new(),
                system: Vec::new(),
                effective_source: None,
                config: Config::default(),
                recovered: true,
            });
        doc.path = path;
        doc.recovered = true;
        // Never replay an obsolete autostart list from a backup.
        doc.config.session.startup.clear();
        Ok(doc)
    }

    pub fn recovered(&self) -> bool {
        self.recovered
    }

    pub fn remember_startup(&self) -> Result<(), ConfigError> {
        if self.recovered {
            return Ok(());
        }
        let cache =
            cache_path(&self.path).ok_or_else(|| ConfigError::Path("no state directory".into()))?;
        atomic_write_mode(&cache, self.effective_source().as_bytes(), 0o600)
    }
}

#[test]
fn recovery_is_read_only_and_strict_load_stays_strict() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let cache = dir.path().join("saved");
    super::atomic_write(
        &cache,
        b"[compositor]\nmodkey='Alt'\n[[session.startup]]\ncommand=['kitty']",
    )
    .unwrap();
    std::fs::write(&path, "broken = [").unwrap();
    let mut doc = ConfigDocument::recover(path.clone(), Some(&cache)).unwrap();
    assert!(doc.recovered());
    assert_eq!(doc.config().compositor.modkey, "Alt");
    assert!(doc.config().session.startup.is_empty());
    assert!(doc.write(Config::default()).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "broken = [");
    assert!(ConfigDocument::load(&path).is_err());
    std::fs::write(&cache, "[").unwrap();
    assert_eq!(
        ConfigDocument::recover(path.clone(), Some(&cache))
            .unwrap()
            .config(),
        &Config::default()
    );
    std::fs::write(&path, "").unwrap();
    assert!(
        !ConfigDocument::recover(path, Some(&cache))
            .unwrap()
            .recovered()
    );
}
