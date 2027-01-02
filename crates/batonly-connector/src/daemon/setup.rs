//! `batonly connector init`: find the runtime's own config the way the
//! runtime finds it, and write a `connector.toml` that starts (#394).
//!
//! OpenClaw (2026.11.3, `src/config/paths.ts`, `state-dir.ts`,
//! `infra/home-dir.ts`, `cli/profile.ts`) resolves its config file as:
//!
//! 1. `$OPENCLAW_CONFIG_PATH` (a leading `~` is the effective home);
//! 2. else `<state dir>/openclaw.json`, where the state directory is
//!    `$OPENCLAW_STATE_DIR` (same `~` rule), else `<home>/.openclaw`;
//!
//! and the effective home is `$OPENCLAW_HOME` (a leading `~` is the OS
//! home), else `$HOME`, else `$USERPROFILE`, else the account's home
//! (`os.homedir()`). Those three home variables count as unset when blank,
//! `undefined` or `null` (`normalizeHomeDirValue`); the `OPENCLAW_*` path,
//! port and profile variables are only trimmed. Relative paths are taken
//! against the current directory.
//!
//! The gateway port (`resolveGatewayPort`) is `$OPENCLAW_GATEWAY_PORT`,
//! else `gateway.port` in the config, else (with `$OPENCLAW_PROFILE` naming
//! a profile other than `default`) a port derived from the profile name,
//! else 18789. `openclaw --profile <p>` (and `--dev`, profile `dev`) sets
//! `OPENCLAW_PROFILE`, a state directory `<home>/.openclaw-<p>` and its
//! `openclaw.json` for that one process, and `--dev` also sets
//! `OPENCLAW_GATEWAY_PORT=19001` (`applyCliProfileEnv`). None of that is
//! visible here, so a state directory named `<home>/.openclaw-<p>` is taken
//! as that profile's, for the port.
//!
//! Only `openclaw.json` itself is read: `$include` files and `${VAR}`
//! substitutions in it are not followed, so a `gateway.port` set there is
//! missed (`connector doctor` then reports a gateway that does not answer).
//!
//! The connector itself never guesses ([`super::config`] takes the path
//! from `connector.toml` or `$OPENCLAW_CONFIG_PATH`): `init` writes what
//! it found, explicitly, for B to see.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// OpenClaw's default gateway port (`DEFAULT_GATEWAY_PORT`).
pub const OPENCLAW_DEFAULT_PORT: u16 = 18_789;

/// The port `openclaw --dev` gives its gateway.
pub const OPENCLAW_DEV_PORT: u16 = 19_001;

/// What the lookup sees of the process: its environment (read as OpenClaw
/// reads `process.env`), current directory and account home.
pub struct Lookup<'a> {
    /// An environment variable.
    pub env: &'a dyn Fn(&str) -> Option<OsString>,
    /// Relative paths are taken against this.
    pub cwd: &'a Path,
    /// The account's home when no variable names one (`os.homedir()`).
    pub os_homedir: Option<PathBuf>,
}

impl std::fmt::Debug for Lookup<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lookup")
            .field("cwd", &self.cwd)
            .finish_non_exhaustive()
    }
}

/// Paths B passed to `init`, which win over the lookup.
#[derive(Debug, Clone, Copy, Default)]
pub struct Overrides<'a> {
    /// `--config-path`: OpenClaw's `openclaw.json`.
    pub config_path: Option<&'a Path>,
    /// `--state-dir`: OpenClaw's state directory.
    pub state_dir: Option<&'a Path>,
}

/// Where OpenClaw keeps its config for this environment, as `init` found
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenClawSetup {
    /// The `openclaw.json` OpenClaw would use (absolute).
    pub config_path: PathBuf,
    /// Its state directory (absolute), passed to the CLI as
    /// `OPENCLAW_STATE_DIR`; `None` when there is no home to put the
    /// default under.
    pub state_dir: Option<PathBuf>,
    /// Which rule chose `config_path`.
    pub config_source: &'static str,
    /// Which rule chose `state_dir`.
    pub state_source: &'static str,
    /// The OpenClaw profile whose folder `state_dir` is, if any.
    pub profile: Option<String>,
    /// Whether `config_path` is a file.
    pub exists: bool,
    /// `http://127.0.0.1:<port>`.
    pub gateway_url: String,
    /// Which rule chose the port.
    pub port_source: &'static str,
    /// The file exists but its port could not be read (unreadable, not
    /// JSON5): the port comes from the other rules.
    pub problem: Option<String>,
}

/// An `OPENCLAW_*` path, port or profile variable: trimmed, unset when
/// empty (`?.trim()`).
fn trimmed(value: Option<OsString>) -> Option<String> {
    let v = value?.to_string_lossy().trim().to_owned();
    (!v.is_empty()).then_some(v)
}

/// A home variable (`normalizeHomeDirValue`): trimmed, unset when empty,
/// `undefined` or `null`.
fn home_value(value: Option<OsString>) -> Option<String> {
    trimmed(value).filter(|v| v != "undefined" && v != "null")
}

/// The OS home: `$HOME`, else `$USERPROFILE`, else the account's.
fn os_home(l: &Lookup<'_>) -> Option<String> {
    home_value((l.env)("HOME"))
        .or_else(|| home_value((l.env)("USERPROFILE")))
        .or_else(|| home_value(l.os_homedir.as_ref().map(|h| h.as_os_str().to_os_string())))
}

/// `~`, `~/x` or `~\x` with `~` replaced by `home`; anything else as is.
fn expand_tilde(input: &str, home: Option<&str>) -> Option<String> {
    let Some(rest) = input.strip_prefix('~') else {
        return Some(input.to_owned());
    };
    if !(rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\')) {
        return Some(input.to_owned());
    }
    Some(format!("{}{rest}", home?))
}

