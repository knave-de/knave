//! The install record written by `install.sh`, and where to find it.
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use super::{
    UpdateError,
    version::{Stable, Timestamp, printable, valid_nightly},
};

/// The record is a few lines; anything larger is not ours.
const MAX_RECORD_BYTES: u64 = 16 * 1024;
const RECORD_PATH: &str = "knave/install/installed";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Channel {
    Stable,
    Nightly,
}

impl Channel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Nightly => "nightly",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    System,
    User,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstallRecord {
    pub release: String,
    pub channel: Channel,
    /// Empty in records from installers that predate update checks.
    pub date: Option<Timestamp>,
    pub mode: Mode,
    /// Whether a per-user install registered the login session.
    pub session_registered: bool,
}

impl InstallRecord {
    pub fn parse(text: &str) -> Result<Self, String> {
        let (mut release, mut channel, mut date, mut mode, mut session) =
            (None, None, None, None, None);
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "release" => release = Some(value),
                "channel" => channel = Some(value),
                "date" => date = Some(value),
                "mode" => mode = Some(value),
                "session" => session = Some(value),
                _ => {}
            }
        }
        // Installers that predate channels only knew stable releases.
        let channel = match channel {
            None | Some("stable") => Channel::Stable,
            Some("nightly") => Channel::Nightly,
            Some(other) => return Err(format!("unknown channel '{}'", printable(other))),
        };
        let mode = match mode {
            Some("system") => Mode::System,
            Some("user") => Mode::User,
            other => {
                return Err(format!(
                    "unknown install mode '{}'",
                    printable(other.unwrap_or(""))
                ));
            }
        };
        let release = release.ok_or("the record names no release")?;
        match channel {
            Channel::Stable => drop(release.parse::<Stable>()?),
            Channel::Nightly if valid_nightly(release) => {}
            Channel::Nightly => {
                return Err(format!("invalid nightly version '{}'", printable(release)));
            }
        }
        let date = match date {
            None | Some("") => None,
            Some(date) => Some(date.parse::<Timestamp>()?),
        };
        Ok(Self {
            release: release.to_owned(),
            channel,
            date,
            mode,
            session_registered: session != Some("no"),
        })
    }

    pub fn stable_release(&self) -> Option<Stable> {
        (self.channel == Channel::Stable)
            .then(|| self.release.parse().ok())
            .flatten()
    }

    pub fn describe(&self) -> String {
        format!(
            "{} ({}, {} install)",
            self.release,
            self.channel.as_str(),
            self.mode.as_str()
        )
    }
}

/// Where record files may live for this process.
#[derive(Clone, Debug, Default)]
pub struct Search {
    /// `KNAVE_UPDATE_RECORD`: an explicit record, for tests of installs that
    /// cannot exist on the build host.
    pub explicit: Option<PathBuf>,
    pub executable: Option<PathBuf>,
    pub data_home: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub system_prefix: PathBuf,
}

impl Search {
    pub fn from_environment() -> Self {
        let absolute = |name: &str| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        Self {
            explicit: absolute("KNAVE_UPDATE_RECORD"),
            executable: std::env::current_exe().ok(),
            data_home: absolute("XDG_DATA_HOME"),
            home: absolute("HOME"),
            system_prefix: PathBuf::from("/usr/local"),
        }
    }

    /// Candidate record files, best first. The record next to the running
    /// executable describes this install. Only an executable in a `bin`
    /// directory is an installed one; a cargo `target/` build has no install,
    /// so development builds never check for updates.
    fn candidates(&self) -> Vec<PathBuf> {
        if let Some(path) = &self.explicit {
            return vec![path.clone()];
        }
        let Some(prefix) = self
            .executable
            .as_deref()
            .and_then(Path::parent)
            .filter(|bin| bin.file_name().is_some_and(|name| name == "bin"))
            .and_then(Path::parent)
        else {
            return Vec::new();
        };
        let user = self
            .data_home
            .clone()
            .or_else(|| self.home.as_ref().map(|home| home.join(".local/share")));
        let mut paths = vec![prefix.join("share").join(RECORD_PATH)];
        paths.extend(user.map(|data| data.join(RECORD_PATH)));
        paths.push(self.system_prefix.join("share").join(RECORD_PATH));
        paths.dedup();
        paths
    }

