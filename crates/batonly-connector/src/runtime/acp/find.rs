//! Find the owner's installed Claude Code and Codex, and read their versions.
//!
//! The detection is deliberately only about the program on disk and its
//! version. It does not inspect or decide the owner's sign-in, credentials,
//! settings or upstream endpoint, so a later sign-in mode uses this same
//! detection unchanged.
//!
//! Claude Code installs found:
//! - the official installer's launcher at `~/.local/bin/claude` (usually a
//!   symlink into `~/.local/share/claude/versions/`);
//! - npm global installs, in `~/.local/bin`, `~/.npm-global/bin`, the
//!   Homebrew prefixes' `bin` folders (`/opt/homebrew/bin`, `/usr/local/bin`)
//!   and anywhere `claude` is on `PATH`;
//! - the older local npm install at `~/.claude/local/claude`;
//! - Homebrew casks, which link `claude` into `/opt/homebrew/bin` or
//!   `/usr/local/bin`.
//!
//! Codex installs found:
//! - the official shell installer's program under `~/.codex`:
//!   `~/.codex/bin/codex` (older layout) and the current release link
//!   `~/.codex/packages/standalone/current/bin/codex` (or its `codex`
//!   alias), and its default launcher `~/.local/bin/codex`;
//! - npm global installs, in `~/.local/bin`, `~/.npm-global/bin`, the
//!   Homebrew prefixes' `bin` folders (`/opt/homebrew/bin`, `/usr/local/bin`)
//!   and anywhere `codex` is on `PATH`;
//! - Homebrew formulas, which link `codex` into `/opt/homebrew/bin` or
//!   `/usr/local/bin`.
//!
//! Only the program paths above are looked at under `~/.codex` (the shell
//! installer's program folders); its settings, history and sign-in files are
//! never opened. A candidate whose real path is under a `.codex` folder
//! outside `bin` or `packages/standalone` is refused before it is run.
//!
//! The program on `PATH` is looked at first, then the usual places, each
//! distinct install once (by real path), up to [`MAX_INSTALLS`] per agent.
//! Each version is read with `--version` in a cleared environment with a
//! private throwaway home, config folder, cache folders and working folder
//! under `scratch`, removed afterwards: nothing of the owner's home,
//! settings or install is written or read. For Codex, `CODEX_HOME` is the
//! throwaway folder, never the owner's `~/.codex`.
//!
//! Generic discovery uses [`MIN_VERSION`] and [`MIN_CODEX_VERSION`]. Boxed
//! sharing separately requires a tested CLI banner and version.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use batonly_sandbox::boxed::{boxed_version_from_output, supports_boxed_version};
use serde::Serialize;

/// The lowest Claude Code version Batonly serves (2.1.358 was the version
/// tried).
pub const MIN_VERSION: (u32, u32, u32) = (2, 1, 358);

/// [`MIN_VERSION`] as text, for messages and tests.
pub const MIN_VERSION_TEXT: &str = "2.1.358";

/// The lowest Codex version Batonly serves (0.180.0 was the version tried;
/// the ACP bridge itself accepts 0.166.0, but Batonly supports only the
/// tried release or newer, as it does for Claude Code).
pub const MIN_CODEX_VERSION: (u32, u32, u32) = (0, 180, 0);

/// [`MIN_CODEX_VERSION`] as text, for messages and tests.
pub const MIN_CODEX_VERSION_TEXT: &str = "0.180.0";

/// The most installs listed and run together, per agent.
pub const MAX_INSTALLS: usize = 5;

/// How long all the version runs of one search may take together.
pub const SEARCH_BUDGET: Duration = Duration::from_secs(90);

/// The longest one `claude --version` run may take.
pub const VERSION_WAIT: Duration = Duration::from_secs(60);

/// The most characters kept of a version token.
const MAX_VERSION_CHARS: usize = 64;

/// Whether an install is supported, too old, or could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// A readable version at or above [`MIN_VERSION`].
    Supported,
    /// A readable version older than [`MIN_VERSION`].
    TooOld,
    /// The program could not be run, or gave no readable version.
    Unknown,
    /// The search's time ran out before this one was run.
    NotChecked,
}

/// Which agent an install belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Agent {
    /// Claude Code.
    ClaudeCode,
    /// Codex.
    Codex,
}

impl Agent {
    /// The stable kebab-case ID used by the app and the finder interface.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
        }
    }

    /// The program name looked for.
    #[must_use]
    pub const fn program_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude",
            Self::Codex => "codex",
        }
    }

    /// The minimum supported version of this agent.
    #[must_use]
    pub const fn min_version(self) -> (u32, u32, u32) {
        match self {
            Self::ClaudeCode => MIN_VERSION,
            Self::Codex => MIN_CODEX_VERSION,
        }
    }
}

/// One agent install found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Found {
    /// Which agent this install is.
    pub kind: Agent,
    /// Its folder, for the person's own screen (the app keeps the program
    /// itself). Never logged.
    pub folder: String,
    /// The program itself (the path found, before following links).
    #[serde(skip)]
    pub program: PathBuf,
    /// The version read from `<program> --version`, when readable.
    pub version: Option<String>,
    /// The generic minimum-version verdict.
    pub verdict: Verdict,
    /// Whether the same version check also matched the boxed launcher policy.
    #[serde(skip)]
    pub boxed_supported: bool,
}

/// The usual folders a person's Claude Code can be in, besides `PATH`:
/// the official installer's `~/.local/bin`, the older local install's
/// `~/.claude/local`, npm's `~/.npm-global/bin`, and Homebrew's two usual
/// prefixes (`/opt/homebrew/bin` on Apple Silicon, `/usr/local/bin` on
/// Intel; npm's default global prefix is one of these too).
#[must_use]
pub fn usual_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = home.filter(|h| h.is_absolute()) {
        out.push(home.join(".local").join("bin"));
        out.push(home.join(".claude").join("local"));
        out.push(home.join(".npm-global").join("bin"));
    }
    out.push(PathBuf::from("/opt/homebrew/bin"));
    out.push(PathBuf::from("/usr/local/bin"));
    out
}

/// The usual folders a person's Codex can be in, besides `PATH`:
/// the shell installer's program folders under `~/.codex` (`bin` in the
/// older layout, `packages/standalone/current` in the current one), its
/// default launcher folder `~/.local/bin`, npm's `~/.npm-global/bin`, and
/// Homebrew's two usual prefixes (`/opt/homebrew/bin`, `/usr/local/bin`).
///
/// Only the shell installer's program folders under `~/.codex` are listed;
/// no settings, history or sign-in folder is ever looked in.
#[must_use]
pub fn usual_codex_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = home.filter(|h| h.is_absolute()) {
        out.push(home.join(".codex").join("bin"));
        let standalone = home.join(".codex").join("packages").join("standalone");
        out.push(standalone.join("current").join("bin"));
        out.push(standalone.join("current"));
        out.push(home.join(".local").join("bin"));
        out.push(home.join(".npm-global").join("bin"));
    }
    out.push(PathBuf::from("/opt/homebrew/bin"));
    out.push(PathBuf::from("/usr/local/bin"));
    out
}