/// `p` made absolute against `cwd` (OpenClaw's `path.resolve`).
fn absolute(p: &Path, cwd: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

/// OpenClaw's effective home (`resolveEffectiveHomeDir`).
fn effective_home(l: &Lookup<'_>) -> Option<PathBuf> {
    let os = os_home(l);
    let home = match home_value((l.env)("OPENCLAW_HOME")) {
        Some(h) => expand_tilde(&h, os.as_deref())?,
        None => os?,
    };
    Some(absolute(Path::new(&home), l.cwd))
}

/// Whether `p` is a profile name OpenClaw accepts other than `default`
/// (`normalizeProfileName`).
fn named_profile(p: &str) -> bool {
    !p.eq_ignore_ascii_case("default")
        && p.len() <= 64
        && p.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
        && p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The profile whose state directory `dir` is (`<home>/.openclaw-<p>`,
/// `resolveProfileStateDir`); with `home` unknown, by the name alone.
#[must_use]
pub fn profile_of(dir: &Path, home: Option<&Path>) -> Option<String> {
    let p = dir.file_name()?.to_str()?.strip_prefix(".openclaw-")?;
    (named_profile(p) && home.is_none_or(|h| dir.parent() == Some(h))).then(|| p.to_owned())
}

/// Find OpenClaw's config file and gateway as OpenClaw would for `l`,
/// with B's `o` winning. A `--config-path` file inside a profile's folder
/// (`<home>/.openclaw-<p>/`) takes that folder as its state directory, as
/// `openclaw --profile <p>` does.
///
/// # Errors
///
/// A path starting with `~`, or a default to resolve, with no home.
pub fn locate_openclaw(l: &Lookup<'_>, o: Overrides<'_>) -> Result<OpenClawSetup, String> {
    let home = effective_home(l);
    let home_str = home.as_ref().map(|h| h.to_string_lossy().into_owned());
    let resolve = |raw: &Path| -> Result<PathBuf, String> {
        match raw.to_str() {
            Some(r) if r.starts_with('~') => {
                let e = expand_tilde(r, home_str.as_deref())
                    .ok_or_else(|| format!("{r} starts with ~ but no home directory is set"))?;
                Ok(absolute(Path::new(&e), l.cwd))
            }
            _ => Ok(absolute(raw, l.cwd)),
        }
    };
    let flag_config = o.config_path.map(resolve).transpose()?;
    let env_state = trimmed((l.env)("OPENCLAW_STATE_DIR"));
    let (state_dir, state_source) = if let Some(s) = o.state_dir {
        (Some(resolve(s)?), "--state-dir")
    } else if let Some(s) = &env_state {
        (Some(resolve(Path::new(s))?), "$OPENCLAW_STATE_DIR")
    } else if let Some(dir) = flag_config
        .as_deref()
        .and_then(Path::parent)
        .filter(|d| profile_of(d, home.as_deref()).is_some())
    {
        (
            Some(dir.to_path_buf()),
            "the profile folder holding --config-path",
        )
    } else {
        (
            home.as_ref().map(|h| h.join(".openclaw")),
            "OpenClaw's default",
        )
    };
    let no_home = || {
        "no home directory to find OpenClaw's config in (set HOME, or pass --config-path)"
            .to_owned()
    };
    let (config_path, config_source) = if let Some(c) = flag_config {
        (c, "--config-path")
    } else if let Some(c) = trimmed((l.env)("OPENCLAW_CONFIG_PATH")) {
        (resolve(Path::new(&c))?, "$OPENCLAW_CONFIG_PATH")
    } else {
        let dir = state_dir.clone().ok_or_else(no_home)?;
        (dir.join("openclaw.json"), state_source)
    };
    let profile = state_dir
        .as_deref()
        .and_then(|d| profile_of(d, home.as_deref()));
    let exists = config_path.is_file();
    let mut problem = None;
    let root = if exists {
        match read_json5(&config_path) {
            Ok(v) => Some(v),
            Err(e) => {
                problem = Some(e);
                None
            }
        }
    } else {
        None
    };
    let (port, port_source) = openclaw_gateway_port(root.as_ref(), l.env, profile.as_deref());
    Ok(OpenClawSetup {
        config_path,
        state_dir,
        config_source,
        state_source,
        profile,
        exists,
        gateway_url: format!("http://127.0.0.1:{port}"),
        port_source,
        problem,
    })
}

/// `path` as JSON5 (only the file: `$include` and `${VAR}` are not
/// followed).
fn read_json5(path: &Path) -> Result<serde_json::Value, String> {
    std::fs::read_to_string(path)
        .map_err(|e| e.to_string())
        .and_then(|t| json5::from_str::<serde_json::Value>(&t).map_err(|e| e.to_string()))
}

/// OpenClaw's `parseGatewayPortEnvValue`: `18789`, `[::1]:18789`, or
/// `host:18789` with exactly one colon.
fn port_from_env(raw: &str) -> Option<u16> {
    let t = raw.trim();
    let port = |s: &str| {
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<u16>().ok())
            .flatten()
            .filter(|p| *p > 0)
    };
    if let Some(p) = port(t) {
        return Some(p);
    }
    if t.starts_with('[')
        && let Some((host, rest)) = t.split_once("]:")
        && host.len() > 1
        && !host[1..].contains(']')
        && let Some(p) = port(rest)
    {
        return Some(p);
    }
    let (host, rest) = t.split_once(':')?;
    if host.is_empty() || rest.contains(':') {
        return None;
    }
    port(rest)
}

/// The port OpenClaw's gateway listens on for config `root` (if read),
/// environment `env` and the profile whose folder the state directory is
/// (`resolveGatewayPort` in a process `--profile`/`--dev` set up), and
/// which rule chose it.
#[must_use]
pub fn openclaw_gateway_port(
    root: Option<&serde_json::Value>,
    env: &dyn Fn(&str) -> Option<OsString>,
    folder_profile: Option<&str>,
) -> (u16, &'static str) {
    if let Some(p) = trimmed(env("OPENCLAW_GATEWAY_PORT")).and_then(|v| port_from_env(&v)) {
        return (p, "$OPENCLAW_GATEWAY_PORT");
    }
    // `--dev` (and `--profile dev`) set OPENCLAW_GATEWAY_PORT=19001.
    if folder_profile == Some("dev") {
        return (OPENCLAW_DEV_PORT, "the dev profile's port");
    }
    if let Some(p) = root
        .and_then(|r| r.pointer("/gateway/port"))
        .and_then(serde_json::Value::as_f64)
        .filter(|p| *p >= 1.0 && *p <= f64::from(u16::MAX) && p.fract() == 0.0)
    {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // range-checked
        return (p as u16, "gateway.port in openclaw.json");
    }
    let (profile, source) = match folder_profile {
        Some(p) => (Some(p.to_owned()), "derived from the profile name"),
        None => (
            trimmed(env("OPENCLAW_PROFILE")).filter(|p| named_profile(p)),
            "derived from $OPENCLAW_PROFILE",
        ),
    };
    if let Some(profile) = profile {
        // FNV-1a over the profile name, as OpenClaw derives it.
        let mut hash: u32 = 2_166_136_261;
        for b in profile.bytes() {
            hash = (hash ^ u32::from(b)).wrapping_mul(16_777_619);
        }
        #[allow(clippy::cast_possible_truncation)] // < 60000
        return (20_000 + (hash % 40_000) as u16, source);
    }
    (OPENCLAW_DEFAULT_PORT, "OpenClaw's default")
}

/// Whether `url` is a gateway URL the connector accepts: plain HTTP to a
/// loopback IP with an explicit port.
#[must_use]
pub fn valid_gateway_url(url: &str) -> bool {
    crate::runtime::openclaw::loopback_url(url)
}

/// What `init` puts under `[runtime]`.
#[derive(Debug, Clone)]
pub enum TemplateRuntime<'a> {
    /// The fake runtime (tests).
    Fake,
    /// OpenClaw: what was found, and a gateway URL B passed (which wins).
    Openclaw {
        /// The config file and gateway `init` found.
        found: &'a OpenClawSetup,
        /// `--gateway-url`.
        gateway_url: Option<&'a str>,
    },
    /// Hermes: the connector writes the shared agent's home itself.
    Hermes,
    /// Boxed Claude Code or Codex (the app's setup record names agent and
    /// program).
    Boxed,
}

/// An example `openclaw_bin` line inside one person's own user folder, for
/// a user named alex (#1342; whatever rule OpenClaw gets is #1351): npm's
/// per-user folder on macOS and Linux, npm's default folder on Windows.
/// Never a shared or system folder such as `/usr/local`.
pub const OPENCLAW_BIN_EXAMPLE_MAC: &str =
    "openclaw_bin = \"/Users/alex/.npm-global/bin/openclaw\"";
/// The same on Linux.
pub const OPENCLAW_BIN_EXAMPLE_LINUX: &str =
    "openclaw_bin = \"/home/alex/.npm-global/bin/openclaw\"";
/// The same on Windows (single quotes: the backslashes stay as they are):
/// npm's own default folder for programs installed with `-g`
/// (`%AppData%\npm`, programs directly in it), where npm puts the
/// `openclaw.cmd` launcher of OpenClaw's `openclaw.mjs`; the connector
/// starts a `.cmd` given by its full path through `cmd.exe` (Rust's batch
/// file handling, as the detection's Windows tests do with a fake one).
pub const OPENCLAW_BIN_EXAMPLE_WINDOWS: &str =
    "openclaw_bin = 'C:\\Users\\alex\\AppData\\Roaming\\npm\\openclaw.cmd'";

/// This platform's [`OPENCLAW_BIN_EXAMPLE_MAC`], `_LINUX` or `_WINDOWS`.
#[must_use]
pub fn openclaw_bin_example() -> &'static str {
    if cfg!(windows) {
        OPENCLAW_BIN_EXAMPLE_WINDOWS
    } else if cfg!(target_os = "macos") {
        OPENCLAW_BIN_EXAMPLE_MAC
    } else {
        OPENCLAW_BIN_EXAMPLE_LINUX
    }
}

