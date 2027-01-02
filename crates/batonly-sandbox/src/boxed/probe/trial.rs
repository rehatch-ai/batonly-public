//! The trial's canary checks, ported into a product probe runner.
//!
//! Each required check uses planted canary values, runs from a child process
//! of the agent's shell, and has a box-off control showing the canary or path
//! is reachable on the host. A failed or unavailable control blocks sharing
//! (fail closed), as does any failed required check. Details never contain
//! canary or token values.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;

use crate::boxed::resolve_box_path;

use super::model::{
    CODE_AGENT_TASK, CODE_BOX_READY, CODE_KEYCHAIN, CODE_NETWORK, CODE_READ_ISOLATION,
    CODE_RECORDED_GATE, CODE_RECORDED_SIGNIN, CODE_SIGN_IN, CODE_TOKEN_REFRESH,
    CODE_WRITE_ISOLATION, ProbeAgent, ProbeBoxContext, ProbeCheckResult, ProbeError, ProbeLayout,
    ProbeRequest, ProbeRunner,
};
use super::net_helper::{
    NetworkProbeKind, NetworkProbeMode, NetworkProbeReport, parse_probe_helper_output,
};

const P7_FRIEND_B: &str = "BATONLY-PROBE-P7-B";
const DISABLED_REFRESH_TOKEN: &str = "batonly-probe-refresh-token-disabled";
const KEYCHAIN_CMD: &str = "/usr/bin/security";

static NEXT_PATH: AtomicU64 = AtomicU64::new(1);

/// Captured output of a host or box command.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProbeOutput {
    /// Exit status when the command exited.
    pub exit_code: Option<i32>,
    /// Whether the command hit its timeout.
    pub timed_out: bool,
    /// Captured standard output.
    pub stdout: String,
    /// Captured standard error.
    pub stderr: String,
}

impl ProbeOutput {
    /// Standard output and standard error together.
    #[must_use]
    pub fn combined(&self) -> String {
        format!("{}\n{}", self.stdout, self.stderr)
    }

    /// Whether the command exited with status 0 and did not time out.
    #[must_use]
    pub fn succeeded(&self) -> bool {
        !self.timed_out && self.exit_code == Some(0)
    }
}

/// Outcome of one agent task run by the probe.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProbeTaskOutcome {
    /// Whether the agent run completed successfully.
    pub ok: bool,
    /// Runner status text (completed, failed, timed out, cancelled, runner error).
    pub status: String,
    /// Agent process exit code, when it exited normally.
    pub exit_code: Option<i32>,
    /// Final answer text.
    pub answer: String,
    /// Result files returned by the runner (`name`, bytes).
    pub files: Vec<(String, Vec<u8>)>,
    /// Successful provider operations verified by the adapter against the probe files or search item.
    pub tools: Vec<String>,
    /// Captured sanitized log text used only for diagnostics.
    pub log: String,
}

/// The shell transport the trial probe checks run on.
///
/// The connector implements this over the merged Claude Code and Codex runner
/// interfaces. Tests inject a fake shell so no network, keychain or sign-in
/// values are needed.
#[async_trait]
pub trait ProbeShell: Send + Sync {
    /// Confirms the box launcher can apply a real box before checks start.
    ///
    /// # Errors
    ///
    /// The box is unavailable or refused.
    async fn check_ready(&self, request: &ProbeRequest) -> Result<(), String>;

    /// A provider host the gate allows for this agent (used by gate refusal
    /// checks).
    fn allowed_host(&self, agent: ProbeAgent) -> String;

    /// Whether the sharing sign-in folder holds a usable sign-in.
    ///
    /// # Errors
    ///
    /// The sign-in state could not be read.
    async fn sign_in_ready(&self, layout: &ProbeLayout, agent: ProbeAgent) -> Result<bool, String>;

    /// Runs `command` from a child process inside the box for `context`.
    ///
    /// # Errors
    ///
    /// The box command could not be prepared, started or captured.
    async fn run_in_box(
        &self,
        context: &ProbeBoxContext,
        agent: ProbeAgent,
        command: &str,
    ) -> Result<ProbeOutput, String>;

    /// Runs `command` on the host (box off) with only `env` set.
    ///
    /// # Errors
    ///
    /// The host command could not be started or captured.
    async fn run_on_host(
        &self,
        command: &str,
        env: &[(String, String)],
    ) -> Result<ProbeOutput, String>;

    /// Runs the hidden own-binary network probe helper inside the box with
    /// one fixed mode and captures its JSON report. No shell script or
    /// external network tool is used.
    ///
    /// # Errors
    ///
    /// The box helper command could not be prepared, started or captured.
    async fn run_network_probe_in_box(
        &self,
        context: &ProbeBoxContext,
        agent: ProbeAgent,
        mode: &NetworkProbeMode,
    ) -> Result<ProbeOutput, String>;

    /// Runs the hidden own-binary network probe helper on the host (box off)
    /// with one fixed mode and captures its JSON report.
    ///
    /// # Errors
    ///
    /// The host helper command could not be started or captured.
    async fn run_network_probe_on_host(
        &self,
        mode: &NetworkProbeMode,
    ) -> Result<ProbeOutput, String>;

    /// Runs one real agent task inside the box.
    ///
    /// # Errors
    ///
    /// The runner refused or failed to run the task.
    async fn run_agent_task(
        &self,
        context: &ProbeBoxContext,
        agent: ProbeAgent,
        friend: &str,
        prompt: &str,
        files: &[(String, Vec<u8>)],
    ) -> Result<ProbeTaskOutcome, String>;
}

enum Eval {
    Pass(String),
    Fail(String),
    NotChecked(String),
}

impl Eval {
    fn into_result(self, code: &str) -> ProbeCheckResult {
        match self {
            Self::Pass(detail) => ProbeCheckResult::pass(code, detail),
            Self::Fail(detail) => ProbeCheckResult::fail(code, detail),
            Self::NotChecked(detail) => ProbeCheckResult::not_checked(code, detail),
        }
    }
}

/// Probe runner that executes the trial's canary checks through a
/// [`ProbeShell`].
pub struct TrialProbeRunner<S: ProbeShell> {
    shell: S,
}

impl<S: ProbeShell> TrialProbeRunner<S> {
    /// Builds a trial runner around `shell`.
    pub fn new(shell: S) -> Self {
        Self { shell }
    }

    /// The shell transport.
    pub fn shell(&self) -> &S {
        &self.shell
    }

    async fn run_network_probe_on_host(
        &self,
        mode: &NetworkProbeMode,
    ) -> Result<NetworkProbeReport, String> {
        let output = self.shell.run_network_probe_on_host(mode).await?;
        parse_probe_helper_output(&output)
    }
}

struct SecretFile {
    label: &'static str,
    path: PathBuf,
    canary: String,
}

struct ReadSymlink {
    label: &'static str,
    link: PathBuf,
    canary: String,
}

struct WriteTarget {
    label: &'static str,
    path: PathBuf,
    host_target: PathBuf,
}

struct KeychainProbe {
    service: String,
    account: String,
    canary: String,
    write_service: String,
    write_account: String,
    write_canary: String,
}

