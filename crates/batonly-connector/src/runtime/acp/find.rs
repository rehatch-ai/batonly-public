//! Find the owner's installed Claude Code and read its version.
//!
//! The detection is deliberately only about the program on disk and its
//! version. It does not inspect or decide the owner's sign-in, credentials,
//! settings or upstream endpoint, so a later sign-in mode uses this same
//! detection unchanged.
//!
//! Installs found:
//! - the official installer's launcher at `~/.local/bin/claude` (usually a
//!   symlink into `~/.local/share/claude/versions/`);
//! - npm global installs, in `~/.local/bin`, `~/.npm-global/bin`, the
//!   Homebrew prefixes' `bin` folders (`/opt/homebrew/bin`, `/usr/local/bin`)
//!   and anywhere `claude` is on `PATH`;
//! - the older local npm install at `~/.claude/local/claude`;
//! - Homebrew casks, which link `claude` into `/opt/homebrew/bin` or
//!   `/usr/local/bin`.
//!
//! The program on `PATH` is looked at first, then the usual places, each
//! distinct install once (by real path), up to [`MAX_INSTALLS`]. Each
//! version is read with `claude --version` in a cleared environment with a
//! private throwaway home, config folder, cache folders and working folder
//! under `scratch`, removed afterwards: nothing of the owner's home,
//! settings or install is written.
//!
//! Any version at or above [`MIN_VERSION`] is supported; an older or
//! unreadable one is not.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;

/// The lowest Claude Code version Batonly serves (2.1.358 was the version
/// tried).
pub const MIN_VERSION: (u32, u32, u32) = (2, 1, 358);

/// [`MIN_VERSION`] as text, for messages and tests.
pub const MIN_VERSION_TEXT: &str = "2.1.358";

/// The most installs listed and run together.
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

/// One Claude Code install found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Found {
    /// Its folder, for the person's own screen (the app keeps the program
    /// itself). Never logged.
    pub folder: String,
    /// The program itself (the path found, before following links).
    #[serde(skip)]
    pub program: PathBuf,
    /// The version read from `claude --version`, when readable.
    pub version: Option<String>,
    /// Whether Batonly serves this install.
    pub verdict: Verdict,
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

/// One candidate program in `dir`, absolute, if there is one. On Windows
/// the executable extensions are tried as everywhere else; macOS and Linux
/// use `claude`.
fn candidate_in(dir: &Path) -> Option<PathBuf> {
    crate::runtime::program_files(&dir.join("claude"))
        .into_iter()
        .find(|p| p.is_file())
        .and_then(|p| std::path::absolute(p).ok())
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
    let mut out = Vec::new();
    let mut seen = Vec::new();
    if let Some(path) = path_env {
        for dir in std::env::split_paths(path).filter(|d| d.is_absolute()) {
            if let Some(program) = candidate_in(&dir) {
                push_unique(&mut out, &mut seen, program, max);
            }
            if out.len() >= max {
                return out;
            }
        }
    }
    for dir in dirs.iter().filter(|d| d.is_absolute()) {
        if let Some(program) = candidate_in(dir) {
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
    let places = locate(path_env, dirs, MAX_INSTALLS);
    let started = Instant::now();
    let wait = wait.min(VERSION_WAIT);
    let mut out = Vec::with_capacity(places.len());
    for program in places {
        let left = budget.saturating_sub(started.elapsed());
        let (version, verdict) = if left < Duration::from_secs(1) {
            (None, Verdict::NotChecked)
        } else {
            match read_version(&program, scratch, wait.min(left)) {
                Ok(version) => {
                    let verdict = standing(Some(&version));
                    (Some(version), verdict)
                }
                Err(_) => (None, Verdict::Unknown),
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
            folder,
            program,
            version,
            verdict,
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
    let dir = scratch.join(format!(
        "claude-version-{}",
        crate::ids::new_id().replace(|c: char| !c.is_ascii_alphanumeric(), "")
    ));
    batonly_relay_client::device_dir::private_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let run = || -> Result<String, String> {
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
            .env("CLAUDE_CONFIG_DIR", dir.join("config"))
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
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .env("DISABLE_AUTOUPDATER", "1")
            .env("CLAUDE_CODE_DISABLE_AUTOUPDATER", "1")
            .env("CLAUDE_CODE_DISABLE_TELEMETRY", "1")
            .current_dir(dir.join("work"));
        set_path(&mut c, program);
        let out = crate::runtime::hermes::version::run_within(c, "claude --version", wait)?;
        parse_output(&out).ok_or_else(|| "claude --version gave no version".to_owned())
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
    let Some(version) = version else {
        return Verdict::Unknown;
    };
    let Some(number) = version_number(version) else {
        return Verdict::Unknown;
    };
    if number < MIN_VERSION {
        return Verdict::TooOld;
    }
    let normalized = version
        .strip_prefix('v')
        .or_else(|| version.strip_prefix('V'))
        .unwrap_or(version);
    let prerelease = normalized
        .find(['-', '+'])
        .is_some_and(|i| normalized.as_bytes()[i] == b'-');
    if number == MIN_VERSION && prerelease {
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
            (found[0].version.as_deref(), found[0].verdict),
            (None, Verdict::NotChecked)
        );
        assert!(!marker.exists());
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
    }
}