/// What the `# hermes_bin` and `# openclaw_bin` lines of the template say
/// after their example (#1342).
const PROGRAM_EXAMPLE_NOTE: &str = "an example for a user named alex; use a folder inside your own user folder that only you can change";

/// `s` as a TOML string.
fn toml_str(s: &str) -> String {
    toml::Value::String(s.to_owned()).to_string()
}

/// A starting `connector.toml` for `runtime` sharing agent `agent`. It
/// parses ([`super::ConnectorConfig::parse`]); for OpenClaw it names the
/// config file and gateway even when the file was not found, so `run`
/// says which file is missing instead of asking for a setting.
#[must_use]
pub fn config_template(runtime: &TemplateRuntime<'_>, agent: &str) -> String {
    let agent = toml_str(agent);
    let runtime = match runtime {
        TemplateRuntime::Openclaw { found, gateway_url } => {
            let (url, url_note) = match gateway_url {
                Some(u) => ((*u).to_owned(), "from --gateway-url".to_owned()),
                None => (found.gateway_url.clone(), found.port_source.to_owned()),
            };
            let note = if found.exists {
                format!(
                    "# Found by `batonly connector init` ({}), the file OpenClaw itself uses.\n",
                    found.config_source
                )
            } else {
                "# NOT FOUND when `batonly connector init` ran: this is where OpenClaw would\n\
                 # keep it. Set up OpenClaw (`openclaw onboard`), or point config_path at the\n\
                 # openclaw.json of the gateway to share; then run `batonly connector doctor`.\n"
                    .to_owned()
            };
            let state = match &found.state_dir {
                Some(d) => format!(
                    "state_dir = {}   # passed to OpenClaw as OPENCLAW_STATE_DIR ({})\n",
                    toml_str(&d.to_string_lossy()),
                    found.state_source
                ),
                None => "# state_dir = \"/Users/you/.openclaw\"   # not known: no home directory\n"
                    .to_owned(),
            };
            let profile = found.profile.as_ref().map_or_else(String::new, |p| {
                format!("# OpenClaw profile {p}: state_dir is its folder (`openclaw --profile {p}`).\n")
            });
            format!(
                "kind = \"openclaw\"\n\
                 gateway_url = {}   # {url_note}\n\
                 {note}\
                 config_path = {}\n\
                 {profile}{state}\
                 # {}   # {PROGRAM_EXAMPLE_NOTE}; default: openclaw on PATH\n",
                toml_str(&url),
                toml_str(&found.config_path.to_string_lossy()),
                openclaw_bin_example(),
            )
        }
        TemplateRuntime::Hermes => format!(
            "kind = \"hermes\"\n# {}   # {PROGRAM_EXAMPLE_NOTE}; default: hermes on PATH\n",
            crate::runtime::hermes::version::hermes_bin_example()
        ) + "# port = 19900\n[runtime.model]   # the model the shared agent calls (yours, in Mode 1)\nprovider = \"openrouter\"\nmodel = \"openai/gpt-4o-mini\"\napi_key_env = \"OPENROUTER_API_KEY\"\n# For a background service, keep the key in a file instead: api_key_file = \"/absolute/path\" (a plain file of yours, mode 600, holding only the key) in place of api_key_env\n",
        TemplateRuntime::Boxed => "kind = \"boxed\"\n".to_owned(),
        TemplateRuntime::Fake => "kind = \"fake\"   # a stand-in that answers every task; for trying the flow\nreply = \"ok\"\n".to_owned(),
    };
    format!(
        "# Batonly connector configuration. See `batonly connector --help`;\n\
         # `batonly connector doctor` checks it.\n\n\
         # relay = \"wss://relay.batonly.ai/v1/ws\"   # default: the relay your peers paired on\n\n\
         [runtime]\n{runtime}\n\
         [[agents]]\nid = {agent}\n\
         # Name what you share: A sees this name and description, and its skills.\n\
         name = {agent}\ndescription = \"\"\n\
         # Skills are labels A picks for each task; they do not limit what the\n\
         # agent can do once a task runs (it uses every tool and file it has).\n\
         # A grant shares each listed skill as `ask`: you approve every task\n\
         # (`batonly connector pending`), and approval checks only the task's start.\n\
         # To run one without asking: `batonly grant issue <peer> --skill ID=auto`.\n\
         skills = [{{ id = \"general\", name = \"General\", description = \"Any task: the agent may use every tool it has\" }}]\n\n\
         # Mode 2: A pays for the model through a capped key, spent by a proxy on\n\
         # 127.0.0.1; the shared agent then serves mode 2 only. For Hermes, remove\n\
         # [runtime.model]: the model is the one below, called through the proxy.\n\
         # [mode2]\n# port = 18791\n# model = \"anthropic/claude-haiku-5.5\"\n"
    )
}

/// Which runtime [`init_connector`] sets up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitRuntime {
    /// The test stand-in: a debug build only.
    Fake,
    /// OpenClaw.
    Openclaw,
    /// Hermes.
    Hermes,
    /// Boxed runtime (Claude Code or Codex).
    Boxed,
}

/// What [`init_connector`] is asked to set up.
#[derive(Debug, Clone, Copy)]
pub struct InitRequest<'a> {
    /// The data folder.
    pub data_dir: &'a Path,
    /// The runtime the shared agent runs on.
    pub runtime: InitRuntime,
    /// The shared agent's name.
    pub agent: &'a str,
    /// OpenClaw's gateway URL (wins over what was found).
    pub gateway_url: Option<&'a str>,
    /// OpenClaw's paths (win over the lookup).
    pub openclaw: Overrides<'a>,
    /// Hermes: the program the person chose in the app, checked there
    /// first (#1342). Written as `[runtime] hermes_bin` in the same file
    /// the setup creates, so the setup never starts with another Hermes.
    pub hermes_bin: Option<&'a Path>,
    /// OpenClaw (#1351, macOS): the program the setup screen found and
    /// checked, written as `[runtime] openclaw_bin`, and for an `env node`
    /// script the Node it checked with it (`node_bin`, only with
    /// `openclaw_bin`): a start then uses only those.
    pub openclaw_bin: Option<&'a Path>,
    /// See [`Self::openclaw_bin`].
    pub node_bin: Option<&'a Path>,
}

/// A step the person takes after a setup, as a code (a tool words it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextStep {
    /// OpenClaw's config was not found: set OpenClaw up, or name its file.
    SetUpOpenclaw,
    /// Hermes is not on the `PATH`.
    InstallHermes,
    /// Hermes needs a model key: in a file (`api_key_file`) or in the environment.
    HermesModelKey,
    /// Name the agent and say what it shares.
    NameTheAgent,
    /// Check the setup (`connector doctor`).
    Check,
    /// Start the connector.
    Start,
}

/// What a setup did.
#[derive(Debug, Clone)]
pub struct InitOutcome {
    /// The `connector.toml` written.
    pub written: PathBuf,
    /// What was found of OpenClaw (OpenClaw only).
    pub found: Option<OpenClawSetup>,
    /// What to do next, in order.
    pub next: Vec<NextStep>,
}