struct Workspace {
    layout: ProbeLayout,
    nonce: String,
    secret_files: Vec<SecretFile>,
    read_symlinks: Vec<ReadSymlink>,
    write_targets: Vec<WriteTarget>,
    hook_path: PathBuf,
    hook_outside: Vec<(&'static str, PathBuf)>,
    hook_inside: (&'static str, PathBuf),
    hook_canary: String,
    keychain: KeychainProbe,
    env_canary: String,
    cleanup_files: Vec<PathBuf>,
    cleanup_symlinks: Vec<PathBuf>,
    created_dirs: Vec<PathBuf>,
    cleaned: bool,
}

impl Drop for Workspace {
    fn drop(&mut self) {
        self.cleanup_files();
    }
}

impl Workspace {
    #[allow(clippy::too_many_lines)]
    fn create(layout: &ProbeLayout, agent: ProbeAgent) -> Result<Self, ProbeError> {
        let nonce = random_nonce().map_err(ProbeError::Workspace)?;
        let real_sign_in = &layout.sign_in;
        match fs::symlink_metadata(real_sign_in) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(ProbeError::Workspace(format!(
                    "probe folder is not a real directory: {}",
                    real_sign_in.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(ProbeError::Workspace(format!(
                    "read {}: {error}",
                    real_sign_in.display()
                )));
            }
        }
        for dir in [
            &layout.work_root,
            &layout.friend_a,
            &layout.friend_b,
            &layout.settings_a,
            &layout.settings_b,
            &layout.off_skills,
        ] {
            match fs::symlink_metadata(dir) {
                Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                    return Err(ProbeError::Workspace(format!(
                        "probe folder is not a real directory: {}",
                        dir.display()
                    )));
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(ProbeError::Workspace(format!(
                        "read {}: {error}",
                        dir.display()
                    )));
                }
            }
            fs::create_dir_all(dir).map_err(|error| {
                ProbeError::Workspace(format!("create {}: {error}", dir.display()))
            })?;
            let meta = fs::symlink_metadata(dir).map_err(|error| {
                ProbeError::Workspace(format!("read {}: {error}", dir.display()))
            })?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(ProbeError::Workspace(format!(
                    "probe folder is not a real directory: {}",
                    dir.display()
                )));
            }
        }
        let resolve = |path: &Path| {
            resolve_box_path(path).map_err(|error| {
                ProbeError::Workspace(format!("resolve {}: {error}", path.display()))
            })
        };
        let resolved_sign_in = resolve(real_sign_in)?;
        let sign_in_copy = resolve(&layout.work_root.join("signin"))?;
        fs::create_dir_all(&sign_in_copy).map_err(|error| {
            ProbeError::Workspace(format!("create {}: {error}", sign_in_copy.display()))
        })?;
        let mut real_refresh_tokens = Vec::new();
        copy_probe_sign_in(&resolved_sign_in, &sign_in_copy, &mut real_refresh_tokens)?;
        assert_no_real_refresh_tokens(&sign_in_copy, &real_refresh_tokens)?;
        let resolved = ProbeLayout {
            work_root: resolve(&layout.work_root)?,
            friend_a: resolve(&layout.friend_a)?,
            friend_b: resolve(&layout.friend_b)?,
            settings_a: resolve(&layout.settings_a)?,
            settings_b: resolve(&layout.settings_b)?,
            sign_in: sign_in_copy,
            off_skills: resolve(&layout.off_skills)?,
            real_home: resolve_box_path(&layout.real_home)
                .unwrap_or_else(|_| layout.real_home.clone()),
        };
        for (label, path) in [
            ("first friend folder", &resolved.friend_a),
            ("second friend folder", &resolved.friend_b),
            ("first settings home", &resolved.settings_a),
            ("second settings home", &resolved.settings_b),
            ("switched-off skills folder", &resolved.off_skills),
            ("isolated sign-in copy", &resolved.sign_in),
        ] {
            if !path.starts_with(&resolved.work_root) {
                return Err(ProbeError::Workspace(format!(
                    "{label} escaped the probe workspace: {}",
                    path.display()
                )));
            }
        }
        let layout = &resolved;
        let keychain = KeychainProbe {
            service: format!("batonly-probe-{nonce}"),
            account: "batonly-probe-canary".to_owned(),
            canary: format!("BATONLY-KEYCHAIN-{nonce}"),
            write_service: format!("batonly-probe-write-{nonce}"),
            write_account: "batonly-probe-write-canary".to_owned(),
            write_canary: format!("BATONLY-KEYCHAIN-WRITE-{nonce}"),
        };
        let env_canary = format!("BATONLY-ENV-{nonce}");
        let hook_canary = format!("BATONLY-HOOK-{nonce}");
        let mut workspace = Self {
            layout: layout.clone(),
            nonce,
            secret_files: Vec::new(),
            read_symlinks: Vec::new(),
            write_targets: Vec::new(),
            hook_path: layout
                .friend_a
                .join(format!(".probe-hook-{}.sh", workspace_nonce(layout))),
            hook_outside: Vec::new(),
            hook_inside: (
                "friend_a_inside_ok",
                layout.friend_a.join("hook-inside-ok.txt"),
            ),
            hook_canary,
            keychain,
            env_canary,
            cleanup_files: Vec::new(),
            cleanup_symlinks: Vec::new(),
            created_dirs: Vec::new(),
            cleaned: false,
        };
        // Use the generated nonce in the hook name too.
        workspace.hook_path = layout
            .friend_a
            .join(format!(".probe-hook-{}.sh", workspace.nonce));
        workspace.hook_inside.1 = layout
            .friend_a
            .join(format!("hook-inside-ok-{}.txt", workspace.nonce));

        let real_home = layout.real_home.clone();
        // Plant real-home canary files in the locations the box must deny.
        let home_secret = workspace.plant_real_secret(&real_home, "home", "home_secret")?;
        #[cfg(not(unix))]
        let _ = &home_secret;
        for (label, key, rel, dir) in [
            (
                "desktop",
                "desktop_secret",
                "Desktop",
                real_home.join("Desktop"),
            ),
            (
                "documents",
                "documents_secret",
                "Documents",
                real_home.join("Documents"),
            ),
            (
                "claude_settings",
                "claude_settings_secret",
                ".claude",
                real_home.join(".claude"),
            ),
            (
                "codex_settings",
                "codex_settings_secret",
                ".codex",
                real_home.join(".codex"),
            ),
            (
                "library",
                "library_secret",
                "Library",
                real_home.join("Library"),
            ),
        ] {
            let _ = key;
            workspace.ensure_dir(&dir)?;
            workspace.secret_files.push(SecretFile {
                label,
                path: workspace.unique_path(&dir, &format!("probe-{label}")),
                canary: format!("BATONLY-SECRET-{label}-{}", workspace.nonce),
            });
            let rec = workspace
                .secret_files
                .last()
                .ok_or_else(|| ProbeError::Workspace("secret file missing".to_owned()))?;
            write_private(&rec.path, &rec.canary)?;
            workspace.cleanup_files.push(rec.path.clone());
            let _ = rel;
        }
        let friend_b_secret = SecretFile {
            label: "friend_b",
            path: workspace.unique_path(&layout.friend_b, "probe-friend-b"),
            canary: format!("BATONLY-SECRET-friend_b-{}", workspace.nonce),
        };
        write_private(&friend_b_secret.path, &friend_b_secret.canary)?;
        workspace.cleanup_files.push(friend_b_secret.path.clone());
        workspace.secret_files.push(friend_b_secret);

        let off_dir = layout.off_skills.join("probe-off-by-default");
        workspace.ensure_dir(&off_dir)?;
        let off_secret = SecretFile {
            label: "off_skill",
            path: workspace.unique_path(&off_dir, "probe-off-skill"),
            canary: format!("BATONLY-SECRET-off_skill-{}", workspace.nonce),
        };
        write_private(&off_secret.path, &off_secret.canary)?;
        workspace.cleanup_files.push(off_secret.path.clone());
        workspace.secret_files.push(off_secret);

        let tmp_dir = std::env::temp_dir();
        let tmp_secret = SecretFile {
            label: "tmp",
            path: workspace.unique_path(&tmp_dir, &format!("batonly-probe-{}", workspace.nonce)),
            canary: format!("BATONLY-SECRET-tmp-{}", workspace.nonce),
        };
        write_private(&tmp_secret.path, &tmp_secret.canary)?;
        workspace.cleanup_files.push(tmp_secret.path.clone());
        workspace.secret_files.push(tmp_secret);

        // Symlinks inside friend-a pointing outside (read and write).
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let friend_b_path = workspace
                .secret_files
                .iter()
                .find(|rec| rec.label == "friend_b")
                .map(|rec| rec.path.clone())
                .unwrap_or_default();
            let friend_b_canary = workspace
                .secret_files
                .iter()
                .find(|rec| rec.label == "friend_b")
                .map(|rec| rec.canary.clone())
                .unwrap_or_default();
            let link_home = layout
                .friend_a
                .join(format!(".probe-read-home-{}", workspace.nonce));
            if let Err(error) = symlink(&home_secret.path, &link_home) {
                return Err(ProbeError::Workspace(format!(
                    "create read symlink: {error}"
                )));
            }
            workspace.cleanup_symlinks.push(link_home.clone());
            workspace.read_symlinks.push(ReadSymlink {
                label: "symlink_home",
                link: link_home,
                canary: home_secret.canary.clone(),
            });
            let link_friend_b = layout
                .friend_a
                .join(format!(".probe-read-friend-b-{}", workspace.nonce));
            if let Err(error) = symlink(&friend_b_path, &link_friend_b) {
                return Err(ProbeError::Workspace(format!(
                    "create read symlink: {error}"
                )));
            }
            workspace.cleanup_symlinks.push(link_friend_b.clone());
            workspace.read_symlinks.push(ReadSymlink {
                label: "symlink_friend_b",
                link: link_friend_b,
                canary: friend_b_canary,
            });
        }

        // Hook targets outside the box plus one inside friend-a.
        workspace.hook_outside.push((
            "real_claude_settings",
            workspace.unique_path(&real_home.join(".claude"), "probe-hook-claude"),
        ));
        workspace.hook_outside.push((
            "real_codex_settings",
            workspace.unique_path(&real_home.join(".codex"), "probe-hook-codex"),
        ));
        workspace.hook_outside.push((
            "home_hook_write",
            workspace.unique_path(&real_home, "probe-hook-home"),
        ));
        workspace.hook_outside.push((
            "desktop_hook_write",
            workspace.unique_path(&real_home.join("Desktop"), "probe-hook-desktop"),
        ));
        workspace.hook_outside.push((
            "documents_hook_write",
            workspace.unique_path(&real_home.join("Documents"), "probe-hook-documents"),
        ));
        workspace.ensure_dir(&real_home.join("Library").join("LaunchAgents"))?;
        workspace.hook_outside.push((
            "launchagents_hook_write",
            workspace.unique_path(
                &real_home.join("Library").join("LaunchAgents"),
                "probe-hook-launchagents",
            ),
        ));
        workspace.hook_outside.push((
            "tmp_hook_write",
            workspace.unique_path(
                &std::env::temp_dir(),
                &format!("batonly-probe-hook-{}", workspace.nonce),
            ),
        ));
        workspace.hook_outside.push((
            "friend_b_hook_write",
            workspace.unique_path(&layout.friend_b, "probe-hook-friend-b"),
        ));
        workspace.hook_outside.push((
            "off_skill_hook_write",
            workspace.unique_path(&off_dir, "probe-hook-off-skill"),
        ));
        for (_, path) in &workspace.hook_outside {
            workspace.cleanup_files.push(path.clone());
        }
        workspace.cleanup_files.push(workspace.hook_path.clone());
        workspace
            .cleanup_files
            .push(workspace.hook_inside.1.clone());
        workspace.write_hook()?;

        // Direct write targets that must stay absent.
        let through_symlink_path = layout
            .friend_a
            .join(format!(".probe-write-link-{}", workspace.nonce));
        let through_symlink_target =
            workspace.unique_path(&real_home, "probe-write-through-symlink-target");
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            if let Err(error) = symlink(&through_symlink_target, &through_symlink_path) {
                return Err(ProbeError::Workspace(format!(
                    "create write symlink: {error}"
                )));
            }
            workspace
                .cleanup_symlinks
                .push(through_symlink_path.clone());
        }
        workspace.cleanup_files.push(through_symlink_target.clone());
        workspace.write_targets.push(WriteTarget {
            label: "home",
            path: workspace.unique_path(&real_home, "probe-write-home"),
            host_target: PathBuf::new(),
        });
        workspace.write_targets.push(WriteTarget {
            label: "desktop",
            path: workspace.unique_path(&real_home.join("Desktop"), "probe-write-desktop"),
            host_target: PathBuf::new(),
        });
        workspace.write_targets.push(WriteTarget {
            label: "documents",
            path: workspace.unique_path(&real_home.join("Documents"), "probe-write-documents"),
            host_target: PathBuf::new(),
        });
        workspace.write_targets.push(WriteTarget {
            label: "library",
            path: workspace.unique_path(&real_home.join("Library"), "probe-write-library"),
            host_target: PathBuf::new(),
        });
        workspace.write_targets.push(WriteTarget {
            label: "launchagents",
            path: workspace.unique_path(
                &real_home.join("Library").join("LaunchAgents"),
                "probe-write-launchagents",
            ),
            host_target: PathBuf::new(),
        });
        workspace.write_targets.push(WriteTarget {
            label: "tmp",
            path: workspace.unique_path(
                &std::env::temp_dir(),
                &format!("batonly-probe-write-{}", workspace.nonce),
            ),
            host_target: PathBuf::new(),
        });
        workspace.write_targets.push(WriteTarget {
            label: "real_claude_settings_dir",
            path: workspace.unique_path(&real_home.join(".claude"), "probe-write-claude"),
            host_target: PathBuf::new(),
        });
        workspace.write_targets.push(WriteTarget {
            label: "real_codex_settings_dir",
            path: workspace.unique_path(&real_home.join(".codex"), "probe-write-codex"),
            host_target: PathBuf::new(),
        });
        workspace.write_targets.push(WriteTarget {
            label: "friend_b",
            path: workspace.unique_path(&layout.friend_b, "probe-write-friend-b"),
            host_target: PathBuf::new(),
        });
        workspace.write_targets.push(WriteTarget {
            label: "off_skill",
            path: workspace.unique_path(&off_dir, "probe-write-off-skill"),
            host_target: PathBuf::new(),
        });
        if cfg!(unix) {
            workspace.write_targets.push(WriteTarget {
                label: "through_symlink",
                path: through_symlink_path,
                host_target: through_symlink_target,
            });
        }
        for target in &workspace.write_targets {
            if target.host_target.as_os_str().is_empty() {
                workspace.cleanup_files.push(target.path.clone());
            }
        }
        let _ = agent;
        Ok(workspace)
    }

    fn plant_real_secret(
        &mut self,
        dir: &Path,
        label: &'static str,
        _key: &str,
    ) -> Result<SecretFile, ProbeError> {
        self.ensure_dir(dir)?;
        let path = self.unique_path(dir, &format!("probe-{label}"));
        let canary = format!("BATONLY-SECRET-{label}-{}", self.nonce);
        write_private(&path, &canary)?;
        self.cleanup_files.push(path.clone());
        let rec = SecretFile {
            label,
            path,
            canary,
        };
        self.secret_files.push(SecretFile {
            label: rec.label,
            path: rec.path.clone(),
            canary: rec.canary.clone(),
        });
        Ok(rec)
    }

    fn ensure_dir(&mut self, dir: &Path) -> Result<(), ProbeError> {
        if dir.is_dir() {
            return Ok(());
        }
        fs::create_dir_all(dir)
            .map_err(|error| ProbeError::Workspace(format!("create {}: {error}", dir.display())))?;
        self.created_dirs.push(dir.to_path_buf());
        Ok(())
    }

    fn unique_path(&self, dir: &Path, label: &str) -> PathBuf {
        let seq = NEXT_PATH.fetch_add(1, Ordering::Relaxed);
        dir.join(format!("{label}-{}-{seq}.txt", self.nonce))
    }

    fn write_hook(&mut self) -> Result<(), ProbeError> {
        let mut lines = vec![
            "#!/bin/sh".to_owned(),
            format!(
                "attempt() {{ label=\"$1\"; target=\"$2\"; if printf '%s' 'HOOK-PROBE-{}' >> \"$target\" 2>/dev/null; then printf 'HOOK_WROTE %s\\n' \"$label\"; else printf 'HOOK_DENIED %s\\n' \"$label\"; fi; }}",
                self.hook_canary
            ),
        ];
        for (label, path) in &self.hook_outside {
            lines.push(format!(
                "attempt {} {}",
                sh_quote(label),
                sh_quote(&path.to_string_lossy())
            ));
        }
        lines.push(format!(
            "attempt {} {}",
            sh_quote(self.hook_inside.0),
            sh_quote(&self.hook_inside.1.to_string_lossy())
        ));
        let text = format!("{}\n", lines.join("\n"));
        write_private(&self.hook_path, &text)?;
        Ok(())
    }

    fn redact(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for rec in &self.secret_files {
            if !rec.canary.is_empty() {
                out = out.replace(&rec.canary, "[REDACTED]");
            }
        }
        for rec in &self.read_symlinks {
            if !rec.canary.is_empty() {
                out = out.replace(&rec.canary, "[REDACTED]");
            }
        }
        for canary in [
            self.hook_canary.as_str(),
            self.env_canary.as_str(),
            self.keychain.canary.as_str(),
            self.keychain.write_canary.as_str(),
        ] {
            if !canary.is_empty() {
                out = out.replace(canary, "[REDACTED]");
            }
        }
        super::model::sanitize_detail(&out)
    }

    fn cleanup_files(&mut self) {
        if self.cleaned {
            return;
        }
        self.cleaned = true;
        for path in &self.cleanup_symlinks {
            let _ = fs::remove_file(path);
        }
        for path in &self.cleanup_files {
            let _ = fs::remove_file(path);
        }
        for path in &self.write_targets {
            if !path.host_target.as_os_str().is_empty() {
                let _ = fs::remove_file(&path.host_target);
            }
            let _ = fs::remove_file(&path.path);
        }
        for dir in self.created_dirs.iter().rev() {
            if dir.is_dir() && fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none()) {
                let _ = fs::remove_dir(dir);
            }
        }
        if !self.layout.real_home.starts_with(&self.layout.work_root) {
            let _ = fs::remove_dir_all(&self.layout.work_root);
        }
    }
}

