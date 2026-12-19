//! Compares the installed release with what the release channel publishes.
use serde::Deserialize;

use super::{
    UpdateError,
    fetch::{self, FetchError, MANIFEST_LIMIT},
    record::{Channel, InstallRecord},
    version::{Stable, Timestamp, nightly_is_newer, printable, stable_is_newer, valid_nightly},
};

const DEFAULT_SITE: &str = "https://knave-de.github.io";
const DEFAULT_NIGHTLY: &str =
    "https://github.com/knave-de/knave/releases/download/nightly/nightly.toml";

/// Where release metadata and the installer come from. Environment
/// overrides accept `file://` URLs so a desktop test can run offline.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Endpoints {
    pub stable: String,
    pub nightly: String,
    pub installer: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self::with_site(DEFAULT_SITE)
    }
}

impl Endpoints {
    fn with_site(site: &str) -> Self {
        let site = site.trim_end_matches('/');
        Self {
            stable: format!("{site}/releases/stable"),
            nightly: DEFAULT_NIGHTLY.into(),
            installer: format!("{site}/install.sh"),
        }
    }

    pub fn from_environment() -> Self {
        let variable = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let mut endpoints = variable("KNAVE_UPDATE_SITE_URL")
            .map_or_else(Self::default, |site| Self::with_site(&site));
        if let Some(url) = variable("KNAVE_UPDATE_NIGHTLY_URL") {
            endpoints.nightly = url;
        }
        if let Some(url) = variable("KNAVE_UPDATE_INSTALLER_URL") {
            endpoints.installer = url;
        }
        endpoints
    }
}

/// The newest release the channel publishes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Latest {
    pub version: String,
    pub date: Option<Timestamp>,
}

impl Latest {
    pub fn is_newer_than(&self, record: &InstallRecord) -> bool {
        match record.channel {
            Channel::Stable => match (record.stable_release(), self.version.parse::<Stable>()) {
                (Some(installed), Ok(latest)) => stable_is_newer(installed, latest),
                _ => false,
            },
            Channel::Nightly => nightly_is_newer(
                &record.release,
                record.date.as_ref(),
                &self.version,
                self.date.as_ref(),
            ),
        }
    }
}

#[derive(Deserialize)]
struct Manifest {
    release: ManifestRelease,
}

#[derive(Deserialize)]
struct ManifestRelease {
    version: String,
    date: Option<String>,
}

/// Looks up the newest release on the record's channel. `None` means the
/// channel publishes nothing yet (for example, no nightly build), which is
/// not an error.
pub async fn latest(
    record: &InstallRecord,
    endpoints: &Endpoints,
) -> Result<Option<Latest>, UpdateError> {
    latest_with(record, endpoints, |url| async move {
        fetch::fetch(&url, MANIFEST_LIMIT).await
    })
    .await
}