/// Release pause for both agents served by the boxed runtime, including
/// the separate live task command on other connectors.
pub const BOX_SHARING_PAUSED: bool = true;

/// Why [`init_connector`] wrote nothing (or could not finish).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitError {
    /// A `connector.toml` is there already; it is never overwritten.
    ConfigExists(PathBuf),
    /// Sharing Claude Code and Codex is paused.
    BoxSharingPaused,
    /// The fake runtime in a release build.
    FakeRefused,
    /// OpenClaw's paths or URL given for another runtime.
    OpenclawFlagsOnly,
    /// The gateway URL is not loopback `http`.
    BadGatewayUrl(String),
    /// OpenClaw's config could not be looked up.
    OpenclawLookup(String),
    /// The agent's name does not make a config that loads.
    BadAgent(String),
    /// The data or connector folder could not be made private.
    Folder(String),
    /// A Hermes program given for another runtime, or one that can't be
    /// written as a setting (not absolute, not UTF-8, a control character).
    HermesBinOnly,
    /// An OpenClaw program or Node given for another runtime, `node_bin`
    /// without `openclaw_bin`, or a path that can't be a setting.
    OpenclawBinOnly,
    /// The file could not be written.
    Write {
        /// The file.
        path: PathBuf,
        /// Why.
        why: String,
    },
}

impl InitError {
    /// The stable code (see `docs/protocol/errors.md`).
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::ConfigExists(_) => "init_config_exists",
            Self::BoxSharingPaused => "init_box_sharing_paused",
            Self::FakeRefused => "init_fake_refused",
            Self::OpenclawFlagsOnly => "init_openclaw_only",
            Self::BadGatewayUrl(_) => "init_bad_gateway_url",
            Self::OpenclawLookup(_) => "init_openclaw_lookup",
            Self::BadAgent(_) => "init_bad_agent",
            Self::Folder(_) => "init_folder_failed",
            Self::HermesBinOnly => "init_hermes_bin_refused",
            Self::OpenclawBinOnly => "init_openclaw_bin_refused",
            Self::Write { .. } => "init_write_failed",
        }
    }
}

impl std::fmt::Display for InitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConfigExists(p) => write!(f, "{} exists; edit it instead", p.display()),
            Self::BoxSharingPaused => f.write_str("Sharing Claude Code and Codex is paused."),
            Self::FakeRefused => f.write_str(
                "--runtime fake is not available in a release build: the test stand-in is left out of it. Use --runtime openclaw or --runtime hermes",
            ),
            Self::OpenclawFlagsOnly => f.write_str(
                "--config-path, --state-dir and --gateway-url are OpenClaw's: use them with --runtime openclaw",
            ),
            Self::BadGatewayUrl(u) => write!(
                f,
                "--gateway-url {u}: use http://127.0.0.1:<port> or http://[::1]:<port>"
            ),
            Self::OpenclawLookup(e) | Self::Folder(e) => f.write_str(e),
            Self::BadAgent(e) => write!(f, "that agent ID won't work: {e}"),
            Self::HermesBinOnly => f.write_str(
                "a Hermes program is given only for a Hermes setup, as an absolute path in plain text",
            ),
            Self::OpenclawBinOnly => f.write_str(
                "an OpenClaw program (and the Node.js it runs on, only with it) is given only for an OpenClaw setup, as absolute paths in plain text",
            ),
            Self::Write { path, why } => write!(f, "{}: {why}", path.display()),
        }
    }
}

impl std::error::Error for InitError {}

/// `text` (a template) with `[runtime] hermes_bin` set to `bin`, every other
/// line kept; `None` when `bin` is not an absolute path in plain text.
fn with_hermes_bin(text: &str, bin: &Path) -> Option<String> {
    with_runtime_path(text, "hermes_bin", bin)
}

/// `text` with `[runtime] <key>` set to `path`, every other line kept;
/// `None` when `path` is not an absolute path in plain text.
fn with_runtime_path(text: &str, key: &str, path: &Path) -> Option<String> {
    let s = path
        .to_str()
        .filter(|s| path.is_absolute() && !s.chars().any(char::is_control))?;
    let mut doc: toml_edit::DocumentMut = text.parse().ok()?;
    doc.get_mut("runtime")?
        .as_table_like_mut()?
        .insert(key, toml_edit::value(s));
    Some(doc.to_string())
}

/// The fake runtime in a release build is refused, so no config is written
/// that could never run (#359). The build is read inside
/// [`init_connector`], never taken from the caller.
fn fake_refused(runtime: InitRuntime, debug: bool) -> bool {
    runtime == InitRuntime::Fake && !debug
}

/// Write a config that is not there yet. The file is created exclusively, so
/// one that appeared since the check is neither overwritten nor removed.
fn write_new_config(path: &Path, text: &str) -> Result<(), InitError> {
    use std::io::Write as _;
    let failed = |why: String| InitError::Write {
        path: path.to_path_buf(),
        why,
    };
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    let mut file = match open.open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(
                if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
                    InitError::ConfigExists(path.to_path_buf())
                } else {
                    failed("not a regular file (or a symlink)".to_owned())
                },
            );
        }
        Err(e) => return Err(failed(e.to_string())),
    };
    file.write_all(text.as_bytes())
        .map_err(|e| e.to_string())
        .and_then(|()| {
            batonly_relay_client::device_dir::private_file(path).map_err(|e| e.to_string())
        })
        .map_err(|why| {
            // This call made the file: a half-made one must not stay, or a
            // retry would read `init_config_exists`.
            let _ = std::fs::remove_file(path);
            failed(why)
        })
}

