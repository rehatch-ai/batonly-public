//! Finding OpenClaw, Hermes, Claude Code and Codex on this computer (Phase 2B,
//! G2 #1171): what this computer can share, as codes and plain values.
//!
//! The programs are looked up and run the way the connector does it, and
//! nothing of B's is handed to them: `openclaw --version` gets a throwaway
//! home, state folder and config path, `hermes --version` a throwaway
//! Hermes home ([`version::read`]), and `claude --version`/`codex --version`
//! a throwaway home, config (`CLAUDE_CONFIG_DIR`/`CODEX_HOME`) and XDG
//! folders ([`crate::runtime::acp::find`]). Only the default OpenClaw
//! profile is looked at. B's `openclaw.json` is parsed for
//! [`locate_openclaw`] alone: no `$include` or `${VAR}` in it is followed,
//! and no text from it is in the result. Nothing here opens a connection.
//! "Default" is as OpenClaw resolves it from this process's environment:
//! `OPENCLAW_STATE_DIR` or `OPENCLAW_CONFIG_PATH`, when set there, move it,
//! as they would for the connector. An app opened from the desktop has
//! neither. Detection of Claude Code and Codex reads only each install and
//! its version, never its sign-in, settings, history or upstream; only the
//! shell installer's program paths under `~/.codex` are looked at.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use super::config::{ConnectorConfig, RuntimeConfig};
use super::setup::{Lookup, Overrides, locate_openclaw};
use crate::runtime::hermes::version;
use crate::runtime::openclaw::{
    CliControl, MIN_VERSION, OpenClawControl as _, refused_version, unreviewed_version,
};
#[cfg(not(target_os = "macos"))]
use crate::runtime::resolve_program;
use crate::version_words::{
    OpenclawStanding, VersionProblem, hermes_version_readable, openclaw_standing,
};

/// Longest `openclaw --version` may take (as the connector's own calls).
/// `hermes --version` and git have [`version`]'s limit.
const OPENCLAW_WAIT: Duration = Duration::from_secs(60);

/// The most characters of a version in the result.
const MAX_VERSION_CHARS: usize = 64;

/// What this computer has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Detected {
    /// `None`: neither an `openclaw` program nor a config.
    pub openclaw: Option<OpenClaw>,
    /// `None`: no `hermes` program. Else the one to offer: the first of
    /// [`Self::hermes_found`] that can be shared, or the first found.
    pub hermes: Option<Hermes>,
    /// Every Hermes found (#1342), in the order looked at: the one
    /// `connector.toml` names, then `hermes` on `PATH`, then the usual
    /// places ([`usual_hermes_dirs`]). At most [`MAX_HERMES_RUNS`].
    pub hermes_found: Vec<HermesFound>,
    /// `None`: no Claude Code program. Else the one to offer: the first of
    /// [`Self::claude_found`] that can be shared, or the first found.
    pub claude: Option<ClaudeCode>,
    /// Every Claude Code install found, in the order looked at: `claude`
    /// on `PATH`, then the usual places ([`usual_claude_dirs`]). At most
    /// [`crate::runtime::acp::find::MAX_INSTALLS`].
    pub claude_found: Vec<ClaudeCodeFound>,
    /// `None`: no Codex program. Else the one to offer: the first of
    /// [`Self::codex_found`] that can be shared, or the first found.
    pub codex: Option<Codex>,
    /// Every Codex install found, in the order looked at: `codex` on
    /// `PATH`, then the usual places ([`usual_codex_dirs`]). At most
    /// [`crate::runtime::acp::find::MAX_INSTALLS`].
    pub codex_found: Vec<CodexFound>,
}

/// One Hermes found (#1342).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HermesFound {
    /// Its folder, for the person's own screen (never logged for a Hermes
    /// found or accepted; a refusal logs the finding's path, #1383).
    pub folder: String,
    /// The program itself, kept by the app's Rust side so the person can
    /// pick a row by its place in the list: never sent to the web view.
    #[serde(skip)]
    pub program: PathBuf,
    /// What was found about it, as [`Hermes`].
    #[serde(flatten)]
    pub hermes: Hermes,
}

/// The most Hermes programs the search runs (#1342).
pub const MAX_HERMES_RUNS: usize = 5;

/// How long all of the search's Hermes runs may take together (#1342):
/// one not reached in it is [`Verdict::NotChecked`].
pub const HERMES_SEARCH_BUDGET: Duration = Duration::from_secs(90);

/// OpenClaw's default profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpenClaw {
    /// Its `openclaw.json`.
    pub config: ConfigState,
    /// Whether the `openclaw` the connector would run was found.
    pub program: bool,
    /// The CLI's version, when it gave one.
    pub version: Option<String>,
    /// Whether the connector serves that version.
    pub verdict: Verdict,
    /// Why the program found can't be used (#1351, macOS), when it can't
    /// and the verdict does not say it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<OpenclawProblem>,
    /// The program found (macOS: what setup writes as `openclaw_bin`).
    /// Kept by the app's Rust side; never sent to the web view.
    #[serde(skip)]
    pub program_path: Option<PathBuf>,
    /// The Node it runs on, for an `env node` script (`node_bin`). Kept
    /// likewise.
    #[serde(skip)]
    pub node_path: Option<PathBuf>,
}

impl OpenClaw {
    /// Why this OpenClaw's version is not supported yet, when it is the
    /// version (not a missing program or a trust refusal) that stops it.
    #[must_use]
    pub fn version_problem(&self) -> Option<VersionProblem> {
        if self.problem.is_some() {
            return None;
        }
        match self.verdict {
            Verdict::NotSupported => match openclaw_standing(self.version.as_deref()) {
                OpenclawStanding::TooNew => Some(VersionProblem::OpenclawTooNew),
                OpenclawStanding::TooOld => Some(VersionProblem::OpenclawTooOld),
                OpenclawStanding::Unreadable => Some(VersionProblem::OpenclawUnreadable),
                OpenclawStanding::Supported => None,
            },
            Verdict::Unknown => Some(VersionProblem::OpenclawUnreadable),
            _ => None,
        }
    }
}

/// Why an OpenClaw found can't be used (#1351).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenclawProblem {
    /// Its settings are there, its program is not in the usual places.
    ProgramNotFound,
    /// It runs on Node.js, and no Node.js is in the usual places.
    NodeNotFound,
}

/// How long the search's OpenClaw runs may take together (#1351).
pub const OPENCLAW_SEARCH_BUDGET: Duration = Duration::from_secs(90);

/// B's `openclaw.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigState {
    /// Not there.
    Missing,
    /// There and readable.
    Found,
    /// There, and not readable as OpenClaw's JSON5.
    Unreadable,
}

/// Hermes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hermes {
    /// `hermes --version`'s first line, made plain.
    pub version: Option<String>,
    /// Whether the connector serves this install.
    pub verdict: Verdict,
}

impl Hermes {
    /// Why this Hermes's version is not supported yet, when it is the
    /// version (not a trust refusal) that stops it.
    #[must_use]
    pub fn version_problem(&self) -> Option<VersionProblem> {
        match self.verdict {
            Verdict::NotSupported | Verdict::Unknown => {
                Some(if hermes_version_readable(self.version.as_deref()) {
                    VersionProblem::HermesUnsupported
                } else {
                    VersionProblem::HermesUnreadable
                })
            }
            _ => None,
        }
    }
}

/// One Claude Code install found on this computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaudeCodeFound {
    /// Its folder, for the person's own screen (never logged).
    pub folder: String,
    /// The program itself, kept by the app's Rust side so the person can
    /// pick a row by its place in the list: never sent to the web view.
    #[serde(skip)]
    pub program: PathBuf,
    /// What was found about it, as [`ClaudeCode`].
    #[serde(flatten)]
    pub claude: ClaudeCode,
}

/// Claude Code, found and its version read; nothing about sign-in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaudeCode {
    /// The version read from `claude --version` (for example `2.1.358`).
    pub version: Option<String>,
    /// Whether the connector serves this install.
    pub verdict: Verdict,
}

/// One Codex install found on this computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodexFound {
    /// Its folder, for the person's own screen (never logged).
    pub folder: String,
    /// The program itself, kept by the app's Rust side so the person can
    /// pick a row by its place in the list: never sent to the web view.
    #[serde(skip)]
    pub program: PathBuf,
    /// What was found about it, as [`Codex`].
    #[serde(flatten)]
    pub codex: Codex,
}

/// Codex, found and its version read; nothing about sign-in, settings or
/// history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Codex {
    /// The version read from `codex --version` (for example `0.180.0`).
    pub version: Option<String>,
    /// Whether the connector serves this install.
    pub verdict: Verdict,
}

/// Whether the connector serves a version (OC-03, `connector doctor`'s
/// rules), in the words the share screens use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// A reviewed release.
    Reviewed,
    /// At or above the supported minimum, where releases are not reviewed
    /// one by one (Claude Code 2.1.358 and newer).
    Supported,
    /// Not reviewed, and served because `connector.toml` has
    /// `allow_unreviewed_runtime_version = true` for this runtime.
    UncheckedAllowed,
    /// Not served: not reviewed and not allowed, too old, or refused
    /// whatever the setting.
    NotSupported,
    /// No version, or one that can't be established.
    Unknown,
    /// Not run (#1342): anyone using this computer can change it, or what
    /// it loads.
    NotAllowedAnyone,
    /// Not run (#1342): another account, or a group with other members,
    /// can change it or what it loads.
    NotAllowedOtherAccount,
    /// Not run (#1342): who else can change it can't be told.
    NotAllowedCannotTell,
    /// Not run (#1342): the check did not finish in time (a new find, or a
    /// running setup once grey findings refuse). Its own words: it is not
    /// "can't tell", and it may pass on a computer that is less busy.
    NotAllowedUnfinished,
    /// Not run: the search's time ran out first ([`HERMES_SEARCH_BUDGET`]).
    NotChecked,
}

/// A version's standing before B's setting is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Release {
    Reviewed,
    /// Served only with the opt-in.
    Unreviewed,
    /// OpenClaw 2026.11.13 or later, or a Hermes that runs only with its
    /// own home (#1312): refused, opt-in or not.
    Refused,
    /// An OpenClaw too old for the connector.
    TooOld,
    Unknown,
    /// Not run: the trust check refused it (#1342).
    NotAllowed(crate::runtime::program_trust::Problem),
    NotChecked,
}

impl Release {
    fn verdict(self, allowed: bool) -> Verdict {
        match self {
            Self::Reviewed => Verdict::Reviewed,
            Self::Unreviewed if allowed => Verdict::UncheckedAllowed,
            Self::Unreviewed | Self::Refused | Self::TooOld => Verdict::NotSupported,
            Self::Unknown => Verdict::Unknown,
            Self::NotAllowed(p) => {
                use crate::runtime::program_trust::Problem;
                match p {
                    Problem::Anyone => Verdict::NotAllowedAnyone,
                    Problem::OtherAccount | Problem::Group => Verdict::NotAllowedOtherAccount,
                    Problem::CannotTell | Problem::Missing => Verdict::NotAllowedCannotTell,
                    Problem::Unfinished | Problem::TooLarge => Verdict::NotAllowedUnfinished,
                }
            }
            Self::NotChecked => Verdict::NotChecked,
        }
    }
}