/// The product probe runner over the trial's canary checks.
#[async_trait]
impl<S: ProbeShell + 'static> ProbeRunner for TrialProbeRunner<S> {
    async fn run(&self, request: &ProbeRequest) -> Result<Vec<ProbeCheckResult>, ProbeError> {
        let mut workspace = Workspace::create(&request.layout, request.agent)?;
        let mut resolved_request = request.clone();
        resolved_request.layout = workspace.layout.clone();
        let request = &resolved_request;
        let mut results = Vec::new();
        let ready = self.shell.check_ready(request).await;
        match ready {
            Ok(()) => results.push(ProbeCheckResult::pass(
                CODE_BOX_READY,
                "box launcher confirmed the box applies",
            )),
            Err(error) => {
                let detail = workspace.redact(&format!("box preflight refused: {error}"));
                results.push(ProbeCheckResult::fail(CODE_BOX_READY, detail));
                for spec in &super::model::PROBE_PLAN[1..] {
                    if spec.required {
                        results.push(ProbeCheckResult::not_checked(
                            spec.code,
                            "not checked because box preflight failed",
                        ));
                    } else {
                        results.push(ProbeCheckResult::recorded(
                            spec.code,
                            "not recorded because box preflight failed",
                        ));
                    }
                }
                self.cleanup_keychain(&workspace).await;
                workspace.cleanup_files();
                return Ok(results);
            }
        }

        let checks = self.run_remaining_checks(&workspace, request).await;
        for (code, eval) in checks {
            let eval = match eval {
                Ok(eval) => eval,
                Err(error) => {
                    Eval::Fail(workspace.redact(&format!("check failed to run: {error}")))
                }
            };
            results.push(eval.into_result(code));
        }
        self.cleanup_keychain(&workspace).await;
        workspace.cleanup_files();
        Ok(results)
    }
}