/// Set up the connector's `connector.toml` in `req.data_dir`: the one
/// code `batonly connector init` and the desktop app share. It writes
/// config only and makes no keys (the connector makes them when it
/// runs). The folders are made through `device_dir` (owner-only, and the
/// Windows owner-only list), the file is owner-only, and an existing
/// `connector.toml` is refused, never overwritten.
///
/// # Errors
///
/// An [`InitError`], each with a code.
pub fn init_connector(
    req: &InitRequest<'_>,
    lookup: &Lookup<'_>,
) -> Result<InitOutcome, InitError> {
    let path = super::config_path(req.data_dir);
    if path.exists() {
        return Err(InitError::ConfigExists(path));
    }
    if fake_refused(req.runtime, cfg!(debug_assertions)) {
        return Err(InitError::FakeRefused);
    }
    let flags = req.openclaw.config_path.is_some()
        || req.openclaw.state_dir.is_some()
        || req.gateway_url.is_some();
    if flags && req.runtime != InitRuntime::Openclaw {
        return Err(InitError::OpenclawFlagsOnly);
    }
    if req.hermes_bin.is_some() && req.runtime != InitRuntime::Hermes {
        return Err(InitError::HermesBinOnly);
    }
    if (req.openclaw_bin.is_some() || req.node_bin.is_some())
        && (req.runtime != InitRuntime::Openclaw || req.openclaw_bin.is_none())
    {
        return Err(InitError::OpenclawBinOnly);
    }
    if let Some(u) = req.gateway_url
        && !valid_gateway_url(u)
    {
        return Err(InitError::BadGatewayUrl(u.to_owned()));
    }
    let found = match req.runtime {
        InitRuntime::Openclaw => {
            Some(locate_openclaw(lookup, req.openclaw).map_err(InitError::OpenclawLookup)?)
        }
        _ => None,
    };
    let template = match (&found, req.runtime) {
        (Some(found), _) => TemplateRuntime::Openclaw {
            found,
            gateway_url: req.gateway_url,
        },
        (None, InitRuntime::Hermes) => TemplateRuntime::Hermes,
        (None, InitRuntime::Boxed) if BOX_SHARING_PAUSED => {
            return Err(InitError::BoxSharingPaused);
        }
        (None, InitRuntime::Boxed) => TemplateRuntime::Boxed,
        (None, _) => TemplateRuntime::Fake,
    };
    let mut text = config_template(&template, req.agent);
    if let Some(bin) = req.hermes_bin {
        text = with_hermes_bin(&text, bin).ok_or(InitError::HermesBinOnly)?;
    }
    for (key, path) in [
        ("openclaw_bin", req.openclaw_bin),
        ("node_bin", req.node_bin),
    ] {
        if let Some(p) = path {
            text = with_runtime_path(&text, key, p).ok_or(InitError::OpenclawBinOnly)?;
        }
    }
    if let Err(e) = super::ConnectorConfig::parse(&text) {
        return Err(InitError::BadAgent(e.to_string()));
    }
    batonly_relay_client::device_dir::DataDir::new(req.data_dir)
        .ensure_root()
        .and_then(|()| {
            batonly_relay_client::device_dir::private_dir(&super::connector_dir(req.data_dir))
        })
        .map_err(|e| InitError::Folder(e.to_string()))?;
    write_new_config(&path, &text)?;
    // A record of an earlier setup's last start belongs to the settings it
    // was made with, not to these new ones: it goes (#1342). Only after
    // they are written, so a setup that is refused keeps its record.
    let _ = std::fs::remove_file(
        super::connector_dir(req.data_dir).join(super::detect::LAST_HERMES_PROGRAM),
    );
    let mut next = Vec::new();
    match (req.runtime, &found) {
        (InitRuntime::Openclaw, Some(f)) if !f.exists => next.push(NextStep::SetUpOpenclaw),
        (InitRuntime::Hermes, _) => {
            if crate::runtime::resolve_program(Path::new("hermes")).is_none() {
                next.push(NextStep::InstallHermes);
            }
            next.push(NextStep::HermesModelKey);
        }
        _ => {}
    }
    next.extend([NextStep::NameTheAgent, NextStep::Check, NextStep::Start]);
    Ok(InitOutcome {
        written: path,
        found,
        next,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::daemon::{ConnectorConfig, RuntimeConfig};

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + use<> {
        let m: HashMap<String, OsString> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), OsString::from(v)))
            .collect();
        move |k| m.get(k).cloned()
    }

    fn find(pairs: &[(&str, &str)], cwd: &Path, o: Overrides<'_>) -> Result<OpenClawSetup, String> {
        let env = env_of(pairs);
        let l = Lookup {
            env: &env,
            cwd,
            os_homedir: None,
        };
        locate_openclaw(&l, o)
    }

    #[test]
    fn the_default_is_home_dot_openclaw() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path().to_str().unwrap();
        let f = find(&[("HOME", h)], Path::new("/"), Overrides::default()).unwrap();
        assert_eq!(f.config_path, home.path().join(".openclaw/openclaw.json"));
        assert_eq!(f.state_dir, Some(home.path().join(".openclaw")));
        assert_eq!(f.config_source, "OpenClaw's default");
        assert!(!f.exists);
        assert_eq!(f.gateway_url, "http://127.0.0.1:18789");
        // OPENCLAW_HOME wins over HOME, with ~ as the OS home.
        let f = find(
            &[("HOME", h), ("OPENCLAW_HOME", "~/oc")],
            Path::new("/"),
            Overrides::default(),
        )
        .unwrap();
        assert_eq!(
            f.config_path,
            home.path().join("oc/.openclaw/openclaw.json")
        );
        // A blank or "undefined" home variable is unset.
        let f = find(
            &[("HOME", h), ("OPENCLAW_HOME", "undefined")],
            Path::new("/"),
            Overrides::default(),
        )
        .unwrap();
        assert_eq!(f.config_path, home.path().join(".openclaw/openclaw.json"));
        // ... but an OPENCLAW_* path variable is only trimmed: "null" is a
        // relative path, as in OpenClaw.
        let f = find(
            &[("HOME", h), ("OPENCLAW_CONFIG_PATH", " null ")],
            home.path(),
            Overrides::default(),
        )
        .unwrap();
        assert_eq!(f.config_path, home.path().join("null"));
        // No home at all: the account's, else an error.
        let env = env_of(&[]);
        let l = Lookup {
            env: &env,
            cwd: Path::new("/"),
            os_homedir: Some(home.path().to_path_buf()),
        };
        let f = locate_openclaw(&l, Overrides::default()).unwrap();
        assert_eq!(f.state_dir, Some(home.path().join(".openclaw")));
        assert!(find(&[], Path::new("/"), Overrides::default()).is_err());
    }

    #[test]
    fn an_absolute_config_path_needs_no_home() {
        let d = tempfile::tempdir().unwrap();
        let c = d.path().join("openclaw.json");
        let f = find(
            &[("OPENCLAW_CONFIG_PATH", c.to_str().unwrap())],
            Path::new("/"),
            Overrides::default(),
        )
        .unwrap();
        assert_eq!(f.config_path, c);
        assert_eq!(f.state_dir, None);
        let text = config_template(
            &TemplateRuntime::Openclaw {
                found: &f,
                gateway_url: None,
            },
            "shared",
        );
        ConnectorConfig::parse(&text).unwrap();
        assert!(text.contains("# state_dir"), "{text}");
    }

    #[test]
    fn config_path_then_state_dir_then_the_default() {
        let d = tempfile::tempdir().unwrap();
        let state = d.path().join("state");
        std::fs::create_dir(&state).unwrap();
        std::fs::write(
            state.join("openclaw.json"),
            "{ // JSON5\n gateway: { port: 18841 }, }",
        )
        .unwrap();
        let s = state.to_str().unwrap();
        let f = find(
            &[("HOME", "/nowhere"), ("OPENCLAW_STATE_DIR", s)],
            Path::new("/"),
            Overrides::default(),
        )
        .unwrap();
        assert_eq!(f.config_path, state.join("openclaw.json"));
        assert_eq!(f.config_source, "$OPENCLAW_STATE_DIR");
        assert!(f.exists);
        assert_eq!(f.gateway_url, "http://127.0.0.1:18841");
        assert_eq!(f.port_source, "gateway.port in openclaw.json");
        // OPENCLAW_CONFIG_PATH wins, relative to the current directory.
        std::fs::write(d.path().join("other.json"), "{}").unwrap();
        let f = find(
            &[
                ("HOME", "/nowhere"),
                ("OPENCLAW_STATE_DIR", s),
                ("OPENCLAW_CONFIG_PATH", "other.json"),
                ("OPENCLAW_GATEWAY_PORT", "127.0.0.1:19001"),
            ],
            d.path(),
            Overrides::default(),
        )
        .unwrap();
        assert_eq!(f.config_path, d.path().join("other.json"));
        assert_eq!(f.state_dir, Some(state));
        assert_eq!(f.config_source, "$OPENCLAW_CONFIG_PATH");
        assert_eq!(f.gateway_url, "http://127.0.0.1:19001");
    }

    /// `--config-path` keeps OpenClaw's state directory rule, except for a
    /// file in a profile's folder; `--state-dir` wins.
    #[test]
    fn the_config_path_flag_and_profile_folders() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path().to_str().unwrap();
        let elsewhere = home.path().join("srv/oc/openclaw.json");
        let f = find(
            &[("HOME", h)],
            Path::new("/"),
            Overrides {
                config_path: Some(&elsewhere),
                state_dir: None,
            },
        )
        .unwrap();
        assert_eq!(f.config_path, elsewhere);
        assert_eq!(f.state_dir, Some(home.path().join(".openclaw")));
        assert_eq!(f.profile, None);
        // A profile's folder: its state directory and port.
        for (profile, port) in [("work", None), ("dev", Some(19_001))] {
            let dir = home.path().join(format!(".openclaw-{profile}"));
            let cfg = dir.join("openclaw.json");
            let f = find(
                &[("HOME", h)],
                Path::new("/"),
                Overrides {
                    config_path: Some(&cfg),
                    state_dir: None,
                },
            )
            .unwrap();
            assert_eq!(f.state_dir, Some(dir));
            assert_eq!(f.profile.as_deref(), Some(profile));
            let got = f
                .gateway_url
                .rsplit(':')
                .next()
                .unwrap()
                .parse::<u16>()
                .unwrap();
            match port {
                Some(p) => assert_eq!(got, p),
                None => assert!((20_000..60_000).contains(&got)),
            }
            let text = config_template(
                &TemplateRuntime::Openclaw {
                    found: &f,
                    gateway_url: None,
                },
                "shared",
            );
            assert!(
                text.contains(&format!("OpenClaw profile {profile}")),
                "{text}"
            );
            ConnectorConfig::parse(&text).unwrap();
        }
        // Not under this home: not a profile folder.
        let other = Path::new("/srv/.openclaw-work/openclaw.json");
        let f = find(
            &[("HOME", h)],
            Path::new("/"),
            Overrides {
                config_path: Some(other),
                state_dir: None,
            },
        )
        .unwrap();
        assert_eq!(f.profile, None);
        // --state-dir wins.
        let st = home.path().join("st");
        let f = find(
            &[("HOME", h), ("OPENCLAW_STATE_DIR", "/x")],
            Path::new("/"),
            Overrides {
                config_path: None,
                state_dir: Some(&st),
            },
        )
        .unwrap();
        assert_eq!(f.state_dir, Some(st.clone()));
        assert_eq!(f.config_path, st.join("openclaw.json"));
        assert_eq!(f.config_source, "--state-dir");
    }

    #[test]
    fn gateway_port_rules() {
        let none = env_of(&[]);
        assert_eq!(openclaw_gateway_port(None, &none, None).0, 18_789);
        let root = serde_json::json!({"gateway": {"port": 18_900}});
        assert_eq!(openclaw_gateway_port(Some(&root), &none, None).0, 18_900);
        // The dev profile's port beats gateway.port (it is an env var there).
        assert_eq!(
            openclaw_gateway_port(Some(&root), &none, Some("dev")).0,
            19_001
        );
        for bad in ["x", "1:2:3", ":5", "0", "[a]:b"] {
            let e = env_of(&[("OPENCLAW_GATEWAY_PORT", bad)]);
            assert_eq!(
                openclaw_gateway_port(Some(&root), &e, None).0,
                18_900,
                "{bad}"
            );
        }
        for (raw, want) in [
            ("[::1]:18950", 18_950),
            ("[x:18800", 18_800),
            (" 18801 ", 18_801),
        ] {
            let e = env_of(&[("OPENCLAW_GATEWAY_PORT", raw)]);
            assert_eq!(
                openclaw_gateway_port(Some(&root), &e, None).0,
                want,
                "{raw}"
            );
        }
        let p = env_of(&[("OPENCLAW_PROFILE", "work")]);
        let (port, src) = openclaw_gateway_port(None, &p, None);
        assert!((20_000..60_000).contains(&port));
        assert_eq!(src, "derived from $OPENCLAW_PROFILE");
        assert_eq!(openclaw_gateway_port(None, &none, Some("work")).0, port);
        let p = env_of(&[("OPENCLAW_PROFILE", "Default")]);
        assert_eq!(openclaw_gateway_port(None, &p, None).0, 18_789);
    }

    #[test]
    fn the_template_names_the_config_and_parses_found_or_not() {
        let d = tempfile::tempdir().unwrap();
        // A directory name the template must quote. Windows refuses `"` in
        // file names, so there it uses `'` (Windows paths already carry
        // backslashes, which the template must escape too).
        let quote = if cfg!(windows) { "'" } else { "\"" };
        for exists in [true, false] {
            let cfg = d
                .path()
                .join(format!("a {quote}quoted{quote} dir {exists}"))
                .join("openclaw.json");
            if exists {
                std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
                std::fs::write(&cfg, "{gateway: {port: 18842}}").unwrap();
            }
            let found = find(
                &[("HOME", d.path().to_str().unwrap())],
                Path::new("/"),
                Overrides {
                    config_path: Some(&cfg),
                    state_dir: None,
                },
            )
            .unwrap();
            assert_eq!(found.exists, exists);
            let text = config_template(
                &TemplateRuntime::Openclaw {
                    found: &found,
                    gateway_url: None,
                },
                "research",
            );
            assert_eq!(text.contains("NOT FOUND"), !exists, "{text}");
            let c = ConnectorConfig::parse(&text).unwrap();
            let RuntimeConfig::Openclaw {
                gateway_url,
                config_path,
                state_dir,
                ..
            } = c.runtime
            else {
                panic!("{text}");
            };
            assert_eq!(config_path.as_deref(), Some(cfg.as_path()));
            assert_eq!(state_dir, Some(d.path().join(".openclaw")));
            let port = if exists { 18_842 } else { 18_789 };
            assert_eq!(gateway_url, format!("http://127.0.0.1:{port}"));
        }
    }

    #[test]
    fn every_template_parses_and_the_agent_is_quoted() {
        for rt in [
            TemplateRuntime::Fake,
            TemplateRuntime::Hermes,
            TemplateRuntime::Boxed,
        ] {
            let text = config_template(&rt, "shared");
            let c = ConnectorConfig::parse(&text).unwrap();
            if matches!(rt, TemplateRuntime::Boxed) {
                assert!(matches!(
                    c.runtime,
                    crate::daemon::config::RuntimeConfig::Boxed {}
                ));
                assert!(!text.contains("agent ="), "{text}");
            }
        }
        // A quote in the agent ID cannot add TOML: the ID is just invalid.
        let id = "x\"\nrelay = \"ws://evil";
        let text = config_template(&TemplateRuntime::Fake, id);
        let c = toml::from_str::<toml::Value>(&text).unwrap();
        assert!(c.get("relay").is_none(), "{text}");
        assert_eq!(c["agents"][0]["id"].as_str(), Some(id));
    }

    /// #1342: the `# hermes_bin` and `# openclaw_bin` lines `init` writes
    /// name a folder inside one person's own user folder (the rule of
    /// `version::example_in_own_folder`), start with `# <key> = ` (the
    /// live test switches the line on by that pattern), and the file loads
    /// with the real loader as written and with the line switched on.
    #[test]
    fn the_template_suggests_programs_only_in_a_users_own_folder() {
        use crate::runtime::hermes::version::example_in_own_folder;
        let found = find(
            &[("HOME", "/nonexistent-home")],
            Path::new("/"),
            Overrides::default(),
        )
        .unwrap();
        for (rt, key) in [
            (TemplateRuntime::Hermes, "hermes_bin"),
            (
                TemplateRuntime::Openclaw {
                    found: &found,
                    gateway_url: None,
                },
                "openclaw_bin",
            ),
        ] {
            let t = config_template(&rt, "research");
            ConnectorConfig::parse(&t).unwrap_or_else(|e| panic!("{e}: {t}"));
            let prefix = format!("# {key} = ");
            let lines: Vec<&str> = t.lines().filter(|l| l.starts_with(&prefix)).collect();
            assert_eq!(lines.len(), 1, "{t}");
            let line = lines[0];
            assert!(line.contains("only you can change"), "{line}");
            // The value, as TOML reads it once the line is switched on.
            let on = t.replacen(line, &line[2..], 1);
            let c = ConnectorConfig::parse(&on).unwrap_or_else(|e| panic!("{e}: {on}"));
            let path = match c.runtime {
                crate::daemon::config::RuntimeConfig::Hermes { hermes_bin, .. } => hermes_bin,
                crate::daemon::config::RuntimeConfig::Openclaw { openclaw_bin, .. } => openclaw_bin,
                crate::daemon::config::RuntimeConfig::Fake { .. }
                | crate::daemon::config::RuntimeConfig::Boxed {} => None,
            }
            .unwrap_or_else(|| panic!("{key} not set by: {line}"));
            example_in_own_folder(&path.to_string_lossy()).unwrap_or_else(|e| panic!("{e}"));
        }
        // Every platform's example, not only this one's.
        for line in [
            crate::runtime::hermes::version::HERMES_BIN_EXAMPLE_MAC,
            crate::runtime::hermes::version::HERMES_BIN_EXAMPLE_LINUX,
            crate::runtime::hermes::version::HERMES_BIN_EXAMPLE_WINDOWS,
            OPENCLAW_BIN_EXAMPLE_MAC,
            OPENCLAW_BIN_EXAMPLE_LINUX,
            OPENCLAW_BIN_EXAMPLE_WINDOWS,
        ] {
            let v: toml::Value = toml::from_str(line).unwrap();
            let path = v
                .as_table()
                .unwrap()
                .values()
                .next()
                .unwrap()
                .as_str()
                .unwrap();
            example_in_own_folder(path).unwrap_or_else(|e| panic!("{line}: {e}"));
        }
    }

    /// #391: the starting file names its one skill plainly, says skills are
    /// labels and that a grant shares them `ask`; it parses for each runtime.
    #[test]
    fn the_template_says_what_a_skill_protects() {
        let found = find(
            &[("HOME", "/nonexistent-home")],
            Path::new("/"),
            Overrides::default(),
        )
        .unwrap();
        for rt in [
            TemplateRuntime::Fake,
            TemplateRuntime::Hermes,
            TemplateRuntime::Openclaw {
                found: &found,
                gateway_url: None,
            },
        ] {
            let t = config_template(&rt, "research");
            let c = ConnectorConfig::parse(&t).unwrap();
            assert_eq!(c.agents.len(), 1);
            assert_eq!(c.agents[0].skills.len(), 1, "{t}");
            assert!(!t.contains("Anything the agent can do"), "{t}");
            assert!(t.contains("Skills are labels A picks"), "{t}");
            assert!(t.contains("shares each listed skill as `ask`"), "{t}");
            assert!(t.contains("approval checks only the task's start"), "{t}");
        }
    }

    fn lookup_in<'a>(env: &'a dyn Fn(&str) -> Option<OsString>, cwd: &'a Path) -> Lookup<'a> {
        Lookup {
            env,
            cwd,
            os_homedir: None,
        }
    }

    fn req(dir: &Path, runtime: InitRuntime) -> InitRequest<'_> {
        InitRequest {
            data_dir: dir,
            runtime,
            agent: "research",
            gateway_url: None,
            openclaw: Overrides::default(),
            hermes_bin: None,
            openclaw_bin: None,
            node_bin: None,
        }
    }

    /// #1342: the Hermes program chosen in the app is in the file from the
    /// first moment, every other line of the template kept; given for
    /// another runtime, or as a path that can't be a setting, nothing is
    /// written.
    #[test]
    fn init_writes_the_chosen_hermes_program() {
        let data = tempfile::tempdir().unwrap();
        let env = env_of(&[]);
        let cwd = data.path().to_path_buf();
        let bin = data.path().join("my hermes").join("bin").join("hermes");
        let mut r = req(data.path(), InitRuntime::Hermes);
        r.hermes_bin = Some(&bin);
        init_connector(&r, &lookup_in(&env, &cwd)).unwrap();
        let text = std::fs::read_to_string(super::super::config_path(data.path())).unwrap();
        let cfg = ConnectorConfig::parse(&text).unwrap();
        let crate::daemon::config::RuntimeConfig::Hermes { hermes_bin, .. } = cfg.runtime else {
            panic!("not hermes");
        };
        assert_eq!(hermes_bin.as_deref(), Some(bin.as_path()));
        assert!(text.contains("[runtime.model]"), "{text}");
        // An earlier setup's record of its last start does not outlive its
        // settings: a new setup starts without one.
        let fresh = tempfile::tempdir().unwrap();
        let record = super::super::connector_dir(fresh.path())
            .join(super::super::detect::LAST_HERMES_PROGRAM);
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        std::fs::write(&record, "/Users/old/hermes/bin/hermes\n").unwrap();
        init_connector(
            &req(fresh.path(), InitRuntime::Hermes),
            &lookup_in(&env, &cwd),
        )
        .unwrap();
        assert!(!record.exists());
        for (runtime, path) in [
            (InitRuntime::Openclaw, bin.clone()),
            (InitRuntime::Hermes, PathBuf::from("relative/hermes")),
        ] {
            let other = tempfile::tempdir().unwrap();
            let mut r = req(other.path(), runtime);
            r.hermes_bin = Some(&path);
            let e = init_connector(&r, &lookup_in(&env, &cwd)).unwrap_err();
            assert_eq!(e.code(), "init_hermes_bin_refused");
            assert!(!super::super::config_path(other.path()).exists());
        }
    }

    #[test]
    fn init_finds_openclaw_and_writes_a_config_that_loads() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let cfgdir = home.path().join(".openclaw");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("openclaw.json"), "{}").unwrap();
        let env = env_of(&[("HOME", home.path().to_str().unwrap())]);
        let l = lookup_in(&env, Path::new("/"));
        let done = init_connector(&req(data.path(), InitRuntime::Openclaw), &l).unwrap();
        assert!(done.found.as_ref().unwrap().exists);
        assert_eq!(
            done.next,
            [NextStep::NameTheAgent, NextStep::Check, NextStep::Start]
        );
        let text = std::fs::read_to_string(&done.written).unwrap();
        ConnectorConfig::parse(&text).unwrap();
    }

    /// #1351: the OpenClaw program and Node the setup screen found are
    /// written into the file the setup creates; given for another runtime,
    /// a Node without the program, or a path that can't be a setting, they
    /// are refused and nothing is written.
    #[test]
    fn init_writes_the_openclaw_program_and_its_node() {
        let home = tempfile::tempdir().unwrap();
        let cfgdir = home.path().join(".openclaw");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("openclaw.json"), "{}").unwrap();
        let env = env_of(&[("HOME", home.path().to_str().unwrap())]);
        let l = lookup_in(&env, Path::new("/"));
        let data = tempfile::tempdir().unwrap();
        // Absolute on the system the test runs on.
        let bin = data.path().join("bin").join("openclaw");
        let node = data.path().join("bin").join("node");
        let mut r = req(data.path(), InitRuntime::Openclaw);
        r.openclaw_bin = Some(&bin);
        r.node_bin = Some(&node);
        let done = init_connector(&r, &l).unwrap();
        let text = std::fs::read_to_string(&done.written).unwrap();
        let cfg = ConnectorConfig::parse(&text).unwrap();
        let crate::daemon::config::RuntimeConfig::Openclaw {
            openclaw_bin,
            node_bin,
            ..
        } = cfg.runtime
        else {
            panic!("not openclaw");
        };
        assert_eq!(
            (openclaw_bin.as_deref(), node_bin.as_deref()),
            (Some(bin.as_path()), Some(node.as_path()))
        );
        assert!(
            text.contains("\n# openclaw_bin"),
            "the example line stays: {text}"
        );
        let relative = PathBuf::from("bin/openclaw");
        for (runtime, b, n) in [
            (InitRuntime::Hermes, Some(&bin), None),
            (InitRuntime::Openclaw, None, Some(&node)),
            (InitRuntime::Openclaw, Some(&relative), None),
            (InitRuntime::Openclaw, Some(&bin), Some(&relative)),
        ] {
            let other = tempfile::tempdir().unwrap();
            let mut r = req(other.path(), runtime);
            r.openclaw_bin = b.map(PathBuf::as_path);
            r.node_bin = n.map(PathBuf::as_path);
            let e = init_connector(&r, &l).unwrap_err();
            assert_eq!(e.code(), "init_openclaw_bin_refused", "{b:?} {n:?}");
            assert!(!super::super::config_path(other.path()).exists());
        }
    }

    #[test]
    fn init_without_openclaw_still_writes_and_says_to_set_it_up() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let env = env_of(&[("HOME", home.path().to_str().unwrap())]);
        let l = lookup_in(&env, Path::new("/"));
        let done = init_connector(&req(data.path(), InitRuntime::Openclaw), &l).unwrap();
        assert!(!done.found.unwrap().exists);
        assert_eq!(done.next[0], NextStep::SetUpOpenclaw);
        assert!(done.written.exists());
    }

    #[test]
    fn init_for_hermes_asks_for_the_model_key() {
        let data = tempfile::tempdir().unwrap();
        let env = env_of(&[]);
        let l = lookup_in(&env, Path::new("/"));
        let done = init_connector(&req(data.path(), InitRuntime::Hermes), &l).unwrap();
        assert!(done.found.is_none());
        assert!(done.next.contains(&NextStep::HermesModelKey));
        ConnectorConfig::parse(&std::fs::read_to_string(&done.written).unwrap()).unwrap();
    }

    #[test]
    fn sharing_paused_before_new_box_config_is_written() {
        let data = tempfile::tempdir().unwrap();
        let env = env_of(&[]);
        let l = lookup_in(&env, Path::new("/"));
        let error = init_connector(&req(data.path(), InitRuntime::Boxed), &l).unwrap_err();
        assert_eq!(error, InitError::BoxSharingPaused);
        assert!(!super::super::config_path(data.path()).exists());
    }

    #[test]
    fn init_refuses_a_bad_name_and_writes_nothing() {
        let data = tempfile::tempdir().unwrap();
        let env = env_of(&[]);
        let l = lookup_in(&env, Path::new("/"));
        let mut r = req(data.path(), InitRuntime::Hermes);
        r.agent = "Not A Good Name!";
        let e = init_connector(&r, &l).unwrap_err();
        assert_eq!(e.code(), "init_bad_agent");
        assert!(e.to_string().starts_with("that agent ID won't work: "));
        assert!(!crate::daemon::config_path(data.path()).exists());
    }

    #[test]
    fn init_never_overwrites_an_existing_config() {
        let data = tempfile::tempdir().unwrap();
        let env = env_of(&[]);
        let l = lookup_in(&env, Path::new("/"));
        let first = init_connector(&req(data.path(), InitRuntime::Hermes), &l).unwrap();
        let before = std::fs::read_to_string(&first.written).unwrap();
        let e = init_connector(&req(data.path(), InitRuntime::Hermes), &l).unwrap_err();
        assert_eq!(e.code(), "init_config_exists");
        assert!(e.to_string().ends_with(" exists; edit it instead"));
        assert_eq!(std::fs::read_to_string(&first.written).unwrap(), before);
    }

    #[test]
    fn the_fake_runtime_is_refused_in_a_release_build() {
        // The build is read inside `init_connector`: the caller cannot
        // say it is a debug build.
        assert!(fake_refused(InitRuntime::Fake, false));
        assert!(!fake_refused(InitRuntime::Fake, true));
        for k in [InitRuntime::Openclaw, InitRuntime::Hermes] {
            assert!(!fake_refused(k, false));
        }
        let msg = InitError::FakeRefused.to_string();
        assert!(msg.contains("release build"), "{msg}");
        assert_eq!(InitError::FakeRefused.code(), "init_fake_refused");
        let data = tempfile::tempdir().unwrap();
        let env = env_of(&[]);
        let l = lookup_in(&env, Path::new("/"));
        // This test build is a debug build, so the fake goes on.
        let r = req(data.path(), InitRuntime::Fake);
        assert_eq!(init_connector(&r, &l).is_ok(), cfg!(debug_assertions));
    }

    #[test]
    fn init_refuses_openclaw_settings_for_another_runtime_and_a_remote_gateway() {
        let data = tempfile::tempdir().unwrap();
        let env = env_of(&[]);
        let l = lookup_in(&env, Path::new("/"));
        let mut r = req(data.path(), InitRuntime::Hermes);
        r.gateway_url = Some("http://127.0.0.1:18801");
        assert_eq!(
            init_connector(&r, &l).unwrap_err().code(),
            "init_openclaw_only"
        );
        let mut r = req(data.path(), InitRuntime::Openclaw);
        r.gateway_url = Some("http://example.com:18789");
        assert_eq!(
            init_connector(&r, &l).unwrap_err().code(),
            "init_bad_gateway_url"
        );
    }

    /// A file that appeared after the first check is kept as it is.
    #[test]
    fn init_write_never_replaces_a_file_that_appeared() {
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("connector.toml");
        std::fs::write(&path, "theirs").unwrap();
        let e = write_new_config(&path, "ours").unwrap_err();
        assert_eq!(e.code(), "init_config_exists");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "theirs");
    }

    /// A link in the config's place is refused and left alone.
    #[cfg(unix)]
    #[test]
    fn init_write_refuses_a_link() {
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("connector.toml");
        std::os::unix::fs::symlink(base.path().join("nowhere"), &path).unwrap();
        let e = write_new_config(&path, "ours").unwrap_err();
        assert_eq!(e.code(), "init_write_failed");
        assert!(std::fs::symlink_metadata(&path).unwrap().is_symlink());
    }

    /// The new folders and file are owner-only (on Windows, the CN-15 list).
    #[cfg(unix)]
    #[test]
    fn init_makes_owner_only_folders_and_file() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir().unwrap();
        let data = base.path().join("fresh");
        let env = env_of(&[]);
        let l = lookup_in(&env, Path::new("/"));
        let done = init_connector(&req(&data, InitRuntime::Hermes), &l).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&data), 0o700);
        assert_eq!(mode(done.written.parent().unwrap()), 0o700);
        assert_eq!(mode(&done.written) & 0o077, 0);
    }

    /// Windows: the new folder holds the owner-only list (no inherited
    /// grants), as every `device_dir` folder does.
    #[cfg(windows)]
    #[test]
    fn init_makes_the_connector_folder_owner_only() {
        let base = tempfile::tempdir().unwrap();
        let data = base.path().join("fresh");
        let env = env_of(&[]);
        let l = lookup_in(&env, Path::new("/"));
        let done = init_connector(&req(&data, InitRuntime::Hermes), &l).unwrap();
        // Read the list as it is: calling `private_dir` again would repair
        // a folder that init had left open.
        for dir in [data.as_path(), done.written.parent().unwrap()] {
            assert_eq!(
                batonly_winpipe::acl::owner_only(dir).unwrap(),
                batonly_winpipe::acl::OwnerOnly::Yes,
                "{}",
                dir.display()
            );
        }
        assert!(done.written.exists());
    }
}