/// Where to look. [`this_computer`] fills it for the running user.
#[derive(Debug)]
pub struct Probe<'a> {
    /// OpenClaw's own lookup.
    pub lookup: &'a Lookup<'a>,
    /// The `openclaw` program (a bare name is looked up on `PATH`).
    pub openclaw_bin: &'a Path,
    /// macOS (#1351): the usual folders to look for `openclaw` in too
    /// ([`super::openclaw_search::usual_openclaw_dirs`]), and for its Node
    /// ([`super::openclaw_search::usual_node_dirs`]).
    pub openclaw_dirs: &'a [PathBuf],
    /// Likewise, for Node.
    pub node_dirs: &'a [PathBuf],
    /// The `hermes` program, likewise (looked at after the one
    /// `connector.toml` names, before [`Self::hermes_dirs`]).
    pub hermes_bin: &'a Path,
    /// The usual folders to look for `hermes` in too ([`usual_hermes_dirs`]).
    pub hermes_dirs: &'a [PathBuf],
    /// How long all Hermes runs may take together ([`HERMES_SEARCH_BUDGET`]).
    pub hermes_budget: Duration,
    /// The Hermes commit that is reviewed ([`version::REVIEWED_COMMIT`]).
    pub hermes_commit: &'a str,
    /// Where the throwaway homes are made and removed.
    pub scratch: &'a Path,
    /// Longest `openclaw --version` may take.
    pub wait: Duration,
    /// The connector's `connector.toml`, read only for the opt-in to an
    /// unreviewed release. Absent or unreadable: no opt-in.
    pub connector_config: &'a Path,
}

/// [`detect`] for the running user, with the programs on `PATH`.
pub async fn this_computer(connector_config: &Path, scratch: &Path) -> Detected {
    this_computer_parts(connector_config, scratch, true, true, true).await
}

/// [`this_computer`] looking only for OpenClaw: `connector init
/// --runtime openclaw` does not search for or run Hermes or Claude Code.
pub async fn this_computer_openclaw(connector_config: &Path, scratch: &Path) -> Detected {
    this_computer_parts(connector_config, scratch, true, false, false).await
}

/// [`this_computer`] looking only for Hermes: `connector init --runtime
/// hermes` does not search for or run OpenClaw or Claude Code.
pub async fn this_computer_hermes(connector_config: &Path, scratch: &Path) -> Detected {
    this_computer_parts(connector_config, scratch, false, true, false).await
}

async fn this_computer_parts(
    connector_config: &Path,
    scratch: &Path,
    look_openclaw: bool,
    look_hermes: bool,
    look_claude: bool,
) -> Detected {
    let env = |k: &str| std::env::var_os(k);
    let cwd = std::env::current_dir().unwrap_or_default();
    let lookup = Lookup {
        env: &env,
        cwd: &cwd,
        os_homedir: std::env::home_dir(),
    };
    let dirs = usual_hermes_dirs(std::env::home_dir().as_deref());
    let (openclaw_dirs, node_dirs) = usual_openclaw_places(std::env::home_dir().as_deref());
    detect_part(
        &Probe {
            lookup: &lookup,
            openclaw_bin: Path::new("openclaw"),
            openclaw_dirs: &openclaw_dirs,
            node_dirs: &node_dirs,
            hermes_bin: Path::new("hermes"),
            hermes_dirs: &dirs,
            hermes_budget: HERMES_SEARCH_BUDGET,
            hermes_commit: version::REVIEWED_COMMIT,
            scratch,
            wait: OPENCLAW_WAIT,
            connector_config,
        },
        look_openclaw,
        look_hermes,
        look_claude,
    )
    .await
}

/// What this computer can share.
pub async fn detect(probe: &Probe<'_>) -> Detected {
    detect_part(probe, true, true, true).await
}

async fn detect_part(
    probe: &Probe<'_>,
    look_openclaw: bool,
    look_hermes: bool,
    look_claude: bool,
) -> Detected {
    // The lookup is not `Sync`: everything from it is read before a wait.
    let config = openclaw_config(probe.lookup);
    let allowed = opt_ins(probe.connector_config);
    let openclaw = if look_openclaw {
        #[cfg(target_os = "macos")]
        {
            openclaw_searched(probe, config, allowed.openclaw).await
        }
        #[cfg(not(target_os = "macos"))]
        {
            openclaw(probe.openclaw_bin, config, probe.scratch, probe.wait)
                .await
                .map(|(found, release)| OpenClaw {
                    verdict: release.verdict(allowed.openclaw),
                    ..found
                })
        }
    } else {
        None
    };
    let mut hermes_found = Vec::new();
    if look_hermes {
        let configured = configured_hermes(probe.connector_config);
        let places = crate::runtime::program_trust::search(
            "hermes",
            configured.as_deref(),
            std::env::var_os("PATH").as_deref(),
            probe.hermes_bin,
            probe.hermes_dirs,
            MAX_HERMES_RUNS,
        );
        let started = std::time::Instant::now();
        for program in places {
            let left = probe.hermes_budget.saturating_sub(started.elapsed());
            let (version, release) = if left < Duration::from_secs(1) {
                (None, Release::NotChecked)
            } else {
                hermes(&program, probe.hermes_commit, probe.scratch, left).await
            };
            let folder = program
                .parent()
                .map(|d| {
                    crate::runtime::hermes::profile::without_verbatim(d)
                        .display()
                        .to_string()
                })
                .unwrap_or_default();
            hermes_found.push(HermesFound {
                folder,
                program: program.clone(),
                hermes: Hermes {
                    version,
                    verdict: release.verdict(allowed.hermes),
                },
            });
        }
    }
    let hermes = hermes_found
        .iter()
        .find(|f| {
            matches!(
                f.hermes.verdict,
                Verdict::Reviewed | Verdict::UncheckedAllowed
            )
        })
        .or_else(|| hermes_found.first())
        .map(|f| f.hermes.clone());
    let claude_found = if look_claude {
        detect_claude(probe).await
    } else {
        Vec::new()
    };
    let claude = claude_found
        .iter()
        .find(|f| matches!(f.claude.verdict, Verdict::Supported))
        .or_else(|| claude_found.first())
        .map(|f| f.claude.clone());
    let codex_found = if look_claude {
        detect_codex(probe).await
    } else {
        Vec::new()
    };
    let codex = codex_found
        .iter()
        .find(|f| matches!(f.codex.verdict, Verdict::Supported))
        .or_else(|| codex_found.first())
        .map(|f| f.codex.clone());
    Detected {
        openclaw,
        hermes,
        hermes_found,
        claude,
        claude_found,
        codex,
        codex_found,
    }
}

/// Every Claude Code install found: only its program and version, never
/// its sign-in, settings or upstream.
async fn detect_claude(probe: &Probe<'_>) -> Vec<ClaudeCodeFound> {
    use crate::runtime::acp::find as claude_find;
    let home = home_of(probe.lookup);
    let dirs = claude_find::usual_dirs(home.as_deref());
    let path_env = (probe.lookup.env)("PATH");
    let scratch = probe.scratch.to_path_buf();
    let budget = claude_find::SEARCH_BUDGET;
    let wait = probe.wait;
    let found = tokio::task::spawn_blocking(move || {
        claude_find::find(path_env.as_deref(), &dirs, &scratch, budget, wait)
    })
    .await
    .unwrap_or_default();
    found
        .into_iter()
        .map(|f| ClaudeCodeFound {
            folder: f.folder,
            program: f.program,
            claude: ClaudeCode {
                version: f.version,
                verdict: match f.verdict {
                    claude_find::Verdict::Supported => Verdict::Supported,
                    claude_find::Verdict::TooOld => Verdict::NotSupported,
                    claude_find::Verdict::Unknown => Verdict::Unknown,
                    claude_find::Verdict::NotChecked => Verdict::NotChecked,
                },
            },
        })
        .collect()
}

/// Every Codex install found: only its program and version, never its
/// sign-in, settings, history or upstream.
async fn detect_codex(probe: &Probe<'_>) -> Vec<CodexFound> {
    use crate::runtime::acp::find as codex_find;
    let home = home_of(probe.lookup);
    let dirs = codex_find::usual_codex_dirs(home.as_deref());
    let path_env = (probe.lookup.env)("PATH");
    let scratch = probe.scratch.to_path_buf();
    let budget = codex_find::SEARCH_BUDGET;
    let wait = probe.wait;
    let found = tokio::task::spawn_blocking(move || {
        codex_find::find_codex(path_env.as_deref(), &dirs, &scratch, budget, wait)
    })
    .await
    .unwrap_or_default();
    found
        .into_iter()
        .map(|f| CodexFound {
            folder: f.folder,
            program: f.program,
            codex: Codex {
                version: f.version,
                verdict: match f.verdict {
                    codex_find::Verdict::Supported => Verdict::Supported,
                    codex_find::Verdict::TooOld => Verdict::NotSupported,
                    codex_find::Verdict::Unknown => Verdict::Unknown,
                    codex_find::Verdict::NotChecked => Verdict::NotChecked,
                },
            },
        })
        .collect()
}