/// Whether `path` (or the real file it links to) is a safe Codex program
/// path: anywhere outside a `.codex` folder, or inside `~/.codex/bin` or
/// `~/.codex/packages/standalone`. The rest of `~/.codex` holds settings,
/// history and sign-in files and is never treated as a program.
#[must_use]
pub fn codex_program_path_allowed(path: &Path) -> bool {
    fn check(path: &Path) -> bool {
        let mut components = path.components();
        while let Some(component) = components.next() {
            let Component::Normal(name) = component else {
                continue;
            };
            if name != ".codex" {
                continue;
            }
            let next = match components.next() {
                Some(Component::Normal(name)) => name.to_str(),
                _ => None,
            };
            return match next {
                Some("bin") => true,
                Some("packages") => matches!(
                    components.next(),
                    Some(Component::Normal(name)) if name == "standalone"
                ),
                _ => false,
            };
        }
        true
    }
    if !check(path) {
        return false;
    }
    std::fs::canonicalize(path).map_or(true, |real| check(&real))
}

/// The `codex_program_dir` value for a shell-installed Codex program at
/// `program`, for the box profile: the one program folder under `~/.codex`
/// that profile must allow explicitly (`~/.codex/bin` or
/// `~/.codex/packages/standalone`), following `program`'s links when the
/// launcher sits elsewhere (such as `~/.local/bin/codex`). `None` when the
/// program is not under `~/.codex` at all.
#[must_use]
pub fn codex_program_dir(program: &Path) -> Option<PathBuf> {
    fn folder(path: &Path) -> Option<PathBuf> {
        let mut root = PathBuf::new();
        let mut components = path.components();
        while let Some(component) = components.next() {
            root.push(component.as_os_str());
            let Component::Normal(name) = component else {
                continue;
            };
            if name != ".codex" {
                continue;
            }
            return match components.next() {
                Some(Component::Normal(next)) if next == "bin" => Some(root.join(next)),
                Some(Component::Normal(next)) if next == "packages" => match components.next() {
                    Some(Component::Normal(standalone)) if standalone == "standalone" => {
                        Some(root.join(next).join(standalone))
                    }
                    _ => None,
                },
                _ => None,
            };
        }
        None
    }
    folder(program).or_else(|| {
        std::fs::canonicalize(program)
            .ok()
            .and_then(|real| folder(&real))
    })
}

/// One candidate program named `name` in `dir`, absolute, if there is one.
/// On Windows the executable extensions are tried as everywhere else.
fn candidate_named_in(dir: &Path, name: &str, allowed: fn(&Path) -> bool) -> Option<PathBuf> {
    crate::runtime::program_files(&dir.join(name))
        .into_iter()
        .find(|p| p.is_file())
        .and_then(|p| std::path::absolute(p).ok())
        .filter(|p| allowed(p))
}

fn push_unique(out: &mut Vec<PathBuf>, seen: &mut Vec<PathBuf>, program: PathBuf, max: usize) {
    if out.len() >= max {
        return;
    }
    let key = std::fs::canonicalize(&program).unwrap_or_else(|_| program.clone());
    if seen.contains(&key) {
        return;
    }
    seen.push(key);
    out.push(program);
}

/// Every distinct `claude` install to look at, in order: each absolute
/// folder on `path_env`, then each absolute folder in `dirs`, at most
/// `max`. Nothing is run. A link and its target count once.
#[must_use]
pub fn locate(path_env: Option<&OsStr>, dirs: &[PathBuf], max: usize) -> Vec<PathBuf> {
    locate_named("claude", path_env, dirs, max, |_| true)
}

/// Every distinct `codex` install to look at, like [`locate`]: candidates
/// whose real path lies in a denied part of `~/.codex` (anything outside
/// its `bin` or `packages/standalone` program folders) are left out.
#[must_use]
pub fn locate_codex(path_env: Option<&OsStr>, dirs: &[PathBuf], max: usize) -> Vec<PathBuf> {
    locate_named("codex", path_env, dirs, max, codex_program_path_allowed)
}

fn locate_named(
    name: &str,
    path_env: Option<&OsStr>,
    dirs: &[PathBuf],
    max: usize,
    allowed: fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = Vec::new();
    if let Some(path) = path_env {
        for dir in std::env::split_paths(path).filter(|d| d.is_absolute()) {
            if let Some(program) = candidate_named_in(&dir, name, allowed) {
                push_unique(&mut out, &mut seen, program, max);
            }
            if out.len() >= max {
                return out;
            }
        }
    }
    for dir in dirs.iter().filter(|d| d.is_absolute()) {
        if let Some(program) = candidate_named_in(dir, name, allowed) {
            push_unique(&mut out, &mut seen, program, max);
        }
        if out.len() >= max {
            break;
        }
    }
    out
}

/// Find and judge up to [`MAX_INSTALLS`] Claude Code installs: `claude`
/// on `path_env`, then `dirs`. Each version is read within `wait` and all
/// runs together within `budget`; one the budget does not reach is
/// [`Verdict::NotChecked`] and is not run. `scratch` holds the throwaway
/// folders, removed as each run ends.
///
/// Blocks: call it off the async runtime (the connector does it on a
/// blocking thread).
#[must_use]
pub fn find(
    path_env: Option<&OsStr>,
    dirs: &[PathBuf],
    scratch: &Path,
    budget: Duration,
    wait: Duration,
) -> Vec<Found> {
    find_agent(Agent::ClaudeCode, path_env, dirs, scratch, budget, wait)
}

/// Find and judge up to [`MAX_INSTALLS`] Codex installs: `codex` on
/// `path_env`, then `dirs` (see [`usual_codex_dirs`]). The same cleared
/// environment, throwaway folders and timeouts as [`find`] apply; the
/// owner's real `~/.codex` settings, history and sign-in are never read.
#[must_use]
pub fn find_codex(
    path_env: Option<&OsStr>,
    dirs: &[PathBuf],
    scratch: &Path,
    budget: Duration,
    wait: Duration,
) -> Vec<Found> {
    find_agent(Agent::Codex, path_env, dirs, scratch, budget, wait)
}

