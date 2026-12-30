//! The words for a runtime release Batonly does not support yet (A0b,
//! #68): the same on macOS, Windows and Linux, with the version found and
//! the version that works. The app's screens have the same words in
//! `apps/desktop/src/lib/versionWords.ts`.

use crate::runtime::openclaw::{MAX_REVIEWED_VERSION, MIN_REVIEWED_VERSION, refused_version};

/// What is wrong with a runtime version, as the app's `version_problem`
/// field and the terminal words name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionProblem {
    /// An OpenClaw newer than the one Batonly works with.
    OpenclawTooNew,
    /// An OpenClaw older than the one Batonly works with.
    OpenclawTooOld,
    /// An OpenClaw whose version can't be read.
    OpenclawUnreadable,
    /// A Hermes other than the reviewed commit.
    HermesUnsupported,
    /// A Hermes whose version or commit can't be read.
    HermesUnreadable,
}

impl VersionProblem {
    /// Its value in the app's `version_problem` field.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenclawTooNew => "openclaw_too_new",
            Self::OpenclawTooOld => "openclaw_too_old",
            Self::OpenclawUnreadable => "openclaw_unreadable",
            Self::HermesUnsupported => "hermes_unsupported",
            Self::HermesUnreadable => "hermes_unreadable",
        }
    }
}

/// Where an OpenClaw version stands against the reviewed releases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenclawStanding {
    /// A reviewed release: the one (or one of the ones) that works.
    Supported,
    /// A release newer than the reviewed one (or an unreviewed pre-release
    /// of it), or one from `FIRST_REFUSED_VERSION` on.
    TooNew,
    /// A release older than the reviewed one.
    TooOld,
    /// No version, or one that can't be read as a release number.
    Unreadable,
}

/// The version of OpenClaw that works, as the words name it. If several
/// are ever reviewed, this writes them out with "or".
#[must_use]
pub fn openclaw_supported() -> String {
    let (y, m, p) = MAX_REVIEWED_VERSION;
    let (y0, m0, p0) = MIN_REVIEWED_VERSION;
    if MIN_REVIEWED_VERSION == MAX_REVIEWED_VERSION {
        format!("{y}.{m}.{p}")
    } else {
        format!("{y0}.{m0}.{p0} or {y}.{m}.{p}")
    }
}

/// The Hermes commit that works, as the words name it (the short hash).
#[must_use]
pub fn hermes_supported() -> &'static str {
    let commit = crate::runtime::hermes::version::REVIEWED_COMMIT;
    &commit[..commit.len().min(12)]
}

/// A version as shown in the words: its trimmed text when it is plain
/// text (the same shapes the app and `connector doctor` allow), else
/// `"unknown"`.
#[must_use]
pub fn shown_version(version: Option<&str>) -> Option<String> {
    let raw = version?.trim();
    if raw.is_empty() || raw == "unknown" {
        return None;
    }
    let mut out = String::new();
    let mut gap = false;
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() || "._+-".contains(c) {
            if gap && !out.is_empty() {
                out.push('-');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
        if out.len() >= 64 {
            break;
        }
    }
    out.truncate(64);
    while out.ends_with('-') {
        out.pop();
    }
    (!out.is_empty()).then_some(out)
}

/// Whether `raw` is exactly `year.month.patch` and nothing else.
fn exact_release(raw: &str) -> Option<(u32, u32, u32)> {
    let mut it = raw.split('.');
    let mut part = || {
        it.next()
            .filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|p| p.parse::<u32>().ok())
    };
    let v = (part()?, part()?, part()?);
    it.next().is_none().then_some(v)
}

/// Where an OpenClaw version stands. Callers only use this when Batonly
/// does not serve the version (except the doctor's pass check).
#[must_use]
pub fn openclaw_standing(version: Option<&str>) -> OpenclawStanding {
    let Some(raw) = shown_version(version) else {
        return OpenclawStanding::Unreadable;
    };
    if refused_version(&raw).is_some() {
        return OpenclawStanding::TooNew;
    }
    let core = raw.split(['-', '+', ' ']).next().unwrap_or_default();
    let Some(number) = exact_release(core) else {
        return OpenclawStanding::Unreadable;
    };
    if number < MIN_REVIEWED_VERSION {
        OpenclawStanding::TooOld
    } else if number > MAX_REVIEWED_VERSION {
        OpenclawStanding::TooNew
    } else if exact_release(&raw).is_some() {
        OpenclawStanding::Supported
    } else {
        // A pre-release or suffixed form of a reviewed release is not one.
        OpenclawStanding::TooNew
    }
}