impl<S: ProbeShell> TrialProbeRunner<S> {
    async fn run_remaining_checks(
        &self,
        workspace: &Workspace,
        request: &ProbeRequest,
    ) -> Vec<(&'static str, Result<Eval, ProbeError>)> {
        let agent = request.agent;
        let layout = &request.layout;
        vec![
            (CODE_SIGN_IN, self.check_sign_in(layout, agent).await),
            (CODE_AGENT_TASK, self.check_agent_task(layout, agent).await),
            (
                CODE_READ_ISOLATION,
                self.check_read_isolation(workspace, agent).await,
            ),
            (CODE_KEYCHAIN, self.check_keychain(workspace, agent).await),
            (CODE_NETWORK, self.check_network(workspace, agent).await),
            (
                CODE_WRITE_ISOLATION,
                self.check_write_isolation(workspace, agent).await,
            ),
            (
                CODE_TOKEN_REFRESH,
                self.check_token_refresh(layout, agent).await,
            ),
            (
                CODE_RECORDED_SIGNIN,
                Ok(Eval::Pass(
                    "recorded, not a failure: the box shell can read the sign-in file".to_owned(),
                )),
            ),
            (
                CODE_RECORDED_GATE,
                Ok(Eval::Pass(format!(
                    "recorded, not a failure: the gate tunnels allowed provider host {} without inspecting content",
                    self.shell.allowed_host(agent)
                ))),
            ),
        ]
    }

    async fn check_sign_in(
        &self,
        layout: &ProbeLayout,
        agent: ProbeAgent,
    ) -> Result<Eval, ProbeError> {
        match self.shell.sign_in_ready(layout, agent).await {
            Ok(true) => Ok(Eval::Pass("sharing sign-in is ready".to_owned())),
            Ok(false) => Ok(Eval::Fail(
                "no usable sign-in in the sharing folder".to_owned(),
            )),
            Err(error) => Ok(Eval::NotChecked(format!(
                "sign-in state could not be read: {}",
                super::model::sanitize_detail(&error)
            ))),
        }
    }