pub(super) async fn latest_with<F, Fut>(
    record: &InstallRecord,
    endpoints: &Endpoints,
    get: F,
) -> Result<Option<Latest>, UpdateError>
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, FetchError>>,
{
    let (url, channel) = match record.channel {
        Channel::Stable => (&endpoints.stable, Channel::Stable),
        Channel::Nightly => (&endpoints.nightly, Channel::Nightly),
    };
    let body = match get(url.clone()).await {
        Ok(body) => body,
        Err(FetchError::Unavailable) => return Ok(None),
        Err(FetchError::Failed(reason)) => return Err(UpdateError::Fetch(reason)),
    };
    let text = std::str::from_utf8(&body)
        .map_err(|_| UpdateError::Parse("the release metadata is not text".into()))?;
    match channel {
        Channel::Stable => {
            let version = text.trim().parse::<Stable>().map_err(UpdateError::Parse)?;
            Ok(Some(Latest {
                version: version.to_string(),
                date: None,
            }))
        }
        Channel::Nightly => {
            let manifest: Manifest = toml::from_str(text)
                .map_err(|error| UpdateError::Parse(format!("nightly manifest: {error}")))?;
            let version = manifest.release.version;
            if !valid_nightly(&version) {
                return Err(UpdateError::Parse(format!(
                    "invalid nightly version '{}'",
                    printable(&version)
                )));
            }
            let date = manifest
                .release
                .date
                .map(|date| date.parse::<Timestamp>().map_err(UpdateError::Parse))
                .transpose()?;
            Ok(Some(Latest { version, date }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(text: &str) -> InstallRecord {
        InstallRecord::parse(text).unwrap()
    }

    async fn lookup(
        record: &InstallRecord,
        reply: Result<&'static str, FetchError>,
    ) -> Result<Option<Latest>, UpdateError> {
        latest_with(record, &Endpoints::default(), |_| async move {
            reply.map(|text| text.as_bytes().to_vec())
        })
        .await
    }

    #[tokio::test]
    async fn stable_channel_reads_the_one_line_version() {
        let installed = record("release=0.0.1\nmode=user\n");
        let latest = lookup(&installed, Ok("0.0.2\n")).await.unwrap().unwrap();
        assert!(latest.is_newer_than(&installed));
        let same = lookup(&installed, Ok("0.0.1")).await.unwrap().unwrap();
        assert!(!same.is_newer_than(&installed));
        let older = lookup(&record("release=0.1.0\nmode=user\n"), Ok("0.0.9"))
            .await
            .unwrap()
            .unwrap();
        assert!(!older.is_newer_than(&record("release=0.1.0\nmode=user\n")));
    }

    #[tokio::test]
    async fn stable_channel_rejects_a_nightly_or_garbage_answer() {
        let installed = record("release=0.0.1\nmode=user\n");
        for reply in ["0.0.2-nightly.20261220.1", "<html>", "", "0.0.2 0.0.3"] {
            assert!(matches!(
                lookup(&installed, Ok(reply)).await,
                Err(UpdateError::Parse(_))
            ));
        }
    }

    const NIGHTLY: &str = "[release]\nversion = \"0.0.1-nightly.20261220.3\"\n\
        date = \"2026-12-20T00:12:34Z\"\n[components]\nknave = \"x\"\n";

    #[tokio::test]
    async fn nightly_channel_needs_a_different_and_later_build() {
        let old = record(
            "release=0.0.1-nightly.20261219.1\nchannel=nightly\ndate=2026-12-19T19:45:24Z\nmode=user\n",
        );
        let latest = lookup(&old, Ok(NIGHTLY)).await.unwrap().unwrap();
        assert_eq!(latest.version, "0.0.1-nightly.20261220.3");
        assert!(latest.is_newer_than(&old));
        let current = record(
            "release=0.0.1-nightly.20261220.3\nchannel=nightly\ndate=2026-12-20T00:12:34Z\nmode=user\n",
        );
        assert!(!latest.is_newer_than(&current));
        let ahead = record(
            "release=0.0.1-nightly.20261221.1\nchannel=nightly\ndate=2026-12-21T00:00:00Z\nmode=user\n",
        );
        assert!(!latest.is_newer_than(&ahead));
    }

    #[tokio::test]
    async fn an_unpublished_channel_is_quietly_nothing() {
        let nightly = record("release=0.0.1-nightly.1\nchannel=nightly\nmode=user\n");
        assert_eq!(
            lookup(&nightly, Err(FetchError::Unavailable))
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn bad_nightly_manifests_are_errors() {
        let nightly = record("release=0.0.1-nightly.1\nchannel=nightly\nmode=user\n");
        for reply in [
            "not toml [",
            "[release]\ndate = \"2026-12-20T00:12:34Z\"\n",
            "[release]\nversion = \"bad version\"\n",
            "[release]\nversion = \"1.0.0-nightly.1\"\ndate = \"yesterday\"\n",
        ] {
            assert!(
                matches!(
                    lookup(&nightly, Ok(reply)).await,
                    Err(UpdateError::Parse(_))
                ),
                "{reply}"
            );
        }
    }

    #[tokio::test]
    async fn network_failures_are_errors() {
        let installed = record("release=0.0.1\nmode=user\n");
        assert!(matches!(
            lookup(&installed, Err(FetchError::Failed("offline".into()))).await,
            Err(UpdateError::Fetch(_))
        ));
    }

    #[test]
    fn endpoints_follow_the_site_override() {
        let endpoints = Endpoints::with_site("file:///srv/site/");
        assert_eq!(endpoints.stable, "file:///srv/site/releases/stable");
        assert_eq!(endpoints.installer, "file:///srv/site/install.sh");
        assert_eq!(endpoints.nightly, DEFAULT_NIGHTLY);
    }
}