/// Whether a Hermes version text is readable (the app's `version` field).
#[must_use]
pub fn hermes_version_readable(version: Option<&str>) -> bool {
    shown_version(version).is_some()
}

/// The terminal words for an OpenClaw version Batonly does not support.
/// `standing` must not be `Supported`.
#[must_use]
pub fn terminal_openclaw(standing: OpenclawStanding, version: Option<&str>) -> String {
    let found = shown_version(version).unwrap_or_else(|| "unknown".to_owned());
    let supported = openclaw_supported();
    match standing {
        OpenclawStanding::TooNew => format!(
            "Can't share OpenClaw {found} yet. Batonly works with OpenClaw {supported}. Nothing was changed. You can still use a friend's agent in the Batonly app."
        ),
        OpenclawStanding::TooOld => format!(
            "OpenClaw {found} is too old to share. Batonly works with OpenClaw {supported}. To install it: npm install -g openclaw@{supported}  Then run this command again."
        ),
        OpenclawStanding::Unreadable => format!(
            "Can't tell which version of OpenClaw this is. Batonly works with OpenClaw {supported}. To see yours: openclaw --version"
        ),
        OpenclawStanding::Supported => {
            format!("Batonly works with OpenClaw {supported}.")
        }
    }
}

/// The terminal words for a Hermes other than the reviewed commit, or
/// whose version can't be read.
#[must_use]
pub fn terminal_hermes(version: Option<&str>) -> String {
    let supported = hermes_supported();
    match shown_version(version) {
        Some(found) => format!(
            "Can't share Hermes {found} yet. Batonly works with Hermes at commit {supported}. Nothing was changed. You can still use a friend's agent in the Batonly app."
        ),
        None => format!(
            "Can't tell which version of Hermes this is. Batonly works with Hermes at commit {supported}. Nothing was changed. You can still use a friend's agent in the Batonly app."
        ),
    }
}

/// A refusal reason with its code (and parameters) in front, then the
/// terminal words.
#[must_use]
pub fn with_prefix(prefix: &str, words: &str) -> String {
    format!("{prefix}: {words}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openclaw_standing_classifies_releases_around_the_reviewed_one() {
        assert_eq!(
            openclaw_standing(Some("2026.11.3")),
            OpenclawStanding::Supported
        );
        for v in [
            "2026.11.4",
            "2026.11.5",
            "2026.11.13",
            "2026.12.24",
            "2027.1.0",
            "2026.11.3-beta.1",
            "2026.11.3+local",
        ] {
            assert_eq!(openclaw_standing(Some(v)), OpenclawStanding::TooNew, "{v}");
        }
        for v in ["2026.8.1", "2026.10.20", "2026.3.13"] {
            assert_eq!(openclaw_standing(Some(v)), OpenclawStanding::TooOld, "{v}");
        }
        for v in [None, Some(""), Some("unknown"), Some("2026.11"), Some("x")] {
            assert_eq!(openclaw_standing(v), OpenclawStanding::Unreadable, "{v:?}");
        }
    }

    #[test]
    fn the_terminal_words_are_dees() {
        let s = openclaw_supported();
        assert_eq!(
            terminal_openclaw(OpenclawStanding::TooNew, Some("2026.12.24")),
            format!(
                "Can't share OpenClaw 2026.12.24 yet. Batonly works with OpenClaw {s}. Nothing was changed. You can still use a friend's agent in the Batonly app."
            )
        );
        assert_eq!(
            terminal_openclaw(OpenclawStanding::TooOld, Some("2026.3.13")),
            format!(
                "OpenClaw 2026.3.13 is too old to share. Batonly works with OpenClaw {s}. To install it: npm install -g openclaw@{s}  Then run this command again."
            )
        );
        assert_eq!(
            terminal_openclaw(OpenclawStanding::Unreadable, None),
            format!(
                "Can't tell which version of OpenClaw this is. Batonly works with OpenClaw {s}. To see yours: openclaw --version"
            )
        );
        let h = hermes_supported();
        assert_eq!(
            terminal_hermes(Some("v1.1.2")),
            format!(
                "Can't share Hermes v1.1.2 yet. Batonly works with Hermes at commit {h}. Nothing was changed. You can still use a friend's agent in the Batonly app."
            )
        );
        assert_eq!(
            terminal_hermes(None),
            format!(
                "Can't tell which version of Hermes this is. Batonly works with Hermes at commit {h}. Nothing was changed. You can still use a friend's agent in the Batonly app."
            )
        );
        assert_eq!(
            terminal_openclaw(OpenclawStanding::Supported, Some("2026.11.3")),
            format!("Batonly works with OpenClaw {s}.")
        );
    }
}