/// Find one agent's installs, in order.
#[must_use]
pub fn find_agent(
    agent: Agent,
    path_env: Option<&OsStr>,
    dirs: &[PathBuf],
    scratch: &Path,
    budget: Duration,
    wait: Duration,
) -> Vec<Found> {
    let places = locate_named(
        agent.program_name(),
        path_env,
        dirs,
        MAX_INSTALLS,
        match agent {
            Agent::ClaudeCode => |_| true,
            Agent::Codex => codex_program_path_allowed,
        },
    );
    judge_places(agent, places, scratch, budget, wait)
}

/// Find both Claude Code and Codex in the given folders (Claude first, then
/// Codex), sharing one `budget`. This is the finder interface setup uses so
/// both agents are seen.
#[must_use]
pub fn find_both(
    path_env: Option<&OsStr>,
    claude_dirs: &[PathBuf],
    codex_dirs: &[PathBuf],
    scratch: &Path,
    budget: Duration,
    wait: Duration,
) -> Vec<Found> {
    let started = Instant::now();
    let mut out = find_agent(
        Agent::ClaudeCode,
        path_env,
        claude_dirs,
        scratch,
        budget,
        wait,
    );
    let left = budget.saturating_sub(started.elapsed());
    out.extend(find_agent(
        Agent::Codex,
        path_env,
        codex_dirs,
        scratch,
        left,
        wait,
    ));
    out
}

/// Find both Claude Code and Codex in their usual places for `home`.
#[must_use]
pub fn find_installed(
    path_env: Option<&OsStr>,
    home: Option<&Path>,
    scratch: &Path,
    budget: Duration,
    wait: Duration,
) -> Vec<Found> {
    find_both(
        path_env,
        &usual_dirs(home),
        &usual_codex_dirs(home),
        scratch,
        budget,
        wait,
    )
}

fn judge_places(
    agent: Agent,
    places: Vec<PathBuf>,
    scratch: &Path,
    budget: Duration,
    wait: Duration,
) -> Vec<Found> {
    let started = Instant::now();
    let wait = wait.min(VERSION_WAIT);
    let mut out = Vec::with_capacity(places.len());
    for program in places {
        let left = budget.saturating_sub(started.elapsed());
        let (version, verdict, boxed_supported) = if left < Duration::from_secs(1) {
            (None, Verdict::NotChecked, false)
        } else {
            match read_version_for(agent, &program, scratch, wait.min(left)) {
                Ok((version, boxed_supported)) => {
                    let verdict = standing_for(agent, Some(&version));
                    (Some(version), verdict, boxed_supported)
                }
                Err(_) => (None, Verdict::Unknown, false),
            }
        };
        let folder = program
            .parent()
            .map(|d| {
                crate::runtime::hermes::profile::without_verbatim(d)
                    .display()
                    .to_string()
            })
            .unwrap_or_default();
        out.push(Found {
            kind: agent,
            folder,
            program,
            version,
            verdict,
            boxed_supported,
        });
    }
    out
}

/// Read `program --version` without writing anything of the owner's:
/// a cleared environment, a throwaway `HOME`, `CLAUDE_CONFIG_DIR`, XDG
/// folders, temporary folder and working folder under `scratch`, and the
/// nonessential-traffic and updater switches off. The output's version
/// token (for example `2.1.358`) is returned.
///
/// # Errors
///
/// The throwaway folder cannot be made, the program cannot run, fails or
/// times out, or prints no readable version. The message names no path of
/// the owner's.
pub fn read_version(program: &Path, scratch: &Path, wait: Duration) -> Result<String, String> {
    read_version_for(Agent::ClaudeCode, program, scratch, wait).map(|(version, _)| version)
}

/// Read `program --version` for Codex without reading or writing anything of
/// the owner's: a cleared environment, a throwaway `HOME` and `CODEX_HOME`
/// (never the owner's `~/.codex`), XDG folders, temporary folder and working
/// folder under `scratch`. The output's version token (for example
/// `0.180.0`) is returned.
///
/// # Errors
///
/// The throwaway folder cannot be made, the program cannot run, fails or
/// times out, or prints no readable version. The message names no path of
/// the owner's.
pub fn read_codex_version(
    program: &Path,
    scratch: &Path,
    wait: Duration,
) -> Result<String, String> {
    read_version_for(Agent::Codex, program, scratch, wait).map(|(version, _)| version)
}

/// Read once so generic discovery and boxed eligibility see the same output.
pub(crate) fn read_version_for(
    agent: Agent,
    program: &Path,
    scratch: &Path,
    wait: Duration,
) -> Result<(String, bool), String> {
    let name = agent.program_name();
    let dir = scratch.join(format!(
        "{name}-version-{}",
        crate::ids::new_id().replace(|c: char| !c.is_ascii_alphanumeric(), "")
    ));
    batonly_relay_client::device_dir::private_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let run = || -> Result<(String, bool), String> {
        for sub in [
            "home",
            "config",
            "work",
            "tmp",
            "xdg-config",
            "xdg-data",
            "xdg-cache",
            "xdg-state",
        ] {
            std::fs::create_dir_all(dir.join(sub))
                .map_err(|e| format!("{}: {e}", dir.join(sub).display()))?;
        }
        let mut c = std::process::Command::new(program);
        c.arg("--version")
            .env_clear()
            .env("HOME", dir.join("home"))
            .env("XDG_CONFIG_HOME", dir.join("xdg-config"))
            .env("XDG_DATA_HOME", dir.join("xdg-data"))
            .env("XDG_CACHE_HOME", dir.join("xdg-cache"))
            .env("XDG_STATE_HOME", dir.join("xdg-state"))
            .env("TMPDIR", dir.join("tmp"))
            .env("TMP", dir.join("tmp"))
            .env("TEMP", dir.join("tmp"))
            .env("LANG", "en_US.UTF-8")
            .env("TZ", "UTC")
            .env("TERM", "dumb")
            .env("NO_COLOR", "1")
            .env("DISABLE_AUTOUPDATER", "1")
            .current_dir(dir.join("work"));
        match agent {
            Agent::ClaudeCode => {
                c.env("CLAUDE_CONFIG_DIR", dir.join("config"))
                    .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
                    .env("CLAUDE_CODE_DISABLE_AUTOUPDATER", "1")
                    .env("CLAUDE_CODE_DISABLE_TELEMETRY", "1");
            }
            Agent::Codex => {
                c.env("CODEX_HOME", dir.join("config"))
                    .env("CODEX_DISABLE_NONESSENTIAL_TRAFFIC", "1")
                    .env("CODEX_DISABLE_TELEMETRY", "1")
                    .env("CODEX_DISABLE_UPDATE_CHECK", "1");
            }
        }
        set_path(&mut c, program);
        let out =
            crate::runtime::hermes::version::run_within(c, &format!("{name} --version"), wait)?;
        let version =
            parse_output(&out).ok_or_else(|| format!("{name} --version gave no version"))?;
        let boxed_supported = boxed_version_from_output(agent.id(), &out)
            .is_some_and(|v| v == version && supports_boxed_version(agent.id(), v));
        Ok((version, boxed_supported))
    };
    let out = run();
    let _ = std::fs::remove_dir_all(&dir);
    out
}

