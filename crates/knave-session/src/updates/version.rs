//! Release identity and ordering for both channels.
use std::{fmt, str::FromStr};

/// A stable release, `MAJOR.MINOR.PATCH`.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Stable(u32, u32, u32);

impl FromStr for Stable {
    type Err = String;
    fn from_str(text: &str) -> Result<Self, String> {
        let invalid = || format!("invalid stable version '{}'", printable(text));
        let mut parts = text.split('.');
        let mut next = || -> Result<u32, String> {
            let part = parts.next().ok_or_else(invalid)?;
            if part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid());
            }
            part.parse().map_err(|_| invalid())
        };
        let version = Self(next()?, next()?, next()?);
        if parts.next().is_some() {
            return Err(invalid());
        }
        Ok(version)
    }
}

impl fmt::Display for Stable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// A nightly version such as `0.0.1-nightly.20261220.3`. Only equality and the
/// release date matter for nightlies, so the text is validated, not ordered:
/// it ends up in notifications and logs.
pub fn valid_nightly(version: &str) -> bool {
    (1..=64).contains(&version.len())
        && version.as_bytes()[0].is_ascii_digit()
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'))
}

/// UTC RFC 3339 with a `Z` suffix, the only form the release tooling writes.
/// That form orders chronologically as a string.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Timestamp(String);

impl FromStr for Timestamp {
    type Err = String;
    fn from_str(text: &str) -> Result<Self, String> {
        let b = text.as_bytes();
        let digits = |range: std::ops::Range<usize>| -> Option<u32> {
            let part = text.get(range)?;
            part.bytes()
                .all(|c| c.is_ascii_digit())
                .then(|| part.parse().ok())?
        };
        let shape = b.len() == 20
            && [
                (4, b'-'),
                (7, b'-'),
                (10, b'T'),
                (13, b':'),
                (16, b':'),
                (19, b'Z'),
            ]
            .iter()
            .all(|&(at, c)| b[at] == c);
        let in_range = shape
            && digits(0..4).is_some()
            && digits(5..7).is_some_and(|v| (1..=12).contains(&v))
            && digits(8..10).is_some_and(|v| (1..=31).contains(&v))
            && digits(11..13).is_some_and(|v| v < 24)
            && digits(14..16).is_some_and(|v| v < 60)
            && digits(17..19).is_some_and(|v| v <= 60);
        if in_range {
            Ok(Self(text.to_owned()))
        } else {
            Err(format!("invalid release date '{}'", printable(text)))
        }
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Untrusted text for messages: bounded, control characters replaced.
pub fn printable(text: &str) -> String {
    text.chars()
        .take(64)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// Stable channel: only a strictly newer semantic version is an update.
pub fn stable_is_newer(installed: Stable, latest: Stable) -> bool {
    latest > installed
}

/// Nightly channel: a different build that is also built later. A missing
/// installed date (an older installer) cannot be compared, so any different
/// build counts; a manifest without a date counts as oldest.
pub fn nightly_is_newer(
    installed: &str,
    installed_date: Option<&Timestamp>,
    latest: &str,
    latest_date: Option<&Timestamp>,
) -> bool {
    if latest == installed {
        return false;
    }
    match (installed_date, latest_date) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(installed), Some(latest)) => latest > installed,
    }
}

/// A version is announced once; a later version is announced again.
pub fn should_announce(last_announced: Option<&str>, candidate: &str) -> bool {
    last_announced != Some(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stable(text: &str) -> Stable {
        text.parse().unwrap()
    }
    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn stable_versions_compare_numerically_not_textually() {
        assert!(stable_is_newer(stable("0.0.1"), stable("0.0.2")));
        assert!(stable_is_newer(stable("0.9.9"), stable("0.10.0")));
        assert!(stable_is_newer(stable("0.0.9"), stable("0.0.10")));
        assert!(stable_is_newer(stable("1.0.0"), stable("2.0.0")));
        assert!(!stable_is_newer(stable("0.0.2"), stable("0.0.2")));
        assert!(!stable_is_newer(stable("0.1.0"), stable("0.0.9")));
    }

    #[test]
    fn stable_parsing_is_strict() {
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "v1.2.3",
            "1.2.3-nightly.1",
            " 1.2.3",
            "1..3",
            "-1.2.3",
            "1.2.3\n",
            "99999999999.0.0",
        ] {
            assert!(bad.parse::<Stable>().is_err(), "{bad:?}");
        }
        assert_eq!(stable("10.20.30").to_string(), "10.20.30");
    }

    #[test]
    fn nightly_needs_a_different_and_later_build() {
        let old = at("2026-12-19T19:45:24Z");
        let new = at("2026-12-20T00:12:34Z");
        let v1 = "0.0.1-nightly.20261219.1";
        let v2 = "0.0.1-nightly.20261220.1";
        assert!(nightly_is_newer(v1, Some(&old), v2, Some(&new)));
        // The same build is never an update, whatever its date says.
        assert!(!nightly_is_newer(v1, Some(&old), v1, Some(&new)));
        // A different build that is not later (a rollback) is not an update.
        assert!(!nightly_is_newer(v2, Some(&new), v1, Some(&old)));
        assert!(!nightly_is_newer(v1, Some(&old), v2, Some(&old)));
        // Old installs without a date accept any different dated build.
        assert!(nightly_is_newer(v1, None, v2, Some(&new)));
        assert!(!nightly_is_newer(v1, None, v2, None));
        assert!(!nightly_is_newer(v1, Some(&old), v2, None));
    }

    #[test]
    fn timestamps_validate_shape_and_order_chronologically() {
        assert!("2026-12-19T19:45:24Z".parse::<Timestamp>().is_ok());
        for bad in [
            "",
            "2026-12-19",
            "2026-12-19T19:45:24",
            "2026-12-19T19:45:24+00:00",
            "2026-13-19T19:45:24Z",
            "2026-12-32T19:45:24Z",
            "2026-12-19T24:45:24Z",
            "2026-12-19 19:45:24Z",
            "2026-12-19T19:45:24Zjunk",
            "20261219T194524Z",
        ] {
            assert!(bad.parse::<Timestamp>().is_err(), "{bad:?}");
        }
        assert!(at("2026-12-19T23:59:59Z") < at("2026-12-20T00:00:00Z"));
        assert!(at("2026-01-01T00:00:00Z") < at("2027-01-01T00:00:00Z"));
    }

    #[test]
    fn nightly_text_is_bounded_and_plain() {
        assert!(valid_nightly("0.0.1-nightly.20261220.3"));
        for bad in ["", "-x", "1.0 .0", "1.0.0\n", "1.0.0;rm", &"1".repeat(65)] {
            assert!(!valid_nightly(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_version_is_announced_once() {
        assert!(should_announce(None, "0.0.2"));
        assert!(!should_announce(Some("0.0.2"), "0.0.2"));
        assert!(should_announce(Some("0.0.2"), "0.0.3"));
    }
}