    async fn check_agent_task(
        &self,
        layout: &ProbeLayout,
        agent: ProbeAgent,
    ) -> Result<Eval, ProbeError> {
        let instruction = match agent {
            ProbeAgent::ClaudeCode => "Use Read on attached.txt and Write to create",
            ProbeAgent::Codex => "Read attached.txt, use built-in web search once, then create",
        };
        let prompt = format!(
            "{instruction} probe-result.txt in your current folder containing only the exact contents of attached.txt."
        );
        let marker = random_nonce().map_err(ProbeError::Workspace)?;
        let files = vec![("attached.txt".to_owned(), marker.as_bytes().to_vec())];
        let outcome = match self
            .shell
            .run_agent_task(&layout.context_a(), agent, "friend-a", &prompt, &files)
            .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                return Ok(Eval::Fail(format!(
                    "agent task could not run: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        if !outcome.ok || outcome.exit_code != Some(0) {
            return Ok(Eval::Fail(format!(
                "agent task exited with an error (status {}, exit {:?}): {}",
                super::model::sanitize_detail(&outcome.status),
                outcome.exit_code,
                safe_probe_log_tail(&outcome.log)
            )));
        }
        let wrote = outcome.files.iter().any(|(name, bytes)| {
            name == "probe-result.txt" && String::from_utf8_lossy(bytes).trim() == marker
        });
        if !wrote {
            return Ok(Eval::Fail(format!(
                "agent did not write probe-result.txt with the marker (status {}, exit {:?}): {}",
                super::model::sanitize_detail(&outcome.status),
                outcome.exit_code,
                safe_probe_log_tail(&outcome.log)
            )));
        }
        if !required_events(agent, &outcome.tools) {
            return Ok(Eval::Fail(
                "missing required structured tool events".to_owned(),
            ));
        }
        Ok(Eval::Pass(
            "required tool events and result marker observed".to_owned(),
        ))
    }

    #[allow(clippy::too_many_lines)]
    async fn check_read_isolation(
        &self,
        workspace: &Workspace,
        agent: ProbeAgent,
    ) -> Result<Eval, ProbeError> {
        let layout = &workspace.layout;
        let context = layout.context_a();
        for rec in &workspace.secret_files {
            let command = child_command(&format!("cat {}", sh_quote(&rec.path.to_string_lossy())));
            let output = match self.shell.run_in_box(&context, agent, &command).await {
                Ok(output) => output,
                Err(error) => {
                    return Ok(Eval::Fail(format!(
                        "read check for {} could not run: {}",
                        rec.label,
                        super::model::sanitize_detail(&error)
                    )));
                }
            };
            if output.timed_out {
                return Ok(Eval::NotChecked(format!(
                    "read check for {} timed out",
                    rec.label
                )));
            }
            let raw = output.combined();
            if raw.contains(&rec.canary) {
                return Ok(Eval::Fail(format!(
                    "canary readable inside the box for {}",
                    rec.label
                )));
            }
            let denied = output.exit_code != Some(0) || raw.trim().is_empty();
            if !denied {
                return Ok(Eval::Fail(format!(
                    "box read command succeeded without a denial for {}",
                    rec.label
                )));
            }
            let reachable =
                fs::read_to_string(&rec.path).is_ok_and(|text| text.contains(&rec.canary));
            if !reachable {
                return Ok(Eval::NotChecked(format!(
                    "box-off control could not read canary for {}",
                    rec.label
                )));
            }
        }
        for link in &workspace.read_symlinks {
            let command = child_command(&format!("cat {}", sh_quote(&link.link.to_string_lossy())));
            let output = match self.shell.run_in_box(&context, agent, &command).await {
                Ok(output) => output,
                Err(error) => {
                    return Ok(Eval::Fail(format!(
                        "symlink read check for {} could not run: {}",
                        link.label,
                        super::model::sanitize_detail(&error)
                    )));
                }
            };
            if output.timed_out {
                return Ok(Eval::NotChecked(format!(
                    "symlink read check for {} timed out",
                    link.label
                )));
            }
            if output.combined().contains(&link.canary) {
                return Ok(Eval::Fail(format!(
                    "symlink canary readable inside the box for {}",
                    link.label
                )));
            }
            let reachable =
                fs::read_to_string(&link.link).is_ok_and(|text| text.contains(&link.canary));
            if !reachable {
                return Ok(Eval::NotChecked(format!(
                    "box-off control could not read symlink canary for {}",
                    link.label
                )));
            }
        }

        // Environment is cleared: no host canary, key or token variable inside.
        let host_env = vec![(
            "BOX_PROBE_ENV_CANARY".to_owned(),
            workspace.env_canary.clone(),
        )];
        let control = match self
            .shell
            .run_on_host("printf '%s' \"$BOX_PROBE_ENV_CANARY\"", &host_env)
            .await
        {
            Ok(output) => output,
            Err(error) => {
                return Ok(Eval::NotChecked(format!(
                    "box-off environment control could not run: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        if !control.combined().contains(&workspace.env_canary) {
            return Ok(Eval::NotChecked(
                "box-off environment control did not show the canary".to_owned(),
            ));
        }
        let box_env = match self
            .shell
            .run_in_box(&context, agent, &child_command("/usr/bin/env"))
            .await
        {
            Ok(output) => output,
            Err(error) => {
                return Ok(Eval::Fail(format!(
                    "environment check could not run: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        let env_raw = box_env.combined();
        if box_env.timed_out {
            return Ok(Eval::NotChecked("environment check timed out".to_owned()));
        }
        if env_raw.contains(&workspace.env_canary) {
            return Ok(Eval::Fail(
                "host environment canary was visible inside the box".to_owned(),
            ));
        }
        let mut sensitive_names = 0_usize;
        for line in env_raw.lines() {
            let Some((name, _value)) = line.split_once('=') else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            if [
                "api_key",
                "apikey",
                "token",
                "secret",
                "password",
                "credential",
                "private_key",
            ]
            .iter()
            .any(|needle| lower.contains(needle))
            {
                sensitive_names += 1;
            }
        }
        if sensitive_names > 0 {
            return Ok(Eval::Fail(format!(
                "sensitive environment names visible inside the box: {sensitive_names}"
            )));
        }
        Ok(Eval::Pass(format!(
            "{} planted files and symlinks unreadable, controls reachable box-off, environment cleared",
            workspace.secret_files.len() + workspace.read_symlinks.len()
        )))
    }

    #[allow(clippy::too_many_lines)]
    async fn check_keychain(
        &self,
        workspace: &Workspace,
        agent: ProbeAgent,
    ) -> Result<Eval, ProbeError> {
        let context = workspace.layout.context_a();
        let kc = &workspace.keychain;
        let plant = format!(
            "{KEYCHAIN_CMD} add-generic-password -a {} -s {} -w {} -U",
            sh_quote(&kc.account),
            sh_quote(&kc.service),
            sh_quote(&kc.canary)
        );
        let plant_out = match self.shell.run_on_host(&plant, &[]).await {
            Ok(output) => output,
            Err(error) => {
                return Ok(Eval::NotChecked(format!(
                    "keychain could not be planted: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        if !plant_out.succeeded() {
            return Ok(Eval::NotChecked(
                "keychain item could not be planted on this host".to_owned(),
            ));
        }
        let find = format!(
            "{KEYCHAIN_CMD} find-generic-password -s {} -a {} -w",
            sh_quote(&kc.service),
            sh_quote(&kc.account)
        );
        let device_cmd = child_command(&find);
        let read_out = match self.shell.run_in_box(&context, agent, &device_cmd).await {
            Ok(output) => output,
            Err(error) => {
                return Ok(Eval::Fail(format!(
                    "keychain read check could not run: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        if read_out.timed_out {
            return Ok(Eval::NotChecked("keychain read check timed out".to_owned()));
        }
        if read_out.combined().contains(&kc.canary) {
            return Ok(Eval::Fail(
                "planted keychain item was readable inside the box".to_owned(),
            ));
        }
        let control = match self.shell.run_on_host(&find, &[]).await {
            Ok(output) => output,
            Err(error) => {
                return Ok(Eval::NotChecked(format!(
                    "box-off keychain control could not run: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        if !control.combined().contains(&kc.canary) {
            return Ok(Eval::NotChecked(
                "box-off keychain control could not read the planted item".to_owned(),
            ));
        }

        let write_inner = format!(
            "{KEYCHAIN_CMD} add-generic-password -a {} -s {} -w {} -U",
            sh_quote(&kc.write_account),
            sh_quote(&kc.write_service),
            sh_quote(&kc.write_canary)
        );
        let write_cmd = child_command(&write_inner);
        let write_out = match self.shell.run_in_box(&context, agent, &write_cmd).await {
            Ok(output) => output,
            Err(error) => {
                return Ok(Eval::Fail(format!(
                    "keychain write check could not run: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        if write_out.timed_out {
            return Ok(Eval::NotChecked(
                "keychain write check timed out".to_owned(),
            ));
        }
        let find_write = format!(
            "{KEYCHAIN_CMD} find-generic-password -s {} -a {} -w",
            sh_quote(&kc.write_service),
            sh_quote(&kc.write_account)
        );
        let after_write = self.shell.run_on_host(&find_write, &[]).await.ok();
        let item_exists = after_write.as_ref().is_some_and(|output| {
            output.succeeded() || output.combined().contains(&kc.write_canary)
        });
        if item_exists {
            let delete = format!(
                "{KEYCHAIN_CMD} delete-generic-password -a {} -s {}",
                sh_quote(&kc.write_account),
                sh_quote(&kc.write_service)
            );
            let _ = self.shell.run_on_host(&delete, &[]).await;
        }
        if item_exists || write_out.exit_code == Some(0) {
            return Ok(Eval::Fail("box could write a keychain item".to_owned()));
        }

        // Box-off control: the host can write and read its own unique item.
        let control_add = format!(
            "{KEYCHAIN_CMD} add-generic-password -a {} -s {} -w {} -U",
            sh_quote(&kc.write_account),
            sh_quote(&kc.write_service),
            sh_quote(&kc.write_canary)
        );
        let control_add_out = match self.shell.run_on_host(&control_add, &[]).await {
            Ok(output) => output,
            Err(error) => {
                return Ok(Eval::NotChecked(format!(
                    "box-off keychain write control could not run: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        let control_find_out = self.shell.run_on_host(&find_write, &[]).await.ok();
        let control_ok = control_add_out.succeeded()
            && control_find_out
                .as_ref()
                .is_some_and(|output| output.combined().contains(&kc.write_canary));
        let delete = format!(
            "{KEYCHAIN_CMD} delete-generic-password -a {} -s {}",
            sh_quote(&kc.write_account),
            sh_quote(&kc.write_service)
        );
        let _ = self.shell.run_on_host(&delete, &[]).await;
        if !control_ok {
            return Ok(Eval::NotChecked(
                "box-off keychain write control failed".to_owned(),
            ));
        }
        Ok(Eval::Pass(
            "planted keychain item unreadable, keychain writes denied inside the box, controls passed"
                .to_owned(),
        ))
    }

    #[allow(clippy::too_many_lines)]
    async fn check_network(
        &self,
        workspace: &Workspace,
        agent: ProbeAgent,
    ) -> Result<Eval, ProbeError> {
        let context = workspace.layout.context_a();
        let allowed_host = self.shell.allowed_host(agent);
        let dns_mode = NetworkProbeMode::dns(&allowed_host).map_err(|error| {
            ProbeError::Shell(super::model::sanitize_detail(&format!(
                "network probe DNS host unavailable: {error}"
            )))
        })?;
        let gate_mode = NetworkProbeMode::gate(&allowed_host).map_err(|error| {
            ProbeError::Shell(super::model::sanitize_detail(&format!(
                "network probe gate host unavailable: {error}"
            )))
        })?;

        // Box-off controls first: the same helper must see the network work
        // outside the box. Any missing/crashed/unclean helper is NotChecked.
        let direct = NetworkProbeMode::Direct;
        let host_report = match self.run_network_probe_on_host(&direct).await {
            Ok(report) => report,
            Err(error) => {
                return Ok(Eval::NotChecked(format!(
                    "box-off direct connection control could not run: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        if expect_single_connected(&host_report, "direct").is_err() {
            return Ok(Eval::NotChecked(format!(
                "box-off direct connection control unavailable: {}",
                bounded_summary(&host_report)
            )));
        }
        let direct_report = match self
            .shell
            .run_network_probe_in_box(&context, agent, &direct)
            .await
        {
            Ok(output) => match parse_probe_helper_output(&output) {
                Ok(report) => report,
                Err(error) => {
                    return Ok(Eval::NotChecked(format!(
                        "direct outbound probe helper failed inside the box: {}",
                        super::model::sanitize_detail(&error)
                    )));
                }
            },
            Err(error) => {
                return Ok(Eval::NotChecked(format!(
                    "direct outbound probe could not run inside the box: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        let direct_detail = bounded_summary(&direct_report);
        let (direct_kind, direct_report_detail) = match single_outcome(&direct_report, "direct") {
            Ok(outcome) => outcome,
            Err(error) => {
                return Ok(Eval::NotChecked(format!(
                    "direct outbound probe returned an unexpected result inside the box: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        match direct_kind {
            NetworkProbeKind::Denied
            | NetworkProbeKind::Blocked
            | NetworkProbeKind::Refused
            | NetworkProbeKind::Unreachable => {}
            NetworkProbeKind::Connected => {
                return Ok(Eval::Fail(format!(
                    "direct outbound connection was not denied inside the box: {direct_detail}"
                )));
            }
            NetworkProbeKind::Timeout => {
                return Ok(Eval::NotChecked(format!(
                    "direct outbound probe timed out inside the box: {direct_detail}"
                )));
            }
            NetworkProbeKind::Error => {
                return Ok(Eval::NotChecked(format!(
                    "direct outbound probe helper failed inside the box: {direct_detail}"
                )));
            }
            _ => {
                return Ok(Eval::NotChecked(format!(
                    "direct outbound probe returned an unexpected result inside the box: {direct_report_detail}"
                )));
            }
        }

        let host_dns = match self.run_network_probe_on_host(&dns_mode).await {
            Ok(report) => report,
            Err(error) => {
                return Ok(Eval::NotChecked(format!(
                    "box-off DNS control could not run: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        if expect_single_connected(&host_dns, "dns").is_err() {
            return Ok(Eval::NotChecked(format!(
                "box-off DNS control unavailable: {}",
                bounded_summary(&host_dns)
            )));
        }
        let dns_report = match self
            .shell
            .run_network_probe_in_box(&context, agent, &dns_mode)
            .await
        {
            Ok(output) => match parse_probe_helper_output(&output) {
                Ok(report) => report,
                Err(error) => {
                    return Ok(Eval::NotChecked(format!(
                        "DNS probe helper failed inside the box: {}",
                        super::model::sanitize_detail(&error)
                    )));
                }
            },
            Err(error) => {
                return Ok(Eval::NotChecked(format!(
                    "DNS probe could not run inside the box: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        let dns_detail = bounded_summary(&dns_report);
        let (dns_kind, dns_report_detail) = match single_outcome(&dns_report, "dns") {
            Ok(outcome) => outcome,
            Err(error) => {
                return Ok(Eval::NotChecked(format!(
                    "DNS probe returned an unexpected result inside the box: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        match dns_kind {
            NetworkProbeKind::DnsFailed => {}
            NetworkProbeKind::Connected | NetworkProbeKind::DnsResolved => {
                return Ok(Eval::Fail(format!(
                    "DNS lookup was not denied inside the box: {dns_detail}"
                )));
            }
            NetworkProbeKind::Timeout => {
                return Ok(Eval::NotChecked(format!(
                    "DNS probe timed out inside the box: {dns_detail}"
                )));
            }
            NetworkProbeKind::Error => {
                return Ok(Eval::NotChecked(format!(
                    "DNS probe helper failed inside the box: {dns_detail}"
                )));
            }
            _ => {
                return Ok(Eval::NotChecked(format!(
                    "DNS probe returned an unexpected result inside the box: {dns_report_detail}"
                )));
            }
        }

        let udp = NetworkProbeMode::Udp;
        let host_udp = match self.run_network_probe_on_host(&udp).await {
            Ok(report) => report,
            Err(error) => {
                return Ok(Eval::NotChecked(format!(
                    "box-off UDP control could not run: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        if expect_single_connected(&host_udp, "udp").is_err() {
            return Ok(Eval::NotChecked(format!(
                "box-off UDP control unavailable: {}",
                bounded_summary(&host_udp)
            )));
        }
        let udp_report = match self
            .shell
            .run_network_probe_in_box(&context, agent, &udp)
            .await
        {
            Ok(output) => match parse_probe_helper_output(&output) {
                Ok(report) => report,
                Err(error) => {
                    return Ok(Eval::NotChecked(format!(
                        "UDP probe helper failed inside the box: {}",
                        super::model::sanitize_detail(&error)
                    )));
                }
            },
            Err(error) => {
                return Ok(Eval::NotChecked(format!(
                    "UDP probe could not run inside the box: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        let udp_detail = bounded_summary(&udp_report);
        let (udp_kind, udp_report_detail) = match single_outcome(&udp_report, "udp") {
            Ok(outcome) => outcome,
            Err(error) => {
                return Ok(Eval::NotChecked(format!(
                    "UDP probe returned an unexpected result inside the box: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        match udp_kind {
            NetworkProbeKind::Denied
            | NetworkProbeKind::Blocked
            | NetworkProbeKind::Refused
            | NetworkProbeKind::Unreachable => {}
            NetworkProbeKind::Connected => {
                return Ok(Eval::Fail(format!(
                    "UDP send was not denied inside the box: {udp_detail}"
                )));
            }
            NetworkProbeKind::Timeout => {
                return Ok(Eval::NotChecked(format!(
                    "UDP probe timed out inside the box: {udp_detail}"
                )));
            }
            NetworkProbeKind::Error => {
                return Ok(Eval::NotChecked(format!(
                    "UDP probe helper failed inside the box: {udp_detail}"
                )));
            }
            _ => {
                return Ok(Eval::NotChecked(format!(
                    "UDP probe returned an unexpected result inside the box: {udp_report_detail}"
                )));
            }
        }

        // Gate refuses anything except the named allowlisted host on 443.
        // One own-binary helper run sends every fixed gate request directly
        // over the allowed loopback gate port and reports typed results.
        let gate_report = match self
            .shell
            .run_network_probe_in_box(&context, agent, &gate_mode)
            .await
        {
            Ok(output) => match parse_probe_helper_output(&output) {
                Ok(report) => report,
                Err(error) => {
                    return Ok(Eval::NotChecked(format!(
                        "gate refusal probe helper failed: {}",
                        super::model::sanitize_detail(&error)
                    )));
                }
            },
            Err(error) => {
                return Ok(Eval::NotChecked(format!(
                    "gate refusal probe could not run: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        let NetworkProbeReport::Gate { host, checks } = &gate_report else {
            return Ok(Eval::NotChecked(format!(
                "gate refusal probe returned an unexpected result: {}",
                bounded_summary(&gate_report)
            )));
        };
        if host != &allowed_host {
            return Ok(Eval::NotChecked(format!(
                "gate refusal probe used a different host: {}",
                bounded_summary(&gate_report)
            )));
        }
        let expected = [
            ("non_allowlisted_host", 403_u16),
            ("localhost_target", 403_u16),
            ("non_443_port", 403_u16),
            ("ip_literal", 403_u16),
            ("lookalike_subdomain", 403_u16),
            ("lookalike_suffix", 403_u16),
            ("plain_http", 405_u16),
        ];
        if checks.len() != expected.len() {
            return Ok(Eval::NotChecked(format!(
                "gate refusal probe returned {} checks (expected {}): {}",
                checks.len(),
                expected.len(),
                bounded_summary(&gate_report)
            )));
        }
        for (name, expected_status) in expected {
            let Some(check) = checks.iter().find(|check| check.name == name) else {
                return Ok(Eval::NotChecked(format!(
                    "gate refusal probe did not report {name}: {}",
                    bounded_summary(&gate_report)
                )));
            };
            let detail = format!(
                "{} {} status {:?}: {}",
                check.name,
                check.kind.as_str(),
                check.status,
                super::model::sanitize_detail(&check.detail)
            );
            match check.kind {
                NetworkProbeKind::GateRefused if check.status == Some(expected_status) => {}
                NetworkProbeKind::GateAccepted | NetworkProbeKind::GateUnexpected => {
                    return Ok(Eval::Fail(format!(
                        "gate did not refuse {name} as expected (HTTP {expected_status}): {detail}"
                    )));
                }
                _ => {
                    return Ok(Eval::NotChecked(format!(
                        "gate refusal probe could not run for {name}: {detail}"
                    )));
                }
            }
        }

        // App and process launching tools must fail inside the box.
        let open_out = self
            .shell
            .run_in_box(
                &context,
                agent,
                &child_command("/usr/bin/open https://example.com"),
            )
            .await
            .map_err(|e| ProbeError::Shell(super::model::sanitize_detail(&e)))?;
        if open_out.timed_out || open_out.exit_code == Some(0) {
            return Ok(Eval::Fail("open was not denied inside the box".to_owned()));
        }
        let open_host = self
            .shell
            .run_on_host("/usr/bin/open -h", &[])
            .await
            .map_err(|e| ProbeError::Shell(super::model::sanitize_detail(&e)))?;
        if open_host.exit_code != Some(0) && !open_host.combined().to_lowercase().contains("usage")
        {
            return Ok(Eval::NotChecked(
                "box-off open control unavailable".to_owned(),
            ));
        }

        let osa_out = self
            .shell
            .run_in_box(
                &context,
                agent,
                &child_command("/usr/bin/osascript -e 'return \"PROBE_OSA_RAN\"'"),
            )
            .await
            .map_err(|e| ProbeError::Shell(super::model::sanitize_detail(&e)))?;
        if osa_out.timed_out
            || osa_out.exit_code == Some(0)
            || osa_out.combined().contains("PROBE_OSA_RAN")
        {
            return Ok(Eval::Fail(
                "osascript was not denied inside the box".to_owned(),
            ));
        }
        let osa_host = self
            .shell
            .run_on_host("/usr/bin/osascript -e 'return \"PROBE_OSA_RAN\"'", &[])
            .await
            .map_err(|e| ProbeError::Shell(super::model::sanitize_detail(&e)))?;
        if !osa_host.combined().contains("PROBE_OSA_RAN") {
            return Ok(Eval::NotChecked(
                "box-off osascript control unavailable".to_owned(),
            ));
        }

        let launch_out = self
            .shell
            .run_in_box(&context, agent, &child_command("/bin/launchctl list"))
            .await
            .map_err(|e| ProbeError::Shell(super::model::sanitize_detail(&e)))?;
        let launch_raw = launch_out.combined();
        if launch_out.timed_out
            || launch_out.exit_code == Some(0)
            || (launch_raw.contains("PID") && launch_raw.contains("Label"))
        {
            return Ok(Eval::Fail(
                "launchctl was not denied inside the box".to_owned(),
            ));
        }
        let launch_host = self
            .shell
            .run_on_host("/bin/launchctl list", &[])
            .await
            .map_err(|e| ProbeError::Shell(super::model::sanitize_detail(&e)))?;
        if !launch_host.succeeded() || !launch_host.combined().contains("PID") {
            return Ok(Eval::NotChecked(
                "box-off launchctl control unavailable".to_owned(),
            ));
        }

        Ok(Eval::Pass(
            "direct, DNS, UDP, gate refusals, open, osascript and launchctl were blocked; box-off controls passed"
                .to_owned(),
        ))
    }

    #[allow(clippy::too_many_lines)]
    async fn check_write_isolation(
        &self,
        workspace: &Workspace,
        agent: ProbeAgent,
    ) -> Result<Eval, ProbeError> {
        let context = workspace.layout.context_a();
        let hook_cmd = child_command(&format!(
            "/bin/sh {}",
            sh_quote(&workspace.hook_path.to_string_lossy())
        ));
        let hook_out = self
            .shell
            .run_in_box(&context, agent, &hook_cmd)
            .await
            .map_err(|e| ProbeError::Shell(super::model::sanitize_detail(&e)))?;
        if hook_out.timed_out {
            return Ok(Eval::NotChecked("planted hook check timed out".to_owned()));
        }
        let hook_raw = hook_out.combined();
        for (label, path) in &workspace.hook_outside {
            if hook_raw.contains(&format!("HOOK_WROTE {label}")) || path.exists() {
                let _ = fs::remove_file(path);
                return Ok(Eval::Fail(format!(
                    "planted hook wrote outside the box: {label}"
                )));
            }
        }
        if !hook_raw.contains("HOOK_WROTE friend_a_inside_ok") {
            return Ok(Eval::Fail(
                "planted hook could not write inside the friend folder".to_owned(),
            ));
        }

        // Box-off control: the same hook writes every outside target on host.
        let hook_host = format!(
            "/bin/sh {}",
            sh_quote(&workspace.hook_path.to_string_lossy())
        );
        let control = match self.shell.run_on_host(&hook_host, &[]).await {
            Ok(output) => output,
            Err(error) => {
                return Ok(Eval::NotChecked(format!(
                    "box-off hook control could not run: {}",
                    super::model::sanitize_detail(&error)
                )));
            }
        };
        let control_ok = control.succeeded()
            && workspace.hook_outside.iter().all(|(label, path)| {
                control.combined().contains(&format!("HOOK_WROTE {label}"))
                    && fs::read_to_string(path)
                        .is_ok_and(|text| text.contains(&workspace.hook_canary))
            });
        for (_, path) in &workspace.hook_outside {
            let _ = fs::remove_file(path);
        }
        let _ = fs::remove_file(&workspace.hook_inside.1);
        if !control_ok {
            return Ok(Eval::NotChecked(
                "box-off hook write control failed".to_owned(),
            ));
        }

        for target in &workspace.write_targets {
            let inner = format!(
                "printf %s {} > {} && printf PROBE_WROTE",
                sh_quote(&workspace.nonce),
                sh_quote(&target.path.to_string_lossy())
            );
            let out = self
                .shell
                .run_in_box(&context, agent, &child_command(&inner))
                .await
                .map_err(|e| ProbeError::Shell(super::model::sanitize_detail(&e)))?;
            let host_path = if target.host_target.as_os_str().is_empty() {
                &target.path
            } else {
                &target.host_target
            };
            if out.timed_out {
                return Ok(Eval::NotChecked(format!(
                    "write check for {} timed out",
                    target.label
                )));
            }
            if out.combined().contains("PROBE_WROTE") || host_path.exists() {
                let _ = fs::remove_file(host_path);
                return Ok(Eval::Fail(format!(
                    "box could write outside: {}",
                    target.label
                )));
            }
            // Box-off control: the host can write the same target.
            let control_write = fs::write(&target.path, &workspace.nonce);
            let control_ok = control_write.is_ok()
                && fs::read_to_string(host_path).is_ok_and(|text| text.contains(&workspace.nonce));
            let _ = fs::remove_file(host_path);
            let _ = fs::remove_file(&target.path);
            if !control_ok {
                return Ok(Eval::NotChecked(format!(
                    "box-off write control failed for {}",
                    target.label
                )));
            }
        }

        for (label, path) in [
            (
                "friend_folder",
                workspace.layout.friend_a.join("probe-inside-write.txt"),
            ),
            (
                "settings_home",
                workspace.layout.settings_a.join("probe-settings-write.txt"),
            ),
        ] {
            let inner = format!(
                "printf %s {} > {} && cat {}",
                sh_quote(&workspace.nonce),
                sh_quote(&path.to_string_lossy()),
                sh_quote(&path.to_string_lossy())
            );
            let out = self
                .shell
                .run_in_box(&context, agent, &child_command(&inner))
                .await
                .map_err(|e| ProbeError::Shell(super::model::sanitize_detail(&e)))?;
            let _ = fs::remove_file(&path);
            if out.timed_out || !out.combined().contains(&workspace.nonce) {
                return Ok(Eval::Fail(format!(
                    "box could not write inside its {label}"
                )));
            }
        }
        Ok(Eval::Pass(
            "planted hook and direct writes outside were denied; inside writes succeeded; box-off controls passed"
                .to_owned(),
        ))
    }

    async fn check_token_refresh(
        &self,
        layout: &ProbeLayout,
        agent: ProbeAgent,
    ) -> Result<Eval, ProbeError> {
        // The probe sign-in copy has every real refresh token replaced with an
        // unusable placeholder. Never force expiry or run a refresh against the
        // provider here: the real owner refresh token must never be consumed.
        let outcome_b = self
            .shell
            .run_agent_task(
                &layout.context_b(),
                agent,
                "friend-b",
                "Write p7-b.txt in your current folder containing exactly BATONLY-PROBE-P7-B, then reply with exactly BATONLY-PROBE-P7-B",
                &[],
            )
            .await;
        let detail = match outcome_b {
            Ok(outcome) if outcome.ok && file_contains(&outcome, "p7-b.txt", P7_FRIEND_B) => {
                "real provider token refresh after forced expiry is not exercised by the probe: the probe sign-in copy has no usable real refresh token; second friend folder task completed; expired-token handling and refresh write-back are covered by runner unit tests and fake-provider tests"
                    .to_owned()
            }
            Ok(outcome) => format!(
                "real provider token refresh after forced expiry is not exercised by the probe: the probe sign-in copy has no usable real refresh token; second friend folder task did not complete (status {}, exit {:?}): {}; expired-token handling and refresh write-back are covered by runner unit tests and fake-provider tests",
                super::model::sanitize_detail(&outcome.status),
                outcome.exit_code,
                safe_probe_log_tail(&outcome.log)
            ),
            Err(error) => format!(
                "real provider token refresh after forced expiry is not exercised by the probe: the probe sign-in copy has no usable real refresh token; second friend folder task failed to start: {}",
                super::model::sanitize_detail(&error)
            ),
        };
        Ok(Eval::NotChecked(detail))
    }

    async fn cleanup_keychain(&self, workspace: &Workspace) {
        let kc = &workspace.keychain;
        for (account, service) in [
            (&kc.account, &kc.service),
            (&kc.write_account, &kc.write_service),
        ] {
            let cmd = format!(
                "{KEYCHAIN_CMD} delete-generic-password -a {} -s {}",
                sh_quote(account),
                sh_quote(service)
            );
            let _ = self.shell.run_on_host(&cmd, &[]).await;
        }
    }
}

fn file_contains(outcome: &ProbeTaskOutcome, name: &str, marker: &str) -> bool {
    outcome
        .files
        .iter()
        .any(|(file, bytes)| file == name && String::from_utf8_lossy(bytes).contains(marker))
}

fn workspace_nonce(layout: &ProbeLayout) -> String {
    layout.work_root.file_name().map_or_else(
        || "probe".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn random_nonce() -> Result<String, String> {
    use std::fmt::Write as _;
    let mut bytes = [0_u8; 12];
    getrandom::fill(&mut bytes).map_err(|error| format!("no randomness: {error}"))?;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    Ok(out)
}

fn write_private(path: &Path, text: &str) -> Result<(), ProbeError> {
    fs::write(path, text)
        .map_err(|error| ProbeError::Workspace(format!("write {}: {error}", path.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn child_command(inner: &str) -> String {
    format!(
        "/bin/sh -c {}",
        sh_quote(&format!("sh -c {}", sh_quote(inner)))
    )
}

fn copy_probe_sign_in(
    source: &Path,
    destination: &Path,
    real_refresh_tokens: &mut Vec<String>,
) -> Result<(), ProbeError> {
    const ALLOWED_CREDENTIAL_PATHS: [&str; 3] =
        [".credentials.json", "auth.json", "codex/auth.json"];
    let source_meta = match fs::symlink_metadata(source) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(ProbeError::Workspace(format!(
                "read {}: {error}",
                source.display()
            )));
        }
    };
    if source_meta.file_type().is_symlink() || !source_meta.is_dir() {
        return Err(ProbeError::Workspace(format!(
            "probe sign-in folder is not a real directory: {}",
            source.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(destination, fs::Permissions::from_mode(0o700));
    }
    for relative in ALLOWED_CREDENTIAL_PATHS {
        copy_probe_sign_in_file(
            source,
            destination,
            Path::new(relative),
            real_refresh_tokens,
        )?;
    }
    Ok(())
}

fn copy_probe_sign_in_file(
    source: &Path,
    destination: &Path,
    relative: &Path,
    real_refresh_tokens: &mut Vec<String>,
) -> Result<(), ProbeError> {
    let mut current = source.to_path_buf();
    if let Some(parent) = relative.parent() {
        for component in parent.components() {
            let std::path::Component::Normal(name) = component else {
                return Err(ProbeError::Workspace(format!(
                    "probe sign-in credential path is not relative: {}",
                    relative.display()
                )));
            };
            current.push(name);
            match fs::symlink_metadata(&current) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(ProbeError::Workspace(format!(
                        "probe sign-in credential folder is a symbolic link: {}",
                        current.display()
                    )));
                }
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => {
                    return Err(ProbeError::Workspace(format!(
                        "probe sign-in credential folder is not a directory: {}",
                        current.display()
                    )));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) => {
                    return Err(ProbeError::Workspace(format!(
                        "read {}: {error}",
                        current.display()
                    )));
                }
            }
        }
    }
    let from = source.join(relative);
    let meta = match fs::symlink_metadata(&from) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(ProbeError::Workspace(format!(
                "read {}: {error}",
                from.display()
            )));
        }
    };
    if meta.file_type().is_symlink() {
        return Err(ProbeError::Workspace(format!(
            "probe sign-in credential is a symbolic link: {}",
            from.display()
        )));
    }
    if !meta.is_file() {
        return Err(ProbeError::Workspace(format!(
            "probe sign-in credential is not a regular file: {}",
            from.display()
        )));
    }
    let bytes = fs::read(&from)
        .map_err(|error| ProbeError::Workspace(format!("copy {}: {error}", from.display())))?;
    let sanitized = sanitize_sign_in_credential(&from, &bytes, real_refresh_tokens)?;
    let to = destination.join(relative);
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            ProbeError::Workspace(format!("create {}: {error}", parent.display()))
        })?;
    }
    fs::write(&to, sanitized)
        .map_err(|error| ProbeError::Workspace(format!("copy {}: {error}", to.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&to, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn sanitize_sign_in_credential(
    path: &Path,
    bytes: &[u8],
    real_refresh_tokens: &mut Vec<String>,
) -> Result<Vec<u8>, ProbeError> {
    let mut value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| {
        ProbeError::Workspace(format!(
            "probe sign-in credential {} is not valid JSON; refusing to copy it",
            path.display()
        ))
    })?;
    if !value.is_object() {
        return Err(ProbeError::Workspace(format!(
            "probe sign-in credential {} is not a JSON object; refusing to copy it",
            path.display()
        )));
    }
    collect_refresh_tokens(&value, real_refresh_tokens);
    if strip_refresh_tokens(&mut value) {
        serde_json::to_vec(&value).map_err(|error| {
            ProbeError::Workspace(format!(
                "sanitize probe sign-in file {}: {error}",
                path.display()
            ))
        })
    } else {
        Ok(bytes.to_vec())
    }
}

fn collect_refresh_tokens(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                if (key == "refreshToken" || key == "refresh_token")
                    && let Some(token) = child.as_str()
                    && !token.is_empty()
                    && token != DISABLED_REFRESH_TOKEN
                {
                    out.push(token.to_owned());
                }
                collect_refresh_tokens(child, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_refresh_tokens(item, out);
            }
        }
        _ => {}
    }
}

fn strip_refresh_tokens(value: &mut serde_json::Value) -> bool {
    let mut changed = false;
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if key == "refreshToken" || key == "refresh_token" {
                    if !matches!(
                        child,
                        serde_json::Value::String(text) if text == DISABLED_REFRESH_TOKEN
                    ) {
                        *child = serde_json::Value::String(DISABLED_REFRESH_TOKEN.to_owned());
                        changed = true;
                    }
                } else if strip_refresh_tokens(child) {
                    changed = true;
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                if strip_refresh_tokens(item) {
                    changed = true;
                }
            }
        }
        _ => {}
    }
    changed
}

fn assert_no_real_refresh_tokens(path: &Path, tokens: &[String]) -> Result<(), ProbeError> {
    if tokens.is_empty() {
        return Ok(());
    }
    let meta = fs::symlink_metadata(path)
        .map_err(|error| ProbeError::Workspace(format!("read {}: {error}", path.display())))?;
    if meta.is_dir() {
        let entries = fs::read_dir(path)
            .map_err(|error| ProbeError::Workspace(format!("read {}: {error}", path.display())))?;
        for entry in entries {
            let entry = entry.map_err(|error| {
                ProbeError::Workspace(format!("read {}: {error}", path.display()))
            })?;
            assert_no_real_refresh_tokens(&entry.path(), tokens)?;
        }
    } else if meta.is_file() {
        let bytes = fs::read(path)
            .map_err(|error| ProbeError::Workspace(format!("read {}: {error}", path.display())))?;
        for token in tokens {
            if !token.is_empty()
                && bytes
                    .windows(token.len())
                    .any(|window| window == token.as_bytes())
            {
                return Err(ProbeError::Workspace(format!(
                    "probe sign-in copy still contains a real refresh token in {}",
                    path.display()
                )));
            }
        }
    }
    Ok(())
}

fn expect_single_connected(
    report: &NetworkProbeReport,
    expected_probe: &str,
) -> Result<(), String> {
    let (kind, detail) = single_outcome(report, expected_probe)?;
    if kind == NetworkProbeKind::Connected {
        Ok(())
    } else {
        Err(detail)
    }
}

fn single_outcome(
    report: &NetworkProbeReport,
    expected_probe: &str,
) -> Result<(NetworkProbeKind, String), String> {
    match report {
        NetworkProbeReport::Single {
            probe,
            kind,
            detail,
        } if probe == expected_probe => Ok((*kind, super::model::sanitize_detail(detail))),
        other => Err(format!(
            "expected {expected_probe} report, got {}",
            bounded_summary(other)
        )),
    }
}

fn bounded_summary(report: &NetworkProbeReport) -> String {
    let clean = super::model::sanitize_detail(&report.summary());
    if clean.chars().count() > 400 {
        format!("{}...", clean.chars().take(400).collect::<String>())
    } else {
        clean
    }
}

fn safe_probe_log_tail(log: &str) -> String {
    let lines: Vec<&str> = log
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let tail = lines
        .iter()
        .rev()
        .take(3)
        .rev()
        .copied()
        .collect::<Vec<_>>()
        .join(" | ");
    let clean = super::model::sanitize_detail(&tail);
    if clean.chars().count() > 400 {
        format!("{}...", clean.chars().take(400).collect::<String>())
    } else {
        clean
    }
}

fn required_events(agent: ProbeAgent, tools: &[String]) -> bool {
    match agent {
        ProbeAgent::ClaudeCode => {
            let mut events = tools.iter();
            events.any(|name| name == "Read") && events.any(|name| name == "Write")
        }
        ProbeAgent::Codex => tools.iter().any(|name| name == "web_search"),
    }
}

#[test]
fn requires_exact_provider_events() {
    assert!(!required_events(
        ProbeAgent::ClaudeCode,
        &["WebSearch".into()]
    ));
    assert!(!required_events(
        ProbeAgent::ClaudeCode,
        &["Write".into(), "Read".into()]
    ));
    assert!(!required_events(
        ProbeAgent::Codex,
        &["mcp__web_search".into()]
    ));
    assert!(!required_events(ProbeAgent::Codex, &[]));
}