    /// The record this process updates, or `None` when it is not installed.
    pub fn locate(&self) -> Result<Option<(PathBuf, InstallRecord)>, UpdateError> {
        for path in self.candidates() {
            match read(&path) {
                Ok(record) => return Ok(Some((path, record))),
                Err(UpdateError::NoInstall) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }
}

/// Reads one record; a missing file is `NoInstall`.
pub fn read(path: &Path) -> Result<InstallRecord, UpdateError> {
    let invalid = |reason: String| UpdateError::Record {
        path: path.to_owned(),
        reason,
    };
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(UpdateError::NoInstall);
        }
        Err(error) => return Err(invalid(error.to_string())),
    };
    let mut text = String::new();
    (&mut file)
        .take(MAX_RECORD_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|error| invalid(error.to_string()))?;
    if text.len() as u64 > MAX_RECORD_BYTES {
        return Err(invalid("the record is too large".into()));
    }
    InstallRecord::parse(&text).map_err(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = "release=0.0.1-nightly.20261220.3\nchannel=nightly\n\
        date=2026-12-19T19:45:24Z\nmode=user\ndistro=arch\nsession=yes\n\
        components=knave welcome\n";

    #[test]
    fn parses_every_field_of_a_current_record() {
        let record = InstallRecord::parse(FULL).unwrap();
        assert_eq!(record.release, "0.0.1-nightly.20261220.3");
        assert_eq!(record.channel, Channel::Nightly);
        assert_eq!(record.date.unwrap().to_string(), "2026-12-19T19:45:24Z");
        assert_eq!(record.mode, Mode::User);
        assert!(record.session_registered);
    }

    #[test]
    fn old_records_default_to_stable_without_a_date() {
        let record =
            InstallRecord::parse("release=0.0.1\nmode=system\ndate=\nsession=no\n").unwrap();
        assert_eq!(record.channel, Channel::Stable);
        assert_eq!(record.date, None);
        assert_eq!(record.mode, Mode::System);
        assert!(!record.session_registered);
        assert_eq!(record.stable_release().unwrap().to_string(), "0.0.1");
    }

    #[test]
    fn rejects_records_that_cannot_be_trusted() {
        for bad in [
            "channel=stable\nmode=user\n",
            "release=0.0.1\n",
            "release=0.0.1\nmode=root\n",
            "release=0.0.1\nmode=user\nchannel=beta\n",
            "release=0.0\nmode=user\n",
            "release=0.0.1-nightly.1\nchannel=stable\nmode=user\n",
            "release=0.0.1\nmode=user\ndate=yesterday\n",
            "release=bad version\nchannel=nightly\nmode=user\n",
        ] {
            assert!(InstallRecord::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn unknown_lines_and_comments_are_ignored() {
        let record = InstallRecord::parse("# note\nfuture=1\nrelease=1.2.3\nmode=user\nnonsense\n");
        assert_eq!(record.unwrap().release, "1.2.3");
    }

    fn install(dir: &Path, release: &str) -> PathBuf {
        let path = dir.join(RECORD_PATH);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, format!("release={release}\nmode=user\n")).unwrap();
        path
    }

    #[test]
    fn prefers_the_record_beside_the_running_executable() {
        let directory = tempfile::tempdir().unwrap();
        let prefix = directory.path().join("opt");
        install(&prefix.join("share"), "1.0.0");
        let data = directory.path().join("data");
        install(&data, "2.0.0");
        let search = Search {
            executable: Some(prefix.join("bin/knave")),
            data_home: Some(data),
            system_prefix: directory.path().join("system"),
            ..Search::default()
        };
        let (path, record) = search.locate().unwrap().unwrap();
        assert_eq!(record.release, "1.0.0");
        assert_eq!(path, prefix.join("share").join(RECORD_PATH));
    }

    #[test]
    fn falls_back_to_the_user_then_the_system_record() {
        let directory = tempfile::tempdir().unwrap();
        let system = directory.path().join("system");
        install(&system.join("share"), "3.0.0");
        let mut search = Search {
            executable: Some(directory.path().join("elsewhere/bin/knave")),
            data_home: Some(directory.path().join("data")),
            system_prefix: system.clone(),
            ..Search::default()
        };
        assert_eq!(search.locate().unwrap().unwrap().1.release, "3.0.0");
        install(&directory.path().join("data"), "2.0.0");
        assert_eq!(search.locate().unwrap().unwrap().1.release, "2.0.0");
        // Home is used when XDG_DATA_HOME is unset.
        search.data_home = None;
        search.home = Some(directory.path().join("home"));
        assert_eq!(search.locate().unwrap().unwrap().1.release, "3.0.0");
        install(&directory.path().join("home/.local/share"), "4.0.0");
        assert_eq!(search.locate().unwrap().unwrap().1.release, "4.0.0");
    }

    #[test]
    fn development_builds_have_no_install() {
        let directory = tempfile::tempdir().unwrap();
        let system = directory.path().join("system");
        install(&system.join("share"), "3.0.0");
        let search = Search {
            executable: Some(directory.path().join("repo/target/debug/knave")),
            system_prefix: system,
            ..Search::default()
        };
        assert!(search.locate().unwrap().is_none());
    }

    #[test]
    fn an_explicit_record_overrides_discovery() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("record");
        fs::write(&path, "release=5.0.0\nmode=user\n").unwrap();
        let search = Search {
            explicit: Some(path),
            executable: Some(PathBuf::from("/repo/target/debug/knave")),
            ..Search::default()
        };
        assert_eq!(search.locate().unwrap().unwrap().1.release, "5.0.0");
    }

    #[test]
    fn a_corrupt_record_is_an_error_not_a_missing_install() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("record");
        fs::write(&path, "release=nope\nmode=user\n").unwrap();
        let search = Search {
            explicit: Some(path),
            ..Search::default()
        };
        assert!(matches!(search.locate(), Err(UpdateError::Record { .. })));
    }
}