/// The home folder this detection looks under, from the lookup's own
/// environment (so tests give their own), else the running user's.
fn home_of(lookup: &Lookup<'_>) -> Option<PathBuf> {
    (lookup.env)("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| lookup.os_homedir.as_deref().map(PathBuf::from))
}

/// The usual folders of OpenClaw and of its Node (#1351): macOS only, none
/// elsewhere (there the program is looked for on `PATH`, as before).
#[must_use]
pub fn usual_openclaw_places(home: Option<&Path>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    #[cfg(target_os = "macos")]
    {
        (
            super::openclaw_search::usual_openclaw_dirs(home),
            super::openclaw_search::usual_node_dirs(home),
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = home;
        (Vec::new(), Vec::new())
    }
}

/// OpenClaw on macOS (#1351): every `openclaw` found (`PATH`, then the
/// usual places), each judged as a new find on a blocking thread
/// ([`super::openclaw_search::judge`]: checked before anything of it runs;
/// for an `env node` script with the first Node.js that passes), and only
/// one that passes is run, as the connector would start it. The first one
/// the connector serves is offered, else the first found; settings with no
/// program found say so ([`OpenclawProblem::ProgramNotFound`]).
#[cfg(target_os = "macos")]
async fn openclaw_searched(
    probe: &Probe<'_>,
    config: ConfigState,
    allowed: bool,
) -> Option<OpenClaw> {
    use super::openclaw_search::{Issue, MAX_OPENCLAW_PROGRAMS, judge};
    // The `PATH` this process has (the lookup's, so a test gives its own).
    let path_env = (probe.lookup.env)("PATH");
    let places = crate::runtime::program_trust::search(
        "openclaw",
        None,
        path_env.as_deref(),
        probe.openclaw_bin,
        probe.openclaw_dirs,
        MAX_OPENCLAW_PROGRAMS,
    );
    let blank = OpenClaw {
        config,
        program: false,
        version: None,
        verdict: Verdict::Unknown,
        problem: None,
        program_path: None,
        node_path: None,
    };
    if places.is_empty() {
        return (config != ConfigState::Missing).then_some(OpenClaw {
            problem: Some(OpenclawProblem::ProgramNotFound),
            ..blank
        });
    }
    let deadline = std::time::Instant::now() + OPENCLAW_SEARCH_BUDGET;
    let mut first: Option<OpenClaw> = None;
    for program in places {
        // The check reads folders (up to its walk's time): not on this task.
        let (p, path, dirs, scratch) = (
            program.clone(),
            path_env.clone(),
            probe.node_dirs.to_vec(),
            probe.scratch.to_path_buf(),
        );
        let Ok(j) = tokio::task::spawn_blocking(move || {
            judge(&p, path.as_deref(), &dirs, &scratch, deadline)
        })
        .await
        else {
            continue;
        };
        let mut found = OpenClaw {
            program: true,
            program_path: Some(j.program.clone()),
            node_path: j.node.clone(),
            ..blank.clone()
        };
        match j.issue {
            Some(Issue::NodeNotFound) => found.problem = Some(OpenclawProblem::NodeNotFound),
            Some(Issue::NotAllowed(p)) => found.verdict = Release::NotAllowed(p).verdict(false),
            None => {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                let version = if left < Duration::from_secs(1) {
                    None
                } else {
                    openclaw_version_as(
                        &program,
                        j.node.as_deref(),
                        probe.scratch,
                        probe.wait.min(left),
                    )
                    .await
                };
                let release = version.as_deref().map_or(
                    if left < Duration::from_secs(1) {
                        Release::NotChecked
                    } else {
                        Release::Unknown
                    },
                    openclaw_release,
                );
                found.verdict = release.verdict(allowed);
                found.version = version.as_deref().and_then(plain);
                if matches!(found.verdict, Verdict::Reviewed | Verdict::UncheckedAllowed) {
                    return Some(found);
                }
            }
        }
        first.get_or_insert(found);
    }
    first
}

/// `openclaw --version` as the connector would start it (#1351): with
/// `node`, `<node> <program>` with that Node.js's folder first on `PATH`
/// (an app opened from Finder has none); else the program itself.
#[cfg(target_os = "macos")]
async fn openclaw_version_as(
    program: &Path,
    node: Option<&Path>,
    scratch: &Path,
    wait: Duration,
) -> Option<String> {
    let Some(node) = node else {
        return openclaw_version(program, scratch, wait).await;
    };
    let mut extra = Vec::new();
    if let Some(dir) = node.parent().and_then(Path::to_str) {
        let rest = std::env::var("PATH").unwrap_or_default();
        extra.push(("PATH".to_owned(), format!("{dir}:{rest}")));
    }
    openclaw_version_with(node, Some(program), extra, scratch, wait).await
}

/// The usual folders a person's Hermes is in (#1342), besides `PATH`:
/// on macOS and Linux `~/.local/bin` (Hermes's own installer links there),
/// Homebrew's `/opt/homebrew/bin` and `/usr/local/bin`; on Windows
/// `~\.local\bin`, and `%LOCALAPPDATA%\hermes` and its `bin`, where a
/// person's own Hermes was found (#1312, #1346; the exact layout there is
/// to be confirmed on a PC). An app opened from Finder has none of them on
/// its `PATH`.
#[must_use]
pub fn usual_hermes_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    usual_hermes_dirs_in(
        home,
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .as_deref(),
        cfg!(windows),
    )
}

/// The usual folders a person's Claude Code is in, besides `PATH`: the
/// official installer's `~/.local/bin`, the older local npm install's
/// `~/.claude/local`, npm's `~/.npm-global/bin`, and Homebrew's prefixes
/// (`/opt/homebrew/bin`, `/usr/local/bin`). See
/// [`crate::runtime::acp::find::usual_dirs`].
#[must_use]
pub fn usual_claude_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    crate::runtime::acp::find::usual_dirs(home)
}

/// The usual folders a person's Codex is in, besides `PATH`: the shell
/// installer's `~/.codex/bin` and `~/.codex/packages/standalone/current`
/// program folders, `~/.local/bin`, npm's `~/.npm-global/bin`, and
/// Homebrew's prefixes (`/opt/homebrew/bin`, `/usr/local/bin`). See
/// [`crate::runtime::acp::find::usual_codex_dirs`].
#[must_use]
pub fn usual_codex_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    crate::runtime::acp::find::usual_codex_dirs(home)
}

/// [`usual_hermes_dirs`] with the places given (tests ask for either
/// system).
#[must_use]
pub fn usual_hermes_dirs_in(
    home: Option<&Path>,
    local_app_data: Option<&Path>,
    windows: bool,
) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = home
        .map(|h| h.join(".local").join("bin"))
        .into_iter()
        .collect();
    if windows {
        if let Some(l) = local_app_data.filter(|l| l.is_absolute()) {
            out.push(l.join("hermes"));
            out.push(l.join("hermes").join("bin"));
        }
    } else {
        out.push(PathBuf::from("/opt/homebrew/bin"));
        out.push(PathBuf::from("/usr/local/bin"));
    }
    out
}

/// The file beside `connector.toml` in which every Hermes start records
/// the program it resolved (#1342): one absolute path and a line break.
/// What the app's line is about when no program is saved, since the
/// sharing part finds `hermes` on its OWN `PATH` (launchd's, the sign-in
/// task's), which may not be the app's.
pub const LAST_HERMES_PROGRAM: &str = "hermes-last-program";

/// A start records the Hermes program it resolved (best effort: the app
/// only reads it to say which program a start uses).
#[cfg(any(unix, windows))]
pub(crate) fn remember_started_program(connector_dir: &Path, bin: &Path) {
    let Some(text) = bin.to_str().filter(|t| !t.chars().any(char::is_control)) else {
        return;
    };
    let _ = crate::runtime::hermes::profile::write_private(
        &connector_dir.join(LAST_HERMES_PROGRAM),
        &format!("{text}\n"),
    );
}

/// The program the last start recorded: a small regular file (not a link)
/// of one absolute path and a line break; anything else is not read.
fn started_program(connector_config: &Path) -> Option<PathBuf> {
    let f = connector_config.parent()?.join(LAST_HERMES_PROGRAM);
    let meta = std::fs::symlink_metadata(&f).ok()?;
    if !meta.is_file() || meta.len() > 4096 {
        return None;
    }
    let text = std::fs::read_to_string(&f).ok()?;
    let line = text.strip_suffix('\n')?;
    if line.is_empty() || line.chars().any(char::is_control) {
        return None;
    }
    let p = PathBuf::from(line);
    p.is_absolute().then_some(p)
}

/// The Hermes program a start of the setup uses (#1342).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InUse {
    /// The program.
    pub program: PathBuf,
    /// The person chose it (`hermes_bin`); else the sharing part finds it.
    pub chosen: bool,
}

/// The Hermes program a start of the setup whose `connector.toml` is
/// `connector_config` uses: `hermes_bin` (a bare name looked up on
/// `path_env`); else the one the last start recorded
/// ([`LAST_HERMES_PROGRAM`]); else the first `hermes` on `path_env`, the
/// `PATH` the sharing part gets (the app passes the installed unit's, or on
/// Windows the user's own). `None` for a setup that is not Hermes, or when
/// none is found.
#[must_use]
pub fn hermes_in_use(connector_config: &Path, path_env: Option<&std::ffi::OsStr>) -> Option<InUse> {
    let Ok(RuntimeConfig::Hermes { hermes_bin, .. }) =
        ConnectorConfig::load(connector_config).map(|c| c.runtime)
    else {
        return None;
    };
    let first_on_path = |bin: &Path| {
        crate::runtime::program_trust::search("hermes", None, path_env, bin, &[], 1)
            .into_iter()
            .next()
    };
    if let Some(bin) = hermes_bin {
        // A path is the one a start runs, there or not; a bare name is
        // looked up as a start looks it up.
        let program = if bin.components().count() > 1 || bin.is_absolute() {
            bin
        } else {
            first_on_path(&bin)?
        };
        return Some(InUse {
            program,
            chosen: true,
        });
    }
    started_program(connector_config)
        .or_else(|| first_on_path(Path::new("hermes")))
        .map(|program| InUse {
            program,
            chosen: false,
        })
}

/// What a program file, its folder and the git checkout it was installed
/// from looked like: when any of it changes, the version is judged again.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp(Vec<Option<EntryStamp>>);

/// One entry's size, change time and identity (Unix: inode and status
/// change time; Windows: creation time).
type EntryStamp = (u64, Option<std::time::SystemTime>, (u64, i64, i64));

fn stamp(program: &Path, install_dir: Option<&Path>) -> Stamp {
    let one = |p: &Path, follow: bool| {
        let m = if follow {
            std::fs::metadata(p)
        } else {
            std::fs::symlink_metadata(p)
        }
        .ok()?;
        #[cfg(unix)]
        let extra = {
            use std::os::unix::fs::MetadataExt as _;
            (m.ino(), m.ctime(), m.ctime_nsec())
        };
        #[cfg(not(unix))]
        let extra = m
            .created()
            .ok()
            .and_then(|c| c.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or((0, 0, 0), |d| (d.as_secs(), 0, 0));
        Some((m.len(), m.modified().ok(), extra))
    };
    let mut parts = vec![one(program, false), one(program, true)];
    parts.push(program.parent().and_then(|d| one(d, false)));
    if let Some(d) = install_dir {
        parts.push(one(&d.join(".git").join("HEAD"), true));
        parts.push(one(&d.join(".git").join("index"), true));
    }
    Stamp(parts)
}

/// The version of the program in use as last judged (#1342), kept by the
/// caller between looks: the version is judged again only when there is
/// none, or when the program, its folder or its checkout changed since.
#[derive(Debug, Clone)]
pub struct KeptVersion {
    program: PathBuf,
    stamp: Stamp,
    release: Release,
    dir: Option<PathBuf>,
}

/// The Hermes program a start uses, as it is now (#1342): what the app's
/// line for a setup that already shares is derived from. Judged as the
/// sharing part judges it at a start ([`version::Policy::Running`], the
/// walk's longer time), so the window never warns where the start does
/// not, nor stays silent where it refuses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SavedHermes {
    /// Its folder, for the person's own screen (never logged for a Hermes
    /// found or accepted; a refusal logs the finding's path, #1383).
    pub folder: String,
    /// The person chose it; else the sharing part finds it on its `PATH`.
    pub chosen: bool,
    /// It is no longer there.
    pub gone: bool,
    /// What Batonly says about it now (as the search says it).
    pub verdict: Verdict,
    /// A finding that warns now and refuses from [`Self::refused_from`]
    /// on: `group`, `cannot_tell` or `unfinished`.
    pub warning: Option<&'static str>,
    /// The release that will refuse what is warned now
    /// ([`crate::runtime::program_trust::GREY_REFUSED_FROM`]).
    pub refused_from: &'static str,
}