/// Give the child a safe `PATH`: its own folder first (an `env node` npm
/// launcher finds Node beside it), then the system's usual program folders.
/// No folder of the owner's home is added.
fn set_path(c: &mut std::process::Command, program: &Path) {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(parent) = program.parent() {
        dirs.push(parent.to_path_buf());
    }
    #[cfg(windows)]
    {
        if let Some(root) = std::env::var_os("SystemRoot") {
            c.env("SystemRoot", &root);
            let root = PathBuf::from(root);
            dirs.push(root.join("System32"));
            dirs.push(root);
        }
    }
    #[cfg(unix)]
    {
        for dir in [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
        ] {
            dirs.push(PathBuf::from(dir));
        }
    }
    if let Ok(path) = std::env::join_paths(dirs) {
        c.env("PATH", path);
    }
}

/// The version token in `claude --version`'s output, if readable: the
/// first token on the first line shaped like `X.Y.Z` (with an optional
/// `v` and `-`/`+` suffix), made safe and short. Control characters (an
/// escape sequence, say) make it unreadable.
#[must_use]
pub fn parse_output(text: &str) -> Option<String> {
    let line = text.lines().next()?.trim();
    if line.is_empty() || line.len() > 512 || line.chars().any(char::is_control) {
        return None;
    }
    for raw in line.split_whitespace() {
        let token = raw
            .trim_matches(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+')));
        let token = token
            .strip_prefix('v')
            .or_else(|| token.strip_prefix('V'))
            .unwrap_or(token);
        if token.len() <= MAX_VERSION_CHARS && version_number(token).is_some() {
            return Some(token.to_owned());
        }
    }
    None
}

/// `X.Y.Z` at the start of `version`, allowing a leading `v` and a suffix
/// after `-` or `+`; `None` when it is not three numeric parts.
#[must_use]
pub fn version_number(version: &str) -> Option<(u32, u32, u32)> {
    let version = version
        .strip_prefix('v')
        .or_else(|| version.strip_prefix('V'))
        .unwrap_or(version);
    let core = version.split(['-', '+']).next().unwrap_or_default();
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Whether `version` is at or above [`MIN_VERSION`]. A pre-release of the
/// minimum (`2.1.358-beta`) is older than the minimum; an unreadable one
/// is unknown.
#[must_use]
pub fn standing(version: Option<&str>) -> Verdict {
    standing_for(Agent::ClaudeCode, version)
}

/// Whether `version` is at or above [`MIN_CODEX_VERSION`]. A pre-release of
/// the minimum (`0.180.0-alpha.1`) is older than the minimum; an unreadable
/// one is unknown.
#[must_use]
pub fn standing_codex(version: Option<&str>) -> Verdict {
    standing_for(Agent::Codex, version)
}

/// Whether `version` is at or above `agent`'s minimum.
#[must_use]
pub fn standing_for(agent: Agent, version: Option<&str>) -> Verdict {
    let minimum = agent.min_version();
    let Some(version) = version else {
        return Verdict::Unknown;
    };
    let Some(number) = version_number(version) else {
        return Verdict::Unknown;
    };
    if number < minimum {
        return Verdict::TooOld;
    }
    let normalized = version
        .strip_prefix('v')
        .or_else(|| version.strip_prefix('V'))
        .unwrap_or(version);
    let prerelease = normalized
        .find(['-', '+'])
        .is_some_and(|i| normalized.as_bytes()[i] == b'-');
    if number == minimum && prerelease {
        Verdict::TooOld
    } else {
        Verdict::Supported
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn exe(path: &Path, text: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    fn tree(root: &Path) -> Vec<String> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for e in entries.flatten() {
                let p = e.path();
                let rel = p.strip_prefix(root).unwrap().display().to_string();
                out.push(rel);
                if p.is_dir() {
                    walk(root, &p, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(root, root, &mut out);
        out.sort();
        out
    }

    #[test]
    fn the_usual_places_cover_installer_npm_and_homebrew() {
        let home = if cfg!(windows) {
            Path::new(r"C:\Users\alex")
        } else {
            Path::new("/Users/alex")
        };
        assert_eq!(
            usual_dirs(Some(home)),
            vec![
                home.join(".local").join("bin"),
                home.join(".claude").join("local"),
                home.join(".npm-global").join("bin"),
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin"),
            ]
        );
        assert_eq!(
            usual_dirs(None),
            vec![
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin"),
            ]
        );
        // A relative home is not looked in.
        assert_eq!(
            usual_dirs(Some(Path::new("relative/home"))),
            vec![
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin"),
            ]
        );
    }

    #[test]
    fn the_minimum_is_2_1_358() {
        assert_eq!(version_number(MIN_VERSION_TEXT), Some(MIN_VERSION));
        assert_eq!(standing(None), Verdict::Unknown);
        for old in [
            "0.0.1",
            "1.9.9",
            "2.1.327",
            "2.1.357",
            "2.1.358-beta.1",
            "v2.1.357",
        ] {
            assert_eq!(standing(Some(old)), Verdict::TooOld, "{old}");
        }
        for ok in [
            "2.1.358",
            "2.1.359",
            "2.1.399",
            "2.2.0",
            "3.0.0",
            "v2.1.358",
            "2.1.358+build.1",
            "2.1.359-beta.1",
        ] {
            assert_eq!(standing(Some(ok)), Verdict::Supported, "{ok}");
        }
        for bad in ["", "2.1", "2.1.x", "2.1.358.1", "Claude Code", "2.1.٣٥٨"] {
            assert_eq!(standing(Some(bad)), Verdict::Unknown, "{bad}");
        }
    }

    #[test]
    fn version_output_is_parsed_safely_and_plainly() {
        assert_eq!(
            parse_output("2.1.358 (Claude Code)\n"),
            Some("2.1.358".to_owned())
        );
        assert_eq!(
            parse_output("Claude Code v2.1.358\n"),
            Some("2.1.358".to_owned())
        );
        assert_eq!(parse_output("  (2.1.358)\r\n"), Some("2.1.358".to_owned()));
        assert_eq!(parse_output(""), None);
        assert_eq!(parse_output("Claude Code\n"), None);
        assert_eq!(parse_output("2.1.358\u{1b}[31m\n"), None);
        assert_eq!(parse_output(&format!("2.1.358 {}", "x".repeat(600))), None);
        assert_eq!(parse_output(&format!("{}2.1.358\n", "x".repeat(70))), None);
    }

    #[cfg(unix)]
    #[test]
    fn finds_every_install_in_order_and_lists_several() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let scratch = root.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();

        // Official installer launcher: a symlink into versions/.
        let versioned = home.join(".local/share/claude/versions/2.1.358/claude");
        exe(&versioned, "#!/bin/sh\necho '2.1.358 (Claude Code)'\n");
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(&versioned, home.join(".local/bin/claude")).unwrap();
        // Legacy local npm install (too old).
        exe(
            &home.join(".claude/local/claude"),
            "#!/bin/sh\necho '2.1.357 (Claude Code)'\n",
        );
        // npm global install.
        exe(
            &home.join(".npm-global/bin/claude"),
            "#!/bin/sh\necho '2.1.360 (Claude Code)'\n",
        );
        // PATH install first.
        let path_bin = root.path().join("path-bin");
        let path_program = path_bin.join("claude");
        exe(&path_program, "#!/bin/sh\necho '2.1.359 (Claude Code)'\n");
        // The usual places this computer has, without the machine's own
        // `/usr/local/bin`: a Homebrew layout has its own test below.
        let dirs = vec![
            home.join(".local/bin"),
            home.join(".claude/local"),
            home.join(".npm-global/bin"),
        ];
        let path_env = std::ffi::OsString::from(path_bin.as_os_str());
        let found = find(
            Some(&path_env),
            &dirs,
            &scratch,
            SEARCH_BUDGET,
            Duration::from_secs(10),
        );
        assert_eq!(found.len(), 4, "{found:?}");
        assert_eq!(
            found.iter().map(|f| f.boxed_supported).collect::<Vec<_>>(),
            [false, true, false, false]
        );
        assert_eq!(found[0].program, path_program);
        assert_eq!(found[0].version.as_deref(), Some("2.1.359"));
        assert_eq!(found[0].verdict, Verdict::Supported);
        assert_eq!(found[1].program, home.join(".local/bin/claude"));
        assert_eq!(found[1].version.as_deref(), Some("2.1.358"));
        assert_eq!(found[1].verdict, Verdict::Supported);
        assert!(
            found[1].folder.ends_with(".local/bin"),
            "{}",
            found[1].folder
        );
        assert_eq!(found[2].program, home.join(".claude/local/claude"));
        assert_eq!(found[2].version.as_deref(), Some("2.1.357"));
        assert_eq!(found[2].verdict, Verdict::TooOld);
        assert_eq!(found[3].program, home.join(".npm-global/bin/claude"));
        assert_eq!(found[3].version.as_deref(), Some("2.1.360"));
        assert_eq!(found[3].verdict, Verdict::Supported);
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn finds_a_homebrew_layout_and_counts_a_link_and_its_target_once() {
        let root = tempfile::tempdir().unwrap();
        let scratch = root.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let brew = root.path().join("opt/homebrew/bin");
        let cellar = root
            .path()
            .join("opt/homebrew/Caskroom/claude-code/2.1.358/claude");
        exe(&cellar, "#!/bin/sh\necho '2.1.358 (Claude Code)'\n");
        std::fs::create_dir_all(&brew).unwrap();
        std::os::unix::fs::symlink(&cellar, brew.join("claude")).unwrap();
        // The same target in a second usual place is one install.
        let other = root.path().join("usr/local/bin");
        std::fs::create_dir_all(&other).unwrap();
        std::os::unix::fs::symlink(&cellar, other.join("claude")).unwrap();
        let found = find(
            None,
            &[brew.clone(), other],
            &scratch,
            SEARCH_BUDGET,
            Duration::from_secs(10),
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].program, brew.join("claude"));
        assert_eq!(found[0].version.as_deref(), Some("2.1.358"));
        assert_eq!(found[0].verdict, Verdict::Supported);
    }

    #[cfg(unix)]
    #[test]
    fn reads_an_npm_node_script_with_node_beside_it() {
        let root = tempfile::tempdir().unwrap();
        let scratch = root.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let bin = root.path().join("npm/bin");
        exe(&bin.join("claude"), "#!/usr/bin/env node\n");
        // Only beside the launcher, not on the connector's own process PATH.
        exe(
            &bin.join("node"),
            "#!/bin/sh\nif [ \"$2\" = --version ]; then echo '2.1.358 (Claude Code)'; else exit 2; fi\n",
        );
        let found = find(
            None,
            std::slice::from_ref(&bin),
            &scratch,
            SEARCH_BUDGET,
            Duration::from_secs(10),
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].version.as_deref(), Some("2.1.358"));
        assert_eq!(found[0].verdict, Verdict::Supported);
    }

    #[cfg(unix)]
    #[test]
    fn reading_the_version_writes_nothing_of_the_owners_and_clears_the_environment() {
        let root = tempfile::tempdir().unwrap();
        let owner = root.path().join("owner");
        let scratch = root.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let install = owner.join(".local/bin/claude");
        let owner_home = owner.display().to_string();
        let owner_config = owner.join(".claude").display().to_string();
        exe(
            &install,
            &format!(
                "#!/bin/sh\n[ \"$HOME\" != '{owner_home}' ] || exit 20\n[ -n \"$CLAUDE_CONFIG_DIR\" ] && [ \"$CLAUDE_CONFIG_DIR\" != '{owner_config}' ] || exit 21\n[ \"$CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC\" = 1 ] || exit 22\n[ \"$DISABLE_AUTOUPDATER\" = 1 ] || exit 23\n[ \"$XDG_CONFIG_HOME\" != '{owner_home}/.config' ] || exit 24\ntouch \"$HOME/wrote-home\" || exit 25\ntouch \"$CLAUDE_CONFIG_DIR/wrote-config\" || exit 26\necho '2.1.358 (Claude Code)'\n"
            ),
        );
        // Planted files of the owner, including settings and a sentinel
        // under the install folder: none may be touched.
        std::fs::create_dir_all(owner.join(".claude")).unwrap();
        std::fs::write(owner.join(".claude/settings.json"), "{}").unwrap();
        std::fs::write(owner.join(".claude.json"), "{}").unwrap();
        std::fs::write(owner.join(".local/bin/sentinel"), "keep").unwrap();
        let before = tree(&owner);
        let found = find(
            None,
            &[owner.join(".local/bin")],
            &scratch,
            SEARCH_BUDGET,
            Duration::from_secs(10),
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].version.as_deref(), Some("2.1.358"));
        assert_eq!(found[0].verdict, Verdict::Supported);
        assert_eq!(
            tree(&owner),
            before,
            "something in the owner's home changed"
        );
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
    }

    #[test]
    fn the_usual_places_cover_codex_shell_installer_npm_and_homebrew() {
        let home = if cfg!(windows) {
            Path::new(r"C:\Users\alex")
        } else {
            Path::new("/Users/alex")
        };
        let standalone = home.join(".codex").join("packages").join("standalone");
        assert_eq!(
            usual_codex_dirs(Some(home)),
            vec![
                home.join(".codex").join("bin"),
                standalone.join("current").join("bin"),
                standalone.join("current"),
                home.join(".local").join("bin"),
                home.join(".npm-global").join("bin"),
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin"),
            ]
        );
        assert_eq!(
            usual_codex_dirs(None),
            vec![
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin"),
            ]
        );
        assert_eq!(
            usual_codex_dirs(Some(Path::new("relative/home"))),
            vec![
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin"),
            ]
        );
    }

    #[test]
    fn the_codex_minimum_is_0_180_0() {
        assert_eq!(
            version_number(MIN_CODEX_VERSION_TEXT),
            Some(MIN_CODEX_VERSION)
        );
        assert_eq!(standing_codex(None), Verdict::Unknown);
        for old in [
            "0.0.1",
            "0.166.0",
            "0.179.9",
            "0.180.0-alpha.1",
            "0.180.0-beta.1",
            "v0.179.9",
        ] {
            assert_eq!(standing_codex(Some(old)), Verdict::TooOld, "{old}");
        }
        for ok in [
            "0.180.0",
            "0.180.1",
            "0.181.0",
            "1.0.0",
            "v0.180.0",
            "0.180.0+build.1",
            "0.180.1-beta.1",
        ] {
            assert_eq!(standing_codex(Some(ok)), Verdict::Supported, "{ok}");
        }
        for bad in ["", "0.180", "0.180.x", "0.180.0.1", "Codex", "0.180.٣"] {
            assert_eq!(standing_codex(Some(bad)), Verdict::Unknown, "{bad}");
        }
        assert_eq!(Agent::ClaudeCode.id(), "claude-code");
        assert_eq!(Agent::Codex.id(), "codex");
    }

    #[test]
    fn codex_version_output_is_parsed_safely() {
        assert_eq!(
            parse_output("codex-cli 0.180.0\n"),
            Some("0.180.0".to_owned())
        );
        assert_eq!(parse_output("codex 0.181.1\n"), Some("0.181.1".to_owned()));
        assert_eq!(parse_output("Codex\n"), None);
        assert_eq!(parse_output("0.180.0\u{1b}[31m\n"), None);
    }

    #[cfg(unix)]
    #[test]
    fn codex_shell_installer_program_is_found_and_config_is_not_read() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let scratch = root.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let release = home.join(".codex/packages/standalone/releases/0.180.0");
        let real = release.join("bin/codex");
        exe(&real, "#!/bin/sh\necho 'codex-cli 0.180.0'\n");
        std::fs::create_dir_all(home.join(".codex/packages/standalone")).unwrap();
        std::os::unix::fs::symlink(
            "releases/0.180.0",
            home.join(".codex/packages/standalone/current"),
        )
        .unwrap();
        std::os::unix::fs::symlink("bin/codex", release.join("codex")).unwrap();
        // The shell installer's default launcher sits in ~/.local/bin.
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(
            home.join(".codex/packages/standalone/current/bin/codex"),
            home.join(".local/bin/codex"),
        )
        .unwrap();
        // Planted owner secrets beside the program: unreadable and never read.
        let auth = home.join(".codex/auth.json");
        let config = home.join(".codex/config.toml");
        let history = home.join(".codex/sessions/2026/old.jsonl");
        std::fs::create_dir_all(history.parent().unwrap()).unwrap();
        std::fs::write(&auth, "secret-token").unwrap();
        std::fs::write(&config, "model = \"x\"").unwrap();
        std::fs::write(&history, "history").unwrap();
        for p in [&auth, &config, &history] {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        let before = tree(&home);
        let dirs: Vec<_> = usual_codex_dirs(Some(&home))
            .into_iter()
            .filter(|d| d.starts_with(root.path()))
            .collect();
        let found = find_codex(
            None,
            &dirs,
            &scratch,
            SEARCH_BUDGET,
            Duration::from_secs(10),
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].kind, Agent::Codex);
        assert_eq!(
            found[0].program,
            home.join(".codex/packages/standalone/current/bin/codex")
        );
        assert_eq!(found[0].version.as_deref(), Some("0.180.0"));
        assert_eq!(found[0].verdict, Verdict::Supported);
        assert_eq!(
            codex_program_dir(&found[0].program),
            Some(home.join(".codex/packages/standalone"))
        );
        assert_eq!(tree(&home), before, "the owner's .codex changed");
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
        // The same program through the launcher link has the same profile folder.
        let canonical_home = std::fs::canonicalize(&home).unwrap();
        assert_eq!(
            codex_program_dir(&home.join(".local/bin/codex")),
            Some(canonical_home.join(".codex/packages/standalone"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn codex_old_shell_layout_legacy_path_is_found() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let scratch = root.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let real = home.join(".codex/packages/standalone/releases/0.180.0/bin/codex");
        exe(&real, "#!/bin/sh\necho 'codex-cli 0.180.0'\n");
        std::fs::create_dir_all(home.join(".codex/bin")).unwrap();
        std::os::unix::fs::symlink(&real, home.join(".codex/bin/codex")).unwrap();
        let dirs: Vec<_> = usual_codex_dirs(Some(&home))
            .into_iter()
            .filter(|d| d.starts_with(root.path()))
            .collect();
        let found = find_codex(
            None,
            &dirs,
            &scratch,
            SEARCH_BUDGET,
            Duration::from_secs(10),
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].program, home.join(".codex/bin/codex"));
        assert_eq!(found[0].version.as_deref(), Some("0.180.0"));
        assert_eq!(found[0].verdict, Verdict::Supported);
        assert_eq!(
            codex_program_dir(&found[0].program),
            Some(home.join(".codex/bin"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn codex_finds_npm_homebrew_and_reports_old_versions() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let scratch = root.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        // npm global layout: bin/codex -> @openai/codex/bin/codex.js (env node).
        let prefix = home.join(".npm-global");
        let pkg = prefix.join("lib/node_modules/@openai/codex");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(
            pkg.join("package.json"),
            r#"{"name":"@openai/codex","version":"0.180.1"}"#,
        )
        .unwrap();
        exe(&pkg.join("bin/codex.js"), "#!/usr/bin/env node\n");
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::os::unix::fs::symlink(
            "../lib/node_modules/@openai/codex/bin/codex.js",
            prefix.join("bin/codex"),
        )
        .unwrap();
        exe(
            &prefix.join("bin/node"),
            "#!/bin/sh\nif [ \"$2\" = --version ]; then echo 'codex-cli 0.180.1'; else exit 2; fi\n",
        );
        // Homebrew cellar layout.
        let brew = root.path().join("opt/homebrew/bin");
        let cellar = root
            .path()
            .join("opt/homebrew/Cellar/codex/0.181.0/bin/codex");
        exe(&cellar, "#!/bin/sh\necho 'codex-cli 0.181.0'\n");
        std::fs::create_dir_all(&brew).unwrap();
        std::os::unix::fs::symlink(&cellar, brew.join("codex")).unwrap();
        // A too-old install.
        let old = root.path().join("old/bin/codex");
        exe(&old, "#!/bin/sh\necho 'codex-cli 0.179.9'\n");
        let dirs = vec![
            home.join(".npm-global/bin"),
            brew.clone(),
            old.parent().unwrap().to_path_buf(),
        ];
        let found = find_codex(
            None,
            &dirs,
            &scratch,
            SEARCH_BUDGET,
            Duration::from_secs(10),
        );
        assert_eq!(found.len(), 3, "{found:?}");
        assert_eq!(found[0].program, home.join(".npm-global/bin/codex"));
        assert_eq!(found[0].version.as_deref(), Some("0.180.1"));
        assert_eq!(found[0].verdict, Verdict::Supported);
        assert_eq!(found[1].program, brew.join("codex"));
        assert_eq!(found[1].version.as_deref(), Some("0.181.0"));
        assert_eq!(found[1].verdict, Verdict::Supported);
        assert_eq!(found[2].program, old);
        assert_eq!(found[2].version.as_deref(), Some("0.179.9"));
        assert_eq!(found[2].verdict, Verdict::TooOld);
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    #[allow(clippy::too_many_lines)]
    fn codex_version_read_uses_a_private_home_and_a_cleared_environment() {
        let root = tempfile::tempdir().unwrap();
        let owner = root.path().join("owner");
        let scratch = root.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let program = owner.join(".codex/bin/codex");
        let seen = root.path().join("seen-env");
        let owner_home = owner.display().to_string();
        let owner_codex = owner.join(".codex").display().to_string();
        exe(
            &program,
            &format!(
                "#!/bin/sh\n[ \"$HOME\" != '{owner_home}' ] || exit 20\n[ -n \"$CODEX_HOME\" ] && [ \"$CODEX_HOME\" != '{owner_codex}' ] || exit 21\n[ \"$CODEX_DISABLE_NONESSENTIAL_TRAFFIC\" = 1 ] || exit 22\n[ \"$CODEX_DISABLE_TELEMETRY\" = 1 ] || exit 23\n[ \"$CODEX_DISABLE_UPDATE_CHECK\" = 1 ] || exit 24\n[ \"$DISABLE_AUTOUPDATER\" = 1 ] || exit 25\n[ -z \"$CLAUDE_CONFIG_DIR\" ] || exit 26\nenv | sort > '{seen}'\ntouch \"$HOME/wrote-home\" || exit 27\ntouch \"$CODEX_HOME/wrote-config\" || exit 28\necho 'codex-cli 0.180.0'\n",
                seen = seen.display(),
            ),
        );
        std::fs::create_dir_all(owner.join(".codex")).unwrap();
        std::fs::write(owner.join(".codex/config.toml"), "keep").unwrap();
        std::fs::write(owner.join(".codex/auth.json"), "keep").unwrap();
        let before = tree(&owner);
        let found = find_codex(
            None,
            &[owner.join(".codex/bin")],
            &scratch,
            SEARCH_BUDGET,
            Duration::from_secs(10),
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].version.as_deref(), Some("0.180.0"));
        assert_eq!(found[0].verdict, Verdict::Supported);
        assert_eq!(tree(&owner), before, "the owner's .codex changed");
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
        let env = std::fs::read_to_string(&seen).unwrap();
        let names: Vec<&str> = env
            .lines()
            .filter_map(|line| line.split_once('=').map(|(k, _)| k))
            .collect();
        for key in [
            "HOME",
            "CODEX_HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
            "XDG_STATE_HOME",
            "TMPDIR",
            "TMP",
            "TEMP",
            "LANG",
            "TZ",
            "TERM",
            "NO_COLOR",
            "DISABLE_AUTOUPDATER",
            "CODEX_DISABLE_NONESSENTIAL_TRAFFIC",
            "CODEX_DISABLE_TELEMETRY",
            "CODEX_DISABLE_UPDATE_CHECK",
            "PATH",
        ] {
            assert!(names.contains(&key), "missing {key} in {names:?}");
        }
        // Only the cleared, named environment (plus what /bin/sh itself adds).
        for name in &names {
            assert!(
                matches!(
                    *name,
                    "HOME"
                        | "CODEX_HOME"
                        | "XDG_CONFIG_HOME"
                        | "XDG_DATA_HOME"
                        | "XDG_CACHE_HOME"
                        | "XDG_STATE_HOME"
                        | "TMPDIR"
                        | "TMP"
                        | "TEMP"
                        | "LANG"
                        | "TZ"
                        | "TERM"
                        | "NO_COLOR"
                        | "DISABLE_AUTOUPDATER"
                        | "CODEX_DISABLE_NONESSENTIAL_TRAFFIC"
                        | "CODEX_DISABLE_TELEMETRY"
                        | "CODEX_DISABLE_UPDATE_CHECK"
                        | "PATH"
                        | "PWD"
                        | "SHLVL"
                        | "_"
                        | "OLDPWD"
                ),
                "unexpected inherited environment variable {name}"
            );
        }
        let codex_home = env
            .lines()
            .find_map(|line| line.strip_prefix("CODEX_HOME="))
            .expect("CODEX_HOME");
        assert!(
            codex_home.starts_with(&scratch.display().to_string()),
            "{env}"
        );
        assert_ne!(codex_home, owner.join(".codex").display().to_string());
        let home_value = env
            .lines()
            .find_map(|line| line.strip_prefix("HOME="))
            .expect("HOME");
        assert!(
            home_value.starts_with(&scratch.display().to_string()),
            "{env}"
        );
        assert_ne!(home_value, owner.display().to_string());
    }

    #[cfg(unix)]
    #[test]
    fn codex_hostile_paths_and_symlinks_are_not_treated_as_programs() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let scratch = root.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let marker = root.path().join("ran");
        let secret_script = format!(
            "#!/bin/sh\ntouch '{}'\necho 'codex-cli 0.180.0'\n",
            marker.display()
        );
        // A link in the program folder pointing at the owner's sign-in/config.
        std::fs::create_dir_all(home.join(".codex/bin")).unwrap();
        exe(&home.join(".codex/auth.json"), &secret_script);
        std::os::unix::fs::symlink(home.join(".codex/auth.json"), home.join(".codex/bin/codex"))
            .unwrap();
        // A launcher link outside ~/.codex pointing into its private files.
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        exe(&home.join(".codex/config.toml"), &secret_script);
        std::os::unix::fs::symlink(
            home.join(".codex/config.toml"),
            home.join(".local/bin/codex"),
        )
        .unwrap();
        // Directory, dangling link and loop are not files.
        std::fs::create_dir_all(home.join(".npm-global/bin/codex")).unwrap();
        std::os::unix::fs::symlink(
            home.join("missing-codex"),
            home.join(".codex/packages-target"),
        )
        .unwrap();
        let loop_dir = home.join(".codex/loop");
        std::fs::create_dir_all(&loop_dir).unwrap();
        std::os::unix::fs::symlink(loop_dir.join("b"), loop_dir.join("codex")).unwrap();
        std::os::unix::fs::symlink(loop_dir.join("codex"), loop_dir.join("b")).unwrap();
        let dirs: Vec<_> = usual_codex_dirs(Some(&home))
            .into_iter()
            .filter(|d| d.starts_with(root.path()))
            .collect();
        assert_eq!(
            locate_codex(None, &dirs, MAX_INSTALLS),
            Vec::<PathBuf>::new()
        );
        assert_eq!(
            find_codex(
                None,
                &dirs,
                &scratch,
                SEARCH_BUDGET,
                Duration::from_secs(10)
            ),
            Vec::<Found>::new()
        );
        assert!(!marker.exists(), "a config/sign-in file was run");
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
        assert!(!codex_program_path_allowed(&home.join(".codex/auth.json")));
        assert!(!codex_program_path_allowed(&home.join(".codex/sessions/a")));
        assert!(!codex_program_path_allowed(&home.join(".codex/bin/codex")));
        let ok = home.join(".codex/bin/codex-ok");
        exe(&ok, "#!/bin/sh\necho 'codex-cli 0.180.0'\n");
        assert!(codex_program_path_allowed(&ok));
        assert!(codex_program_path_allowed(
            &home.join(".codex/packages/standalone/current/bin/codex")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn codex_hanging_program_times_out_and_a_zero_budget_is_not_checked() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let scratch = root.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let bin = home.join(".codex/bin");
        // Hanging `codex --version` is killed at the wait and unknown.
        exe(&bin.join("codex"), "#!/bin/sh\nexec sleep 30\n");
        let started = Instant::now();
        let found = find_codex(
            None,
            std::slice::from_ref(&bin),
            &scratch,
            SEARCH_BUDGET,
            Duration::from_millis(300),
        );
        assert_eq!(
            (found[0].version.as_deref(), found[0].verdict),
            (None, Verdict::Unknown)
        );
        assert!(started.elapsed() < Duration::from_secs(20));
        // No budget: listed, not run.
        let marker = root.path().join("ran");
        exe(
            &bin.join("codex"),
            &format!(
                "#!/bin/sh\ntouch '{}'\necho 'codex-cli 0.180.0'\n",
                marker.display()
            ),
        );
        let found = find_codex(
            None,
            std::slice::from_ref(&bin),
            &scratch,
            Duration::ZERO,
            Duration::from_secs(10),
        );
        assert_eq!(
            (
                found[0].version.as_deref(),
                found[0].verdict,
                found[0].boxed_supported
            ),
            (None, Verdict::NotChecked, false)
        );
        assert!(!marker.exists());
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn find_both_lists_claude_and_codex_installs() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let scratch = root.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let claude = home.join(".local/bin/claude");
        exe(&claude, "#!/bin/sh\necho '2.1.358 (Claude Code)'\n");
        let codex = home.join(".codex/bin/codex");
        exe(&codex, "#!/bin/sh\necho 'codex-cli 0.180.0'\n");
        let claude_dir = claude.parent().unwrap().to_path_buf();
        let codex_dir = codex.parent().unwrap().to_path_buf();
        let found = find_both(
            None,
            std::slice::from_ref(&claude_dir),
            std::slice::from_ref(&codex_dir),
            &scratch,
            SEARCH_BUDGET,
            Duration::from_secs(10),
        );
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].kind, Agent::ClaudeCode);
        assert_eq!(found[0].version.as_deref(), Some("2.1.358"));
        assert_eq!(found[1].kind, Agent::Codex);
        assert_eq!(found[1].version.as_deref(), Some("0.180.0"));
        assert!(found.iter().all(|f| f.verdict == Verdict::Supported));
    }

    #[cfg(unix)]
    #[test]
    fn failing_and_hanging_programs_are_unknown_and_a_zero_budget_is_not_checked() {
        let root = tempfile::tempdir().unwrap();
        let scratch = root.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let bin = root.path().join("bin");
        exe(&bin.join("claude"), "#!/bin/sh\nexit 3\n");
        let found = find(
            None,
            std::slice::from_ref(&bin),
            &scratch,
            SEARCH_BUDGET,
            Duration::from_secs(10),
        );
        assert_eq!(
            (found[0].version.as_deref(), found[0].verdict),
            (None, Verdict::Unknown)
        );
        // Hanging.
        exe(&bin.join("claude"), "#!/bin/sh\nexec sleep 30\n");
        let started = Instant::now();
        let found = find(
            None,
            std::slice::from_ref(&bin),
            &scratch,
            SEARCH_BUDGET,
            Duration::from_millis(300),
        );
        assert_eq!(
            (found[0].version.as_deref(), found[0].verdict),
            (None, Verdict::Unknown)
        );
        assert!(started.elapsed() < Duration::from_secs(20));
        // No budget: listed, not run.
        let marker = root.path().join("ran");
        exe(
            &bin.join("claude"),
            &format!("#!/bin/sh\ntouch '{}'\necho 2.1.358\n", marker.display()),
        );
        let found = find(
            None,
            std::slice::from_ref(&bin),
            &scratch,
            Duration::ZERO,
            Duration::from_secs(10),
        );
        assert_eq!(
            (
                found[0].version.as_deref(),
                found[0].verdict,
                found[0].boxed_supported
            ),
            (None, Verdict::NotChecked, false)
        );
        assert!(!marker.exists());
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
    }
}