/// [`SavedHermes`] for the program [`hermes_in_use`] names; `None` when it
/// names none.
///
/// Every look runs the trust check, which reads and runs nothing (also of
/// the install folder the last version check named). The program itself
/// (`hermes --version`, then git) runs only when `kept` holds no version
/// for it, or when the program, its folder or its checkout changed since
/// (`kept` is then replaced); and only when the trust check allows it. A
/// caller keeps `kept` between looks and clears it after a choice. In a
/// throwaway home under `scratch`; with no `scratch`, the version is
/// unknown. Call it off the async runtime.
#[must_use]
pub fn saved_hermes(
    connector_config: &Path,
    path_env: Option<&std::ffi::OsStr>,
    scratch: Option<&Path>,
    kept: &mut Option<KeptVersion>,
) -> Option<SavedHermes> {
    use crate::runtime::program_trust::{self as trust, GREY_REFUSED_FROM, Problem};
    let InUse {
        program: bin,
        chosen,
    } = hermes_in_use(connector_config, path_env)?;
    let folder = bin
        .parent()
        .map(|d| {
            crate::runtime::hermes::profile::without_verbatim(d)
                .display()
                .to_string()
        })
        .unwrap_or_default();
    let mut out = SavedHermes {
        folder,
        chosen,
        gone: false,
        verdict: Verdict::Unknown,
        warning: None,
        refused_from: GREY_REFUSED_FROM,
    };
    if std::fs::symlink_metadata(&bin).is_err() {
        out.gone = true;
        *kept = None;
        return Some(out);
    }
    // No private folder to check it in: its version can't be told, which
    // is said (a start refuses that too), never "no program saved".
    let Some(scratch) = scratch else {
        return Some(out);
    };
    let allowed = opt_ins(connector_config).hermes;
    let warning_of = |f: &trust::Finding| match f.problem {
        Problem::CannotTell | Problem::Missing => "cannot_tell",
        Problem::Unfinished | Problem::TooLarge => "unfinished",
        Problem::Anyone | Problem::OtherAccount | Problem::Group => "group",
    };
    let same = kept
        .as_ref()
        .filter(|k| k.program == bin && k.stamp == stamp(&bin, k.dir.as_deref()))
        .cloned();
    if let Some(k) = same {
        // The trust check only: nothing is run.
        let mut report = trust::check_program(
            &bin,
            trust::Kind::PythonLauncher,
            scratch,
            trust::MAX_WALK_TIME_RUNNING,
        );
        if let Some(d) = &k.dir {
            trust::check_named_install_dir(&mut report, d, scratch, trust::MAX_WALK_TIME_RUNNING);
        }
        if report.allows_running() {
            out.verdict = k.release.verdict(allowed);
            out.warning = report.worst().map(warning_of);
        } else {
            let p = report.worst().map_or(Problem::CannotTell, |f| f.problem);
            out.verdict = Release::NotAllowed(p).verdict(allowed);
        }
        return Some(out);
    }
    let Some(home) = Throwaway::new(scratch) else {
        return Some(out);
    };
    let j = version::judge_with(
        &bin,
        &home.0,
        version::REVIEWED_COMMIT,
        version::Policy::Running,
        Duration::from_secs(60),
    );
    drop(home);
    let release = match j.verdict {
        version::Verdict::Reviewed => Release::Reviewed,
        version::Verdict::Unreviewed(_) => Release::Unreviewed,
        version::Verdict::Unsupported(_) => Release::Refused,
        version::Verdict::Unknown(_) => Release::Unknown,
        version::Verdict::NotAllowed(_, p) => Release::NotAllowed(p),
    };
    // Kept only when the program ran: a refusal ran nothing to keep.
    *kept = (!matches!(release, Release::NotAllowed(_))).then(|| KeptVersion {
        stamp: stamp(&bin, j.dir.as_deref()),
        program: bin,
        release,
        dir: j.dir,
    });
    out.verdict = release.verdict(allowed);
    out.warning = j.warning.as_ref().map(warning_of);
    Some(out)
}

/// One Hermes program the person chose (#1342), judged as a NEW program
/// ([`version::Policy::New`]: the trust check first, nothing run when it
/// refuses), with `connector_config`'s opt-in for an unreviewed release
/// (absent: none). Blocks (it may run `hermes --version` and git): call it
/// off the async runtime.
#[must_use]
pub fn judge_chosen(program: &Path, connector_config: &Path, scratch: &Path) -> Hermes {
    let unknown = Hermes {
        version: None,
        verdict: Verdict::Unknown,
    };
    let Some(home) = Throwaway::new(scratch) else {
        return unknown;
    };
    let j = version::judge_with(
        program,
        &home.0,
        version::REVIEWED_COMMIT,
        version::Policy::New,
        Duration::from_secs(60),
    );
    drop(home);
    let release = match j.verdict {
        version::Verdict::Reviewed => Release::Reviewed,
        version::Verdict::Unreviewed(_) => Release::Unreviewed,
        version::Verdict::Unsupported(_) => Release::Refused,
        version::Verdict::Unknown(_) => Release::Unknown,
        version::Verdict::NotAllowed(_, p) => Release::NotAllowed(p),
    };
    Hermes {
        version: plain(&j.line).filter(|l| l != "unknown"),
        verdict: release.verdict(opt_ins(connector_config).hermes),
    }
}

/// `hermes_bin` from `connector.toml`, when it is a Hermes setup.
#[must_use]
pub fn configured_hermes(connector_config: &Path) -> Option<PathBuf> {
    match ConnectorConfig::load(connector_config).map(|c| c.runtime) {
        Ok(RuntimeConfig::Hermes { hermes_bin, .. }) => hermes_bin,
        _ => None,
    }
}

/// Which runtime `connector.toml` allows unreviewed releases of.
#[derive(Default)]
struct OptIns {
    openclaw: bool,
    hermes: bool,
}

fn opt_ins(connector_config: &Path) -> OptIns {
    let mut out = OptIns::default();
    match ConnectorConfig::load(connector_config).map(|c| c.runtime) {
        Ok(RuntimeConfig::Openclaw {
            allow_unreviewed_runtime_version,
            ..
        }) => out.openclaw = allow_unreviewed_runtime_version,
        Ok(RuntimeConfig::Hermes {
            allow_unreviewed_runtime_version,
            ..
        }) => out.hermes = allow_unreviewed_runtime_version,
        _ => {}
    }
    out
}

fn openclaw_config(lookup: &Lookup<'_>) -> ConfigState {
    match locate_openclaw(lookup, Overrides::default()) {
        Ok(f) if !f.exists => ConfigState::Missing,
        Ok(f) if f.problem.is_none() => ConfigState::Found,
        Ok(_) => ConfigState::Unreadable,
        // No home to look under: nothing there that could be used.
        Err(_) => ConfigState::Missing,
    }
}

/// `bin` as the connector's `openclaw_control` finds it (#1380): on Windows
/// the first `openclaw.exe`, `openclaw.cmd` or `openclaw.bat` on `path_env`
/// (never npm's extensionless shell script beside them), by its full path;
/// elsewhere the program as the system finds it.
#[cfg(not(target_os = "macos"))]
fn openclaw_program(bin: &Path, path_env: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    if cfg!(windows) {
        crate::runtime::program_to_start(bin, path_env)
    } else {
        resolve_program(bin)
    }
}

#[cfg(not(target_os = "macos"))]
async fn openclaw(
    bin: &Path,
    config: ConfigState,
    scratch: &Path,
    wait: Duration,
) -> Option<(OpenClaw, Release)> {
    let path_env = std::env::var_os("PATH");
    let found = openclaw_program(bin, path_env.as_deref());
    let program = found.is_some();
    if !program && config == ConfigState::Missing {
        return None;
    }
    // Run the file found (a Windows `.cmd` is started by its full path, as
    // the connector starts it); elsewhere by the name given.
    let version = match &found {
        Some(f) if cfg!(windows) => openclaw_version(f, scratch, wait).await,
        Some(_) => openclaw_version(bin, scratch, wait).await,
        None => None,
    };
    let release = version
        .as_deref()
        .map_or(Release::Unknown, openclaw_release);
    let found = OpenClaw {
        config,
        program,
        // The caller sets it from `release` and B's setting.
        verdict: Verdict::Unknown,
        version: version.as_deref().and_then(plain),
        problem: None,
        program_path: None,
        node_path: None,
    };
    Some((found, release))
}

/// A folder of this user's only, removed when dropped.
struct Throwaway(PathBuf);

impl Throwaway {
    fn new(scratch: &Path) -> Option<Self> {
        let dir = scratch.join(format!(
            "detect-{}",
            crate::ids::new_id().replace(|c: char| !c.is_ascii_alphanumeric(), "")
        ));
        batonly_relay_client::device_dir::private_dir(&dir).ok()?;
        Some(Self(dir))
    }
}

impl Drop for Throwaway {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn openclaw_version(program: &Path, scratch: &Path, wait: Duration) -> Option<String> {
    openclaw_version_with(program, None, Vec::new(), scratch, wait).await
}

/// [`openclaw_version`] with a script given to `program` and variables
/// besides the throwaway home's.
async fn openclaw_version_with(
    program: &Path,
    script: Option<&Path>,
    extra: Vec<(String, String)>,
    scratch: &Path,
    wait: Duration,
) -> Option<String> {
    let home = Throwaway::new(scratch)?;
    let at = |p: &Path| p.to_str().map(str::to_owned);
    let mut env = vec![
        ("OPENCLAW_HOME".to_owned(), at(&home.0)?),
        ("OPENCLAW_STATE_DIR".to_owned(), at(&home.0)?),
        (
            "OPENCLAW_CONFIG_PATH".to_owned(),
            at(&home.0.join("openclaw.json"))?,
        ),
    ];
    env.extend(extra);
    let mut control = CliControl::new(program.to_path_buf(), env);
    control.script = script.map(Path::to_path_buf);
    // The CLI loads a `.env` from its working folder.
    control.cwd = Some(home.0.clone());
    control.call_timeout = wait;
    control.max_output_bytes = 4096;
    control.version().await.ok()
}

fn openclaw_release(v: &str) -> Release {
    if refused_version(v).is_some() {
        return Release::Refused;
    }
    let mut parts = v
        .split(['-', '+', ' '])
        .next()
        .unwrap_or_default()
        .split('.')
        .map(|p| p.parse::<u32>().ok());
    let number = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Some(y)), Some(Some(m)), Some(Some(p)), None) => (y, m, p),
        _ => return Release::Unknown,
    };
    if number < MIN_VERSION {
        Release::TooOld
    } else if unreviewed_version(v).is_some() {
        Release::Unreviewed
    } else {
        Release::Reviewed
    }
}

/// One Hermes found by the search: the trust check, then (only when it
/// passes, [`version::Policy::New`]) its version within `wait`.
async fn hermes(
    program: &Path,
    reviewed: &str,
    scratch: &Path,
    wait: Duration,
) -> (Option<String>, Release) {
    let unknown = (None, Release::Unknown);
    let Some(home) = Throwaway::new(scratch) else {
        return unknown;
    };
    let reviewed = reviewed.to_owned();
    let program = program.to_path_buf();
    // The trust check, `hermes --version` and git run on a blocking thread.
    let judged = tokio::task::spawn_blocking(move || {
        let judged = version::judge_with(&program, &home.0, &reviewed, version::Policy::New, wait);
        drop(home);
        judged
    })
    .await;
    match judged {
        Ok(j) => (
            // The word `judge` puts where there is no line.
            plain(&j.line).filter(|l| l != "unknown"),
            match j.verdict {
                version::Verdict::Reviewed => Release::Reviewed,
                version::Verdict::Unreviewed(_) => Release::Unreviewed,
                // A Hermes that runs only with its own home (#1312) is
                // newer than the reviewed commit: "not supported yet",
                // whatever B's setting, never "version unknown".
                version::Verdict::Unsupported(_) => Release::Refused,
                version::Verdict::Unknown(_) => Release::Unknown,
                version::Verdict::NotAllowed(_, p) => Release::NotAllowed(p),
            },
        ),
        Err(_) => unknown,
    }
}

/// A program's own text as a plain value: every run of characters outside
/// `[A-Za-z0-9._+-]` made one `-`, at most [`MAX_VERSION_CHARS`] (as
/// `connector doctor`'s `runtime_release`). `None` when nothing is left.
fn plain(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut gap = false;
    for c in text.trim().chars() {
        if c.is_ascii_alphanumeric() || "._+-".contains(c) {
            if gap && !out.is_empty() {
                out.push('-');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
        if out.len() >= MAX_VERSION_CHARS {
            break;
        }
    }
    out.truncate(MAX_VERSION_CHARS);
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::sync::Arc;

    use super::*;
    use crate::runtime::program_trust as trust;

    /// A computer in a temporary folder: a home, and fake programs.
    struct Computer {
        base: tempfile::TempDir,
        wait: Duration,
        reviewed: String,
    }

    impl Computer {
        fn new() -> Self {
            Self {
                base: tempfile::tempdir().unwrap(),
                wait: Duration::from_secs(30),
                reviewed: "0".repeat(40),
            }
        }

        fn at(&self, name: &str) -> PathBuf {
            self.base.path().join(name)
        }

        fn config(&self, text: &str) {
            std::fs::create_dir_all(self.at("home/.openclaw")).unwrap();
            std::fs::write(self.at("home/.openclaw/openclaw.json"), text).unwrap();
        }

        /// A fake program: a shell script, or on Windows a `.cmd`. A fake
        /// Hermes sits in a Python environment, as a real one does (#1342).
        fn program(&self, name: &str, unix: &str, windows: &str) {
            if name == "hermes" {
                let p = crate::runtime::hermes::test_launcher_path(self.base.path());
                #[cfg(unix)]
                {
                    let _ = windows;
                    crate::runtime::hermes::write_test_executable(
                        &p,
                        &format!("#!/bin/sh\n{unix}\n"),
                    );
                }
                #[cfg(windows)]
                {
                    let _ = unix;
                    std::fs::write(&p, format!("@echo off\r\n{windows}\r\n")).unwrap();
                }
                return;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let _ = windows;
                let p = self.at(name);
                std::fs::write(&p, format!("#!/bin/sh\n{unix}\n")).unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            #[cfg(windows)]
            {
                let _ = unix;
                std::fs::write(
                    self.at(&format!("{name}.cmd")),
                    format!("@echo off\r\n{windows}\r\n"),
                )
                .unwrap();
            }
        }

        fn openclaw_says(&self, version: &str) {
            let line = format!("echo OpenClaw {version} (abc1234)");
            self.program(
                "openclaw",
                &format!("echo 'OpenClaw {version} (abc1234)'"),
                &line,
            );
        }

        fn path_of(&self, name: &str) -> PathBuf {
            if name == "hermes" {
                return crate::runtime::hermes::test_launcher_path(self.base.path());
            }
            if cfg!(windows) {
                self.at(&format!("{name}.cmd"))
            } else {
                self.at(name)
            }
        }

        async fn detect(&self) -> Detected {
            self.detect_in(&[], HERMES_SEARCH_BUDGET).await
        }

        /// The trust check of everything in this computer's folder answers
        /// with a stand-in host ([`trust::stand_in::Closed`]) until the
        /// guards are dropped: these tests are about what detect makes of
        /// the check, not about the owners and lists of the machine's own
        /// folders above this one (tested on their own).
        fn closed(&self) -> [trust::stand_in::Guard; 2] {
            let real = std::fs::canonicalize(self.base.path()).unwrap();
            [
                trust::stand_in::set(self.base.path(), Arc::new(trust::stand_in::Closed)),
                trust::stand_in::set(&real, Arc::new(trust::stand_in::Closed)),
            ]
        }

        /// Every finding of the trust check of this computer's Hermes,
        /// one a line (path, problem, why), for a failed assertion.
        fn findings(&self) -> String {
            let bin = self.path_of("hermes");
            let report = trust::check_program(
                &bin,
                trust::Kind::PythonLauncher,
                self.base.path(),
                trust::MAX_WALK_TIME,
            );
            let lines: Vec<String> = report
                .findings
                .iter()
                .map(|f| format!("{}: {f}", f.path.display()))
                .collect();
            if lines.is_empty() {
                format!("the trust check of {} found nothing", bin.display())
            } else {
                format!("findings of the trust check:\n{}", lines.join("\n"))
            }
        }

        /// [`Self::detect`], with the usual places and the search's time.
        async fn detect_in(&self, dirs: &[PathBuf], budget: Duration) -> Detected {
            let home = self.at("home").into_os_string();
            let vars: HashMap<&str, OsString> = HashMap::from([("HOME", home)]);
            let env = |k: &str| vars.get(k).cloned();
            let lookup = Lookup {
                env: &env,
                cwd: self.base.path(),
                os_homedir: None,
            };
            let scratch = self.at("scratch");
            std::fs::create_dir_all(&scratch).unwrap();
            let found = detect(&Probe {
                lookup: &lookup,
                openclaw_bin: &self.path_of("openclaw"),
                openclaw_dirs: &[],
                node_dirs: &[],
                hermes_bin: &self.path_of("hermes"),
                hermes_dirs: dirs,
                hermes_budget: budget,
                hermes_commit: &self.reviewed,
                connector_config: &self.at("connector.toml"),
                scratch: &scratch,
                wait: self.wait,
            })
            .await;
            assert_eq!(
                std::fs::read_dir(&scratch).unwrap().count(),
                0,
                "the throwaway homes are removed"
            );
            found
        }
    }

    /// #1380 (Windows): npm's global folder holds `openclaw` (a shell
    /// script), `openclaw.cmd` and `openclaw.ps1`, and no `.exe`. The bare
    /// name finds the `.cmd`, by its full path, and `--version` through it
    /// gives the version of `OpenClaw 2026.11.3 (847611d)`.
    #[cfg(windows)]
    #[tokio::test]
    async fn detect_runs_the_cmd_of_an_npm_install_for_a_bare_name() {
        let c = Computer::new();
        let npm = c.at("npm");
        std::fs::create_dir_all(&npm).unwrap();
        std::fs::write(
            npm.join("openclaw"),
            "#!/bin/sh\necho 'OpenClaw 2026.11.3 (847611d)'\n",
        )
        .unwrap();
        std::fs::write(
            npm.join("openclaw.cmd"),
            "@echo off\r\nif \"%~1\"==\"--version\" echo OpenClaw 2026.11.3 (847611d)\r\n",
        )
        .unwrap();
        std::fs::write(
            npm.join("openclaw.ps1"),
            "Write-Output 'OpenClaw 2026.11.3 (847611d)'\r\n",
        )
        .unwrap();
        let found = crate::runtime::program_to_start(Path::new("openclaw"), Some(npm.as_os_str()));
        assert_eq!(found, Some(npm.join("openclaw.cmd")));
        let scratch = c.at("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let version = openclaw_version(&found.unwrap(), &scratch, Duration::from_secs(30)).await;
        assert_eq!(version.as_deref(), Some("2026.11.3"));
    }

    #[tokio::test]
    async fn detect_finds_nothing_on_an_empty_computer() {
        let c = Computer::new();
        let found = c.detect().await;
        assert_eq!((found.openclaw, found.hermes), (None, None));
    }

    #[cfg(unix)]
    fn claude_install(c: &Computer, rel: &str, version: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let p = c.at("home").join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, format!("#!/bin/sh\necho '{version} (Claude Code)'\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    /// Finds Claude Code in the official, npm and legacy places, lists
    /// several installs, and enforces the 2.1.358 minimum. Detection reads
    /// only the version; no sign-in or upstream is involved.
    #[cfg(unix)]
    #[tokio::test]
    async fn detect_finds_claude_code_and_enforces_the_minimum() {
        let c = Computer::new();
        let old = claude_install(&c, ".local/bin/claude", "2.1.357");
        let new = claude_install(&c, ".npm-global/bin/claude", "2.1.358");
        let found = c.detect_in(&[], HERMES_SEARCH_BUDGET).await;
        let local: Vec<&ClaudeCodeFound> = found
            .claude_found
            .iter()
            .filter(|f| f.program.starts_with(c.base.path()))
            .collect();
        assert_eq!(local.len(), 2, "{}", found.claude_found.len());
        assert_eq!(local[0].program, old);
        assert_eq!(local[0].claude.version.as_deref(), Some("2.1.357"));
        assert_eq!(local[0].claude.verdict, Verdict::NotSupported);
        assert_eq!(local[1].program, new);
        assert_eq!(local[1].claude.version.as_deref(), Some("2.1.358"));
        assert_eq!(local[1].claude.verdict, Verdict::Supported);
        assert_eq!(local[1].folder, new.parent().unwrap().display().to_string());
        // The first one that can be shared is offered, else the first found.
        let top = found.claude.unwrap();
        assert_eq!(top.version.as_deref(), Some("2.1.358"));
        assert_eq!(top.verdict, Verdict::Supported);

        // Only an old install in the user's home: listed and refused; the
        // one offered is the first that can be shared, else the first
        // found (so a supported install elsewhere on the machine would win).
        let c = Computer::new();
        let old = claude_install(&c, ".local/bin/claude", "2.1.357");
        let found = c.detect_in(&[], HERMES_SEARCH_BUDGET).await;
        let local: Vec<&ClaudeCodeFound> = found
            .claude_found
            .iter()
            .filter(|f| f.program.starts_with(c.base.path()))
            .collect();
        assert_eq!(local.len(), 1);
        assert_eq!(local[0].program, old);
        assert_eq!(local[0].claude.version.as_deref(), Some("2.1.357"));
        assert_eq!(local[0].claude.verdict, Verdict::NotSupported);
        let expected = found
            .claude_found
            .iter()
            .find(|f| f.claude.verdict == Verdict::Supported)
            .or_else(|| found.claude_found.first())
            .map(|f| f.claude.clone());
        assert_eq!(found.claude, expected);
    }

    #[cfg(unix)]
    fn codex_install(c: &Computer, rel: &str, version: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let p = c.at("home").join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, format!("#!/bin/sh\necho 'codex-cli {version}'\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    /// Finds Codex in the shell-installer and npm places, lists several
    /// installs, and enforces the 0.180.0 minimum. Detection reads only the
    /// program and version; no sign-in, settings or history is involved.
    #[cfg(unix)]
    #[tokio::test]
    async fn detect_finds_codex_and_enforces_the_minimum() {
        let c = Computer::new();
        let old = codex_install(&c, ".codex/bin/codex", "0.179.9");
        let new = codex_install(&c, ".npm-global/bin/codex", "0.180.0");
        let found = c.detect_in(&[], HERMES_SEARCH_BUDGET).await;
        let local: Vec<&CodexFound> = found
            .codex_found
            .iter()
            .filter(|f| f.program.starts_with(c.base.path()))
            .collect();
        assert_eq!(local.len(), 2, "{}", found.codex_found.len());
        assert_eq!(local[0].program, old);
        assert_eq!(local[0].codex.version.as_deref(), Some("0.179.9"));
        assert_eq!(local[0].codex.verdict, Verdict::NotSupported);
        assert_eq!(local[1].program, new);
        assert_eq!(local[1].codex.version.as_deref(), Some("0.180.0"));
        assert_eq!(local[1].codex.verdict, Verdict::Supported);
        assert_eq!(local[1].folder, new.parent().unwrap().display().to_string());
        // The first one that can be shared is offered, else the first found.
        let top = found.codex.unwrap();
        assert_eq!(top.version.as_deref(), Some("0.180.0"));
        assert_eq!(top.verdict, Verdict::Supported);

        // Only an old install in the user's home: listed and refused.
        let c = Computer::new();
        let old = codex_install(&c, ".codex/bin/codex", "0.179.9");
        let found = c.detect_in(&[], HERMES_SEARCH_BUDGET).await;
        let local: Vec<&CodexFound> = found
            .codex_found
            .iter()
            .filter(|f| f.program.starts_with(c.base.path()))
            .collect();
        assert_eq!(local.len(), 1);
        assert_eq!(local[0].program, old);
        assert_eq!(local[0].codex.version.as_deref(), Some("0.179.9"));
        assert_eq!(local[0].codex.verdict, Verdict::NotSupported);
        let expected = found
            .codex_found
            .iter()
            .find(|f| f.codex.verdict == Verdict::Supported)
            .or_else(|| found.codex_found.first())
            .map(|f| f.codex.clone());
        assert_eq!(found.codex, expected);
    }

    #[tokio::test]
    async fn detect_finds_openclaw_alone() {
        let c = Computer::new();
        c.config("{ gateway: { port: 18801 } }");
        c.openclaw_says("2026.11.3");
        let found = c.detect().await;
        assert_eq!(found.hermes, None);
        let o = found.openclaw.unwrap();
        assert_eq!(
            (o.config, o.program, o.version, o.verdict, o.problem),
            (
                ConfigState::Found,
                true,
                Some("2026.11.3".to_owned()),
                Verdict::Reviewed,
                None
            )
        );
        if cfg!(target_os = "macos") {
            assert_eq!(
                o.program_path,
                Some(c.path_of("openclaw")),
                "kept for setup"
            );
            assert_eq!(o.node_path, None, "a shell script is started as itself");
        }
    }

    /// #1351 (macOS): settings with no program in the usual places say
    /// so; an npm install (`#!/usr/bin/env node`) is found in a usual place
    /// with a Node.js in another, and run as the connector starts it: that
    /// Node.js with the program, its folder first on `PATH`.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[allow(clippy::items_after_statements)]
    async fn detect_on_a_mac_finds_openclaw_and_its_node_in_the_usual_places() {
        use std::os::unix::fs::PermissionsExt as _;
        let c = Computer::new();
        c.config("{ gateway: { port: 18801 } }");
        let exe = |p: &Path, text: &str| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        async fn found(c: &Computer, openclaw_dirs: &[PathBuf], node_dirs: &[PathBuf]) -> OpenClaw {
            let home = c.at("home").into_os_string();
            let scratch = c.at("scratch");
            std::fs::create_dir_all(&scratch).unwrap();
            let vars: HashMap<&str, OsString> = HashMap::from([("HOME", home)]);
            let env = |k: &str| vars.get(k).cloned();
            let lookup = Lookup {
                env: &env,
                cwd: c.base.path(),
                os_homedir: None,
            };
            let config = c.at("connector.toml");
            let probe = Probe {
                lookup: &lookup,
                // A bare name nobody has: only the usual places count.
                openclaw_bin: Path::new("openclaw-none-1351"),
                openclaw_dirs,
                node_dirs,
                hermes_bin: Path::new("hermes-none-1351"),
                hermes_dirs: &[],
                hermes_budget: Duration::from_secs(5),
                hermes_commit: &c.reviewed,
                connector_config: &config,
                scratch: &scratch,
                wait: Duration::from_secs(20),
            };
            detect(&probe).await.openclaw.unwrap()
        }
        let o = found(&c, &[], &[]).await;
        assert_eq!(
            (o.program, o.problem),
            (false, Some(OpenclawProblem::ProgramNotFound))
        );
        let root = std::fs::canonicalize(c.base.path()).unwrap();
        let pkg = root.join("brew/lib/node_modules/openclaw");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(
            pkg.join("package.json"),
            r#"{"name":"openclaw","version":"2026.11.3"}"#,
        )
        .unwrap();
        exe(&pkg.join("openclaw.mjs"), "#!/usr/bin/env node\n");
        let bin = root.join("brew/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(pkg.join("openclaw.mjs"), bin.join("openclaw")).unwrap();
        // No Node anywhere it looks.
        let o = found(&c, std::slice::from_ref(&bin), &[]).await;
        assert_eq!(
            (o.program, o.problem, o.version),
            (true, Some(OpenclawProblem::NodeNotFound), None)
        );
        // A fake Node.js: OpenClaw's version, only when started with the
        // program and with its own folder first on PATH.
        let node = root.join("n26/bin/node");
        exe(
            &node,
            &format!(
                "#!/bin/sh\ncase \"$PATH\" in {}:*) ;; *) exit 1 ;; esac\n[ \"$1\" = {} ] && [ \"$2\" = --version ] && echo 'OpenClaw 2026.11.3 (abc1234)'\n",
                root.join("n26/bin").display(),
                bin.join("openclaw").display(),
            ),
        );
        let o = found(&c, std::slice::from_ref(&bin), &[root.join("n26/bin")]).await;
        assert_eq!(o.problem, None, "{o:?}");
        assert_eq!(o.version.as_deref(), Some("2026.11.3"), "{o:?}");
        assert_eq!(o.verdict, Verdict::Reviewed);
        assert_eq!(o.program_path, Some(bin.join("openclaw")));
        assert_eq!(o.node_path, Some(node.clone()));
        // A Node.js anyone can change: refused by the check, never run.
        std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o777)).unwrap();
        let o = found(&c, std::slice::from_ref(&bin), &[root.join("n26/bin")]).await;
        assert_eq!((o.verdict, o.version), (Verdict::NotAllowedAnyone, None));
    }

    #[tokio::test]
    async fn detect_finds_a_config_without_its_program() {
        let c = Computer::new();
        c.config("{}");
        let found = c.detect().await.openclaw.unwrap();
        assert!(!found.program);
        assert_eq!((found.version, found.verdict), (None, Verdict::Unknown));
    }

    #[tokio::test]
    async fn detect_finds_hermes_alone_and_both() {
        let c = Computer::new();
        let _closed = c.closed();
        // No install directory named: never served.
        c.program(
            "hermes",
            "echo 'Hermes Agent v0.20.1'",
            "echo Hermes Agent v0.20.1",
        );
        let found = c.detect().await;
        assert_eq!(found.openclaw, None);
        let hermes = Hermes {
            version: Some("Hermes-Agent-v0.20.1".to_owned()),
            verdict: Verdict::Unknown,
        };
        assert_eq!(found.hermes, Some(hermes.clone()), "{}", c.findings());
        c.openclaw_says("2026.11.5");
        let found = c.detect().await;
        assert_eq!(found.hermes, Some(hermes), "{}", c.findings());
        assert_eq!(found.openclaw.unwrap().verdict, Verdict::NotSupported);
    }

    /// #1312: a Hermes newer than the reviewed commit stops in the
    /// throwaway home ("no dependency environment is committed"): "not
    /// supported yet", never "version unknown", and B's setting never
    /// lifts it.
    #[tokio::test]
    async fn detect_says_a_hermes_that_needs_its_own_home_is_not_supported() {
        let c = Computer::new();
        let _closed = c.closed();
        let said = "hermes: no dependency environment is committed for this install; run `hermes pm repair`";
        c.program(
            "hermes",
            &format!("echo '{said}' >&2; exit 1"),
            &format!("echo {said} 1>&2\r\nexit /b 1"),
        );
        let found = c.detect().await.hermes.unwrap();
        assert_eq!(found.version, None, "{}", c.findings());
        assert_eq!(found.verdict, Verdict::NotSupported, "{}", c.findings());
        assert_eq!(Release::Refused.verdict(true), Verdict::NotSupported);
        // Any other failure stays unknown.
        c.program(
            "hermes",
            "echo 'Traceback: something else' >&2; exit 1",
            "echo Traceback: something else 1>&2\r\nexit /b 1",
        );
        assert_eq!(
            c.detect().await.hermes.unwrap().verdict,
            Verdict::Unknown,
            "{}",
            c.findings()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn detect_judges_the_hermes_commit() {
        let mut c = Computer::new();
        let install = c.at("install");
        std::fs::create_dir_all(&install).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&install)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "one"]);
        c.program(
            "hermes",
            &format!(
                "echo 'Hermes Agent v1'; echo 'Install directory: {}'",
                install.display()
            ),
            "",
        );
        let verdict = async |c: &Computer| c.detect().await.hermes.unwrap().verdict;
        assert_eq!(verdict(&c).await, Verdict::NotSupported);
        c.reviewed = git(&["rev-parse", "HEAD"]);
        assert_eq!(verdict(&c).await, Verdict::Reviewed);
    }

    /// #1342: each trust finding has its own verdict; an unfinished check
    /// is never "can't tell" (it may pass on a computer less busy).
    #[test]
    fn each_trust_finding_has_its_own_verdict() {
        use crate::runtime::program_trust::Problem;
        for (p, v, wire) in [
            (
                Problem::Anyone,
                Verdict::NotAllowedAnyone,
                "not_allowed_anyone",
            ),
            (
                Problem::OtherAccount,
                Verdict::NotAllowedOtherAccount,
                "not_allowed_other_account",
            ),
            (
                Problem::Group,
                Verdict::NotAllowedOtherAccount,
                "not_allowed_other_account",
            ),
            (
                Problem::CannotTell,
                Verdict::NotAllowedCannotTell,
                "not_allowed_cannot_tell",
            ),
            (
                Problem::Unfinished,
                Verdict::NotAllowedUnfinished,
                "not_allowed_unfinished",
            ),
        ] {
            for allowed in [false, true] {
                assert_eq!(Release::NotAllowed(p).verdict(allowed), v, "{p:?}");
            }
            assert_eq!(serde_json::to_value(v).unwrap(), wire);
        }
    }

    #[test]
    fn detect_openclaw_verdicts_follow_the_connectors_rules() {
        for (v, want) in [
            ("2026.11.3", Release::Reviewed),
            ("2026.11.5", Release::Unreviewed),
            ("2026.11.3-beta.1", Release::Unreviewed),
            ("2026.8.1", Release::Unreviewed),
            ("2026.3.13", Release::TooOld),
            ("2026.11.13", Release::Refused),
            ("2026.12.0-beta.1", Release::Refused),
            ("2026.11", Release::Unknown),
            ("next", Release::Unknown),
        ] {
            assert_eq!(openclaw_release(v), want, "{v}");
        }
    }

    #[tokio::test]
    async fn detect_says_a_config_that_is_not_json_is_unreadable() {
        let c = Computer::new();
        c.config("{ this is not json");
        assert_eq!(
            c.detect().await.openclaw.unwrap().config,
            ConfigState::Unreadable
        );
    }

    /// Nothing in a config is run or echoed, and the version command is not
    /// pointed at it.
    #[tokio::test]
    async fn detect_runs_and_echoes_nothing_from_a_config() {
        let c = Computer::new();
        let long = "x".repeat(200_000);
        c.config(&format!(
            "{{ $include: \"./SECRET-include.json\", note: \"SECRET ${{HOME}} \\u001b[31m {long}\",\n\
             gateway: {{ port: \"$(touch SECRET-ran)\" }} }}"
        ));
        c.program(
            "openclaw",
            "echo \"OpenClaw 2026.11.3 $OPENCLAW_CONFIG_PATH\" ; test -e \"$OPENCLAW_CONFIG_PATH\" && exit 1; exit 0",
            "if exist \"%OPENCLAW_CONFIG_PATH%\" exit /b 1\r\necho OpenClaw 2026.11.3",
        );
        let found = c.detect().await;
        assert_eq!(found.openclaw.as_ref().unwrap().verdict, Verdict::Reviewed);
        let json = serde_json::to_string(&found).unwrap();
        assert!(
            !json.contains("SECRET") && !json.contains('\u{1b}'),
            "{json}"
        );
        assert!(json.len() < 1000, "{json}");
        assert!(!c.at("SECRET-ran").exists() && !c.at("home/.openclaw/SECRET-ran").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn detect_makes_a_programs_text_plain_and_short() {
        let c = Computer::new();
        c.program("openclaw", "printf 'OpenClaw 2026.11.3\\033[31m\\n'", "");
        let long = "v".repeat(5000);
        c.program(
            "hermes",
            &format!("printf 'Hermes \\033[31mred\\007 {long}\\n'"),
            "",
        );
        let found = c.detect().await;
        // A version with an escape in it is no version.
        let openclaw = found.openclaw.unwrap();
        assert_eq!(
            (openclaw.version, openclaw.verdict),
            (None, Verdict::Unknown)
        );
        let line = found.hermes.unwrap().version.unwrap();
        assert_eq!(line.len(), MAX_VERSION_CHARS);
        assert!(line.starts_with("Hermes-31mred-v"), "{line}");
    }

    /// `exec`, so the process the limit stops is the one that waits.
    #[cfg(unix)]
    #[tokio::test]
    async fn detect_stops_a_version_command_that_hangs() {
        let mut c = Computer::new();
        c.wait = Duration::from_millis(500);
        c.program("openclaw", "exec sleep 30", "");
        let started = std::time::Instant::now();
        let found = c.detect().await.openclaw.unwrap();
        assert_eq!((found.version, found.verdict), (None, Verdict::Unknown));
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    /// The one address detection could know of is the configured gateway:
    /// nothing connects to it.
    #[tokio::test]
    async fn detect_opens_no_connection_to_the_configured_gateway() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let c = Computer::new();
        c.config(&format!(
            "{{ gateway: {{ port: {} }} }}",
            listener.local_addr().unwrap().port()
        ));
        c.openclaw_says("2026.11.3");
        c.detect().await;
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[tokio::test]
    async fn detect_applies_the_connectors_opt_in_only_to_its_runtime() {
        let c = Computer::new();
        c.openclaw_says("2026.11.5");
        let write = |allow: bool| {
            let text = format!(
                "relay = \"wss://relay.example\"\n[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:1\"\nconfig_path = {:?}\nallow_unreviewed_runtime_version = {allow}\n[[agents]]\nid = \"research\"\n",
                c.at("openclaw.json"),
            );
            std::fs::write(c.at("connector.toml"), text).unwrap();
        };
        write(false);
        assert_eq!(
            c.detect().await.openclaw.unwrap().verdict,
            Verdict::NotSupported
        );
        write(true);
        assert_eq!(
            c.detect().await.openclaw.unwrap().verdict,
            Verdict::UncheckedAllowed
        );
        // The setting never lifts a refused release.
        c.openclaw_says("2026.11.13");
        assert_eq!(
            c.detect().await.openclaw.unwrap().verdict,
            Verdict::NotSupported
        );
        assert!(!opt_ins(&c.at("connector.toml")).hermes);
    }

    /// A fake Hermes in folder `dir` of the computer that leaves `marker`
    /// behind when it runs.
    /// It sits in `<dir>/bin`, beside `<dir>/pyvenv.cfg` (a Python
    /// environment, as a real Hermes); `<dir>/bin` is returned.
    #[cfg(unix)]
    fn hermes_in(c: &Computer, dir: &str, marker: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let d = c.at(dir).join("bin");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(c.at(dir).join("pyvenv.cfg"), "version_info = 3.12\n").unwrap();
        let p = d.join("hermes");
        std::fs::write(
            &p,
            format!(
                "#!/bin/sh\ntouch '{}'\necho 'Hermes Agent v0.20.1'\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    /// #1342: a Hermes in a folder anyone can change is listed, and never
    /// run: the trust check refuses it before `hermes --version`.
    #[cfg(unix)]
    #[tokio::test]
    async fn detect_never_runs_a_hermes_that_others_can_change() {
        use std::os::unix::fs::PermissionsExt as _;
        let c = Computer::new();
        let marker = c.at("ran");
        let open = hermes_in(&c, "open", &marker);
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let found = c
            .detect_in(std::slice::from_ref(&open), HERMES_SEARCH_BUDGET)
            .await;
        assert_eq!(found.hermes_found.len(), 1);
        let f = &found.hermes_found[0];
        assert_eq!(f.hermes.verdict, Verdict::NotAllowedAnyone);
        assert_eq!(f.hermes.version, None);
        assert!(f.folder.ends_with("open/bin"), "{}", f.folder);
        assert!(!marker.exists(), "the refused Hermes was run");
        assert_eq!(found.hermes, Some(f.hermes.clone()));
        // The same program in a closed folder is run.
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o700)).unwrap();
        let found = c.detect_in(&[open], HERMES_SEARCH_BUDGET).await;
        assert_eq!(found.hermes_found[0].hermes.verdict, Verdict::Unknown);
        assert!(marker.exists());
    }

    /// #1342: at most five are run, in order; one the search's time does
    /// not reach is "not checked" and not run.
    #[cfg(unix)]
    #[tokio::test]
    async fn detect_runs_at_most_five_within_its_time() {
        let c = Computer::new();
        let dirs: Vec<PathBuf> = (0..7)
            .map(|i| hermes_in(&c, &format!("h{i}"), &c.at(&format!("ran{i}"))))
            .collect();
        let found = c.detect_in(&dirs, HERMES_SEARCH_BUDGET).await;
        assert_eq!(found.hermes_found.len(), MAX_HERMES_RUNS);
        for (i, f) in found.hermes_found.iter().enumerate() {
            assert!(f.folder.ends_with(&format!("h{i}/bin")), "{}", f.folder);
        }
        assert!(c.at("ran4").exists() && !c.at("ran5").exists());
        // No time left: listed, not run.
        let c = Computer::new();
        let dirs = [hermes_in(&c, "h", &c.at("ran"))];
        let found = c.detect_in(&dirs, Duration::ZERO).await;
        assert_eq!(found.hermes_found[0].hermes.verdict, Verdict::NotChecked);
        assert!(!c.at("ran").exists());
    }

    /// #1342: the Hermes `connector.toml` names is looked at first.
    #[cfg(unix)]
    #[tokio::test]
    async fn detect_looks_at_the_configured_hermes_first() {
        let c = Computer::new();
        let conf = hermes_in(&c, "conf", &c.at("ran-conf"));
        let other = hermes_in(&c, "other", &c.at("ran-other"));
        std::fs::write(
            c.at("connector.toml"),
            format!(
                "[runtime]\nkind = \"hermes\"\nhermes_bin = {:?}\n[runtime.model]\nprovider = \"custom\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\n[[agents]]\nid = \"research\"\n",
                conf.join("hermes").display().to_string()
            ),
        )
        .unwrap();
        let found = c.detect_in(&[other], HERMES_SEARCH_BUDGET).await;
        let folders: Vec<&str> = found
            .hermes_found
            .iter()
            .map(|f| f.folder.as_str())
            .collect();
        assert_eq!(folders.len(), 2, "{folders:?}");
        assert!(
            folders[0].ends_with("conf/bin") && folders[1].ends_with("other/bin"),
            "{folders:?}"
        );
    }

    /// #1342, #1383: a Hermes folder found by the search
    /// (`HermesFound::folder`) goes to the person's screen only. Nothing on
    /// its way logs: the search here, the trust check, and `judge_with`
    /// hold no log, print or debug-format call, except one: a REFUSAL's
    /// findings (code, role and the person's own path, in their own local
    /// log) written by `version::log_refusal`, called once, from the
    /// `refused` closure and nowhere else in `judge_with`. A folder found or
    /// accepted is never logged. The warning for a running setup
    /// (`check_installed_against`) names no path. The app's `share_detect`
    /// module has a test of its own
    /// (`the_module_has_no_log_event_print_or_process_call`).
    #[test]
    fn the_folders_found_reach_no_log() {
        const BAD: &[&str] = &[
            "println!",
            "eprintln!",
            "dbg!",
            "log::",
            "tracing::",
            "elog!",
            "{:?}",
            "{:#?}",
        ];
        let production = |src: &'static str| -> &'static str {
            src.find("#[cfg(test)]\nmod tests")
                .map_or(src, |i| &src[..i])
        };
        for (name, src) in [
            ("detect.rs", production(include_str!("detect.rs"))),
            (
                "program_trust.rs",
                production(include_str!("../runtime/program_trust.rs")),
            ),
        ] {
            for bad in BAD {
                assert!(!src.contains(bad), "{name}: {bad}");
            }
        }
        let version = include_str!("../runtime/hermes/version.rs");
        let start = version.find("pub fn judge_with(").unwrap();
        let end = start + version[start..].find("\n}\n").unwrap();
        // Its verdict texts (which may name the install directory) are not
        // logged on this path: detect keeps only the verdict's kind.
        for bad in &BAD[..6] {
            assert!(!version[start..end].contains(bad), "judge_with: {bad}");
        }
        // The one log call is the refusal's, made inside `refused` (before
        // the check runs, `let begun`), never on a path that accepts.
        let body = &version[start..end];
        let refused_end = body.find("let begun").unwrap();
        assert_eq!(body.matches("log_refusal(").count(), 1, "judge_with");
        assert!(
            body[..refused_end].contains("log_refusal(&lines)"),
            "the refusal log is not in `refused`"
        );
        // And `log_refusal` is the only function of version.rs that logs a
        // finding: its body is the refusal line and nothing else.
        let lstart = version.find("fn log_refusal(").unwrap();
        let lend = lstart + version[lstart..].find("\n}\n").unwrap();
        assert_eq!(version[lstart..lend].matches("elog!").count(), 1);
        // And the trust check's findings print no path.
        let f = crate::runtime::program_trust::Finding {
            problem: crate::runtime::program_trust::Problem::Group,
            role: crate::runtime::program_trust::Role::InstallFolder,
            path: PathBuf::from("/Users/alex/private-folder"),
        };
        assert!(!f.to_string().contains("private-folder"));
        assert!(!version::grey_warning(&f).contains("private-folder"));
    }

    /// #1342, #1346: the usual places, per system.
    #[test]
    fn the_usual_places_per_system() {
        let home = Path::new("/home/alex");
        assert_eq!(
            usual_hermes_dirs_in(Some(home), None, false),
            vec![
                home.join(".local").join("bin"),
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin"),
            ]
        );
        // Absolute on the system the test runs on (a Windows path needs its
        // drive there; a relative one is not looked in).
        let lad = if cfg!(windows) {
            Path::new(r"C:\Users\alex\AppData\Local")
        } else {
            Path::new("/c/Users/alex/AppData/Local")
        };
        assert_eq!(
            usual_hermes_dirs_in(Some(home), Some(lad), true),
            vec![
                home.join(".local").join("bin"),
                lad.join("hermes"),
                lad.join("hermes").join("bin"),
            ]
        );
        // A relative %LOCALAPPDATA% is not looked in.
        assert_eq!(
            usual_hermes_dirs_in(None, Some(Path::new("rel")), true).len(),
            0
        );
    }

    /// The program's path stays on the Rust side: not in what the web view
    /// gets.
    #[test]
    fn the_program_path_is_not_sent() {
        let f = HermesFound {
            folder: "shown".into(),
            program: PathBuf::from("/secret/place/hermes"),
            hermes: Hermes {
                version: None,
                verdict: Verdict::Unknown,
            },
        };
        let v = serde_json::to_value(&f).unwrap();
        assert!(!v.to_string().contains("secret"), "{v}");
    }

    /// The settings of a Hermes setup, with `hermes_bin` when given.
    #[cfg(unix)]
    fn hermes_settings(cfg: &Path, bin: Option<&Path>) {
        let bin = bin.map_or_else(String::new, |b| {
            format!("hermes_bin = {:?}\n", b.display().to_string())
        });
        std::fs::write(
            cfg,
            format!(
                "[runtime]\nkind = \"hermes\"\n{bin}[runtime.model]\nprovider = \"custom\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\n[[agents]]\nid = \"research\"\n"
            ),
        )
        .unwrap();
    }

    /// #1342: the saved program as it is now. Nothing is said without one;
    /// a program gone is said; one in a closed folder is judged, with no
    /// warning and the release from which grey findings refuse; one anyone
    /// can change is refused and never run; with no private folder to
    /// check it in, its version is unknown (never "no program saved"). The
    /// warnings' words are tested in the app (`hermesPick.test.ts`).
    #[cfg(unix)]
    #[test]
    fn the_saved_program_is_judged_now() {
        use std::os::unix::fs::PermissionsExt as _;
        let c = Computer::new();
        let cfg = c.at("connector.toml");
        let write = |bin: &Path| hermes_settings(&cfg, Some(bin));
        let scratch = c.at("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let look = |kept: &mut Option<KeptVersion>| saved_hermes(&cfg, None, Some(&scratch), kept);
        let mut kept = None;
        // No program saved, none recorded, none on the PATH: nothing said.
        hermes_settings(&cfg, None);
        assert_eq!(look(&mut kept), None);
        // Gone.
        write(&c.at("nowhere/bin/hermes"));
        let s = look(&mut kept).unwrap();
        assert!(s.gone && s.chosen);
        assert!(s.folder.ends_with("nowhere/bin"), "{}", s.folder);
        // There, in a closed folder: judged, no warning.
        let dir = hermes_in(&c, "env", &c.at("ran"));
        write(&dir.join("hermes"));
        let s = look(&mut kept).unwrap();
        assert!(!s.gone);
        assert_eq!(s.warning, None);
        assert_eq!(s.verdict, Verdict::Unknown);
        assert_eq!(
            s.refused_from,
            crate::runtime::program_trust::GREY_REFUSED_FROM
        );
        // Anyone can change it: refused, never run.
        std::fs::remove_file(c.at("ran")).ok();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        for mut k in [kept.clone(), None] {
            let s = look(&mut k).unwrap();
            assert_eq!(s.verdict, Verdict::NotAllowedAnyone);
        }
        assert!(!c.at("ran").exists());
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
        // No private folder: unknown, not nothing.
        let s = saved_hermes(&cfg, None, None, &mut None).unwrap();
        assert!(!s.gone);
        assert_eq!(s.verdict, Verdict::Unknown);
        assert!(!c.at("ran").exists());
    }

    /// #1342: with no program saved, the line is about the one a start
    /// uses: the one the last start recorded, else the first `hermes` on
    /// the sharing part's `PATH`. One there that anyone can change is
    /// refused (and never run), so the person is told why sharing stops.
    #[cfg(unix)]
    #[test]
    fn with_no_program_saved_the_one_a_start_uses_is_judged() {
        use std::os::unix::fs::PermissionsExt as _;
        let c = Computer::new();
        let cfg = c.at("connector.toml");
        hermes_settings(&cfg, None);
        let scratch = c.at("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let marker = c.at("ran");
        let open = hermes_in(&c, "open", &marker);
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let path = std::env::join_paths([c.at("empty"), open.clone()]).unwrap();
        assert_eq!(
            hermes_in_use(&cfg, Some(&path)),
            Some(InUse {
                program: open.join("hermes"),
                chosen: false
            })
        );
        let s = saved_hermes(&cfg, Some(&path), Some(&scratch), &mut None).unwrap();
        assert!(!s.chosen && !s.gone);
        assert_eq!(s.verdict, Verdict::NotAllowedAnyone);
        assert!(!marker.exists());
        // What the last start recorded comes first: its PATH may not be
        // the app's.
        let closed = hermes_in(&c, "closed", &marker);
        remember_started_program(&c.at(""), &closed.join("hermes"));
        assert_eq!(
            hermes_in_use(&cfg, Some(&path)).unwrap().program,
            closed.join("hermes")
        );
        // A record that is not one absolute path is not read.
        for bad in ["relative/hermes\n", "/a\n/b\n", "/no-line-break"] {
            std::fs::write(c.at(LAST_HERMES_PROGRAM), bad).unwrap();
            assert_eq!(
                hermes_in_use(&cfg, Some(&path)).unwrap().program,
                open.join("hermes"),
                "{bad:?}"
            );
        }
        // A bare `hermes_bin` is looked up as a start looks it up.
        hermes_settings(&cfg, Some(Path::new("hermes")));
        assert_eq!(
            hermes_in_use(&cfg, Some(&path)),
            Some(InUse {
                program: open.join("hermes"),
                chosen: true
            })
        );
        // Not a Hermes setup: nothing.
        std::fs::write(&cfg, "[runtime]\nkind = \"openclaw\"\n").unwrap();
        assert_eq!(hermes_in_use(&cfg, Some(&path)), None);
    }

    /// #1342: the program runs (`hermes --version`) on the first look and
    /// when it changed; the looks in between run the trust check only.
    #[cfg(unix)]
    #[test]
    fn the_program_runs_only_when_its_version_is_not_kept() {
        let c = Computer::new();
        let cfg = c.at("connector.toml");
        let scratch = c.at("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let marker = c.at("ran");
        let dir = hermes_in(&c, "env", &marker);
        hermes_settings(&cfg, Some(&dir.join("hermes")));
        let mut kept = None;
        let look = |kept: &mut Option<KeptVersion>| {
            let _ = std::fs::remove_file(&marker);
            let s = saved_hermes(&cfg, None, Some(&scratch), kept).unwrap();
            (s.verdict, marker.exists())
        };
        // First look: it runs, and its version is kept.
        assert_eq!(look(&mut kept), (Verdict::Unknown, true));
        assert!(kept.is_some());
        // Then: not run.
        assert_eq!(look(&mut kept), (Verdict::Unknown, false));
        assert_eq!(look(&mut kept), (Verdict::Unknown, false));
        // The program file changed: it runs again.
        let p = dir.join("hermes");
        let text = std::fs::read_to_string(&p).unwrap();
        std::fs::write(&p, format!("{text}# changed\n")).unwrap();
        assert_eq!(look(&mut kept), (Verdict::Unknown, true));
        assert_eq!(look(&mut kept), (Verdict::Unknown, false));
        // Its folder changed: again.
        std::fs::write(dir.join("other"), "").unwrap();
        assert_eq!(look(&mut kept), (Verdict::Unknown, true));
        // Kept version cleared (a choice): again.
        kept = None;
        assert_eq!(look(&mut kept), (Verdict::Unknown, true));
        // The environment above it opened to anyone (the program and its
        // folder unchanged, so the version is kept): the trust check alone
        // refuses it, and nothing runs.
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(c.at("env"), std::fs::Permissions::from_mode(0o777)).unwrap();
        }
        assert!(kept.is_some());
        assert_eq!(look(&mut kept), (Verdict::NotAllowedAnyone, false));
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
    }

    /// #1342: a program the person chose is judged as a NEW one: one that
    /// anyone can change is refused and never run; a release Batonly has
    /// not reviewed passes only with the opt-in; the reviewed one passes.
    #[cfg(unix)]
    #[test]
    fn a_chosen_program_is_judged_as_a_new_one() {
        use std::os::unix::fs::PermissionsExt as _;
        let c = Computer::new();
        let cfg = c.at("connector.toml");
        let config = |allow: bool| {
            std::fs::write(
                &cfg,
                format!(
                    "[runtime]\nkind = \"hermes\"\nallow_unreviewed_runtime_version = {allow}\n[runtime.model]\nprovider = \"custom\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\n[[agents]]\nid = \"research\"\n"
                ),
            )
            .unwrap();
        };
        let scratch = c.at("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let marker = c.at("ran");
        // Anyone can change it: refused, nothing run, nothing left behind.
        config(true);
        let open = hermes_in(&c, "open", &marker);
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let h = judge_chosen(&open.join("hermes"), &cfg, &scratch);
        assert_eq!(h.verdict, Verdict::NotAllowedAnyone);
        assert_eq!(h.version, None);
        assert!(!marker.exists());
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
        // A checkout that is not the reviewed commit.
        let install = c.at("install");
        std::fs::create_dir_all(&install).unwrap();
        for args in [
            &["init", "-q"][..],
            &["commit", "-q", "--allow-empty", "-m", "one"][..],
        ] {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&install)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        }
        let bin = c.at("closed/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(c.at("closed/pyvenv.cfg"), "version_info = 3.12\n").unwrap();
        let program = bin.join("hermes");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\necho 'Hermes Agent v1'\necho 'Install directory: {}'\n",
                install.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let h = judge_chosen(&program, &cfg, &scratch);
        assert_eq!(h.verdict, Verdict::UncheckedAllowed);
        assert_eq!(h.version.as_deref(), Some("Hermes-Agent-v1"));
        config(false);
        assert_eq!(
            judge_chosen(&program, &cfg, &scratch).verdict,
            Verdict::NotSupported
        );
        // No settings at all: no opt-in.
        assert_eq!(
            judge_chosen(&program, &c.at("none.toml"), &scratch).verdict,
            Verdict::NotSupported
        );
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
    }
}
