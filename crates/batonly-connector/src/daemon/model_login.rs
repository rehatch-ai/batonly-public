//! `subscription_login_warning` (#525) from `connector.toml`: the check
//! `connector doctor` runs and the one B's starter-task switch is to run,
//! without a running connector. The running connector checks through its
//! adapter instead ([`crate::runtime::RuntimeAdapter::subscription_check`],
//! logged once the runtime is ready; for OpenClaw also on its live-check
//! tick, logged when it changes; for Hermes at start and by doctor). The
//! result is for B only: nothing here goes into what A sees.
//!
//! [`detect`] reads files and SQLite: async callers run it on a blocking
//! thread.

use std::path::Path;

use crate::runtime::subscription::{
    self, Detection, LoginKind, OpenClawScope, SUBSCRIPTION_LOGIN_FIX, SUBSCRIPTION_LOGIN_WARNING,
};

use super::{ConnectorConfig, RuntimeConfig};

/// The subscription logins the shared agent of `cfg` (on data directory
/// `data_dir`) can use. None for the fake runtime and in Mode 2 (A pays:
/// the shared agent's model is the loopback proxy, and B's login is not
/// used). What can't be checked (no OpenClaw config, no home to find its
/// state in, a Hermes home not written yet) is said in
/// [`Detection::not_checked`], never passed over.
#[must_use]
pub fn detect(data_dir: &Path, cfg: &ConnectorConfig) -> Detection {
    if cfg.mode2.is_some() {
        return Detection::default();
    }
    let agent = &cfg.agents[0].id;
    match &cfg.runtime {
        RuntimeConfig::Fake { .. } => Detection::default(),
        RuntimeConfig::Openclaw {
            gateway_url,
            config_path,
            state_dir,
            ..
        } => {
            let config_path = match super::config::openclaw_paths(
                config_path.as_ref(),
                state_dir.as_ref(),
                gateway_url,
            ) {
                Ok((p, _)) => p,
                Err(e) => return Detection::not_checked(format!("the OpenClaw config: {e}")),
            };
            match OpenClawScope::resolve(state_dir.as_deref(), &config_path, agent, &|k| {
                std::env::var_os(k)
            }) {
                Some(scope) => subscription::detect_openclaw(&scope),
                None => Detection::not_checked(
                    "no home directory to find OpenClaw's state directory in; set [runtime] state_dir",
                ),
            }
        }
        // A copies agent has no shared Hermes home to read: each copy has
        // its own, and its model is its payer's proxy, not B's login.
        RuntimeConfig::Hermes { .. }
            if cfg.isolation_of(agent) == super::Isolation::PerRequester =>
        {
            Detection::not_checked(
                "this agent is served with a copy per requester (copies): there is no shared Hermes home to read, and each copy's model is its payer's proxy, not your login",
            )
        }
        RuntimeConfig::Hermes { .. } => {
            match crate::runtime::hermes::profile::HermesHome::root_for(
                &super::connector_dir(data_dir),
                agent,
            ) {
                Ok(root) => subscription::detect_hermes(&root),
                Err(e) => Detection::not_checked(format!("the shared Hermes home: {e}")),
            }
        }
    }
}

/// What kind of login the shared OpenClaw agent of `cfg` is paid with
/// (C85, #1761; [`subscription::openclaw_login_kind`]), read-only.
/// [`LoginKind::NotKnown`] for Hermes, the fake runtime, Mode 2 (friends'
/// payer's proxy, not B's login) and whatever can't be read.
#[must_use]
pub fn login_kind(cfg: &ConnectorConfig) -> LoginKind {
    if cfg.mode2.is_some() {
        return LoginKind::NotKnown;
    }
    let Some(agent) = cfg.agents.first().map(|a| a.id.as_str()) else {
        return LoginKind::NotKnown;
    };
    let RuntimeConfig::Openclaw {
        gateway_url,
        config_path,
        state_dir,
        ..
    } = &cfg.runtime
    else {
        return LoginKind::NotKnown;
    };
    let Ok((config_path, _)) =
        super::config::openclaw_paths(config_path.as_ref(), state_dir.as_ref(), gateway_url)
    else {
        return LoginKind::NotKnown;
    };
    OpenClawScope::resolve(state_dir.as_deref(), &config_path, agent, &|k| {
        std::env::var_os(k)
    })
    .map_or(LoginKind::NotKnown, |s| {
        subscription::openclaw_login_kind(&s)
    })
}

/// Whether it is certain that the shared OpenClaw agent of `cfg` has no AI
/// account at all (item 1039; [`subscription::openclaw_has_no_account`]),
/// read-only. `false` for Hermes, the fake runtime, Mode 2 and whatever can't
/// be read: every doubt is `false`.
#[must_use]
pub fn has_no_account(cfg: &ConnectorConfig) -> bool {
    if cfg.mode2.is_some() {
        return false;
    }
    let Some(agent) = cfg.agents.first().map(|a| a.id.as_str()) else {
        return false;
    };
    let RuntimeConfig::Openclaw {
        gateway_url,
        config_path,
        state_dir,
        ..
    } = &cfg.runtime
    else {
        return false;
    };
    let Ok((config_path, _)) =
        super::config::openclaw_paths(config_path.as_ref(), state_dir.as_ref(), gateway_url)
    else {
        return false;
    };
    OpenClawScope::resolve(state_dir.as_deref(), &config_path, agent, &|k| {
        std::env::var_os(k)
    })
    .is_some_and(|s| subscription::openclaw_has_no_account(&s))
}

/// What the CLI prints when B turns on starter tasks (the sharer pays for
/// an asker's first tasks) while the shared agent's model is on a personal
/// subscription: one paragraph per login, then one per thing the check
/// could not see (a "not checked" reason or limit, so a silent pass is
/// never implied); empty when there is neither. Starter tasks are not
/// built yet (#525 provides this for that switch); the warning does not
/// stop B turning them on.
#[must_use]
pub fn starter_tasks_warnings(data_dir: &Path, cfg: &ConnectorConfig) -> Vec<String> {
    starter_tasks_lines(&detect(data_dir, cfg))
}

/// [`starter_tasks_warnings`] for a detection already made.
#[must_use]
pub fn starter_tasks_lines(d: &Detection) -> Vec<String> {
    d.logins
        .iter()
        .map(|l| {
            format!(
                "Warning ({SUBSCRIPTION_LOGIN_WARNING}, provider {}): starter tasks are on, and {}. To change it: {SUBSCRIPTION_LOGIN_FIX}.",
                l.provider,
                l.message()
            )
        })
        .chain(d.not_checked.iter().chain(&d.limits).map(|n| {
            format!(
                "Not checked ({SUBSCRIPTION_LOGIN_WARNING}): whether starter tasks would run on a personal subscription: {n}."
            )
        }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::subscription::SubscriptionProvider;

    fn config(dir: &Path, runtime: &str) -> ConnectorConfig {
        let path = super::super::config_path(dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            format!("{runtime}\n[[agents]]\nid = \"research\"\nname = \"Research\"\n"),
        )
        .unwrap();
        ConnectorConfig::load(&path).unwrap()
    }

    /// 12c 6a2 B5i: an agent served with a copy per requester has no shared
    /// Hermes home. The check says so ("copies") and does not read one, even
    /// when a file sits where a shared home would be (a codex login there is
    /// not this agent's model).
    #[test]
    fn a_copies_agent_has_no_shared_hermes_home_to_read() {
        if cfg!(windows) {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let path = super::super::config_path(d.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\napi_key_env = \"OPENROUTER_API_KEY\"\n[[agents]]\nid = \"research\"\nname = \"Research\"\nisolation = \"per_requester\"\n",
        )
        .unwrap();
        let cfg = ConnectorConfig::load(&path).unwrap();
        let home = crate::runtime::hermes::profile::HermesHome::root_for(
            &super::super::connector_dir(d.path()),
            "research",
        )
        .unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.yaml"),
            "model:\n  provider: openai-codex\n  default: gpt-5.5\n",
        )
        .unwrap();
        let got = detect(d.path(), &cfg);
        assert!(got.logins.is_empty(), "no shared home was read: {got:?}");
        assert_eq!(got.not_checked.len(), 1, "{got:?}");
        assert!(
            got.not_checked[0].contains("copies")
                && !got.not_checked[0].contains("not written yet"),
            "{got:?}"
        );
    }

    /// The shared Hermes home's login, from `connector.toml` alone; and the
    /// lines the starter-task switch prints for it.
    #[test]
    fn a_hermes_home_on_a_codex_login_is_found_from_the_config() {
        let d = tempfile::tempdir().unwrap();
        let cfg = config(d.path(), "[runtime]\nkind = \"hermes\"");
        // Not written yet: not checked (never a pass), and no warning.
        let none = detect(d.path(), &cfg);
        assert!(none.logins.is_empty(), "{none:?}");
        assert_eq!(none.not_checked.len(), 1, "{none:?}");
        assert!(none.not_checked[0].contains("not written yet"), "{none:?}");
        // ... and turning on starter tasks says so.
        let lines = starter_tasks_warnings(d.path(), &cfg);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with("Not checked (subscription_login_warning): ")
                && lines[0].contains("not written yet"),
            "{lines:?}"
        );
        let home = crate::runtime::hermes::profile::HermesHome::root_for(
            &super::super::connector_dir(d.path()),
            "research",
        )
        .unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.yaml"),
            "model:\n  provider: openai-codex\n  default: gpt-5.5\n",
        )
        .unwrap();
        assert_eq!(
            detect(d.path(), &cfg).providers(),
            [SubscriptionProvider::OpenaiCodex]
        );
        let lines = starter_tasks_warnings(d.path(), &cfg);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with(
                "Warning (subscription_login_warning, provider openai_codex): starter tasks are on, and the shared agent's model (openai-codex) can use a ChatGPT/Codex login"
            ),
            "{lines:?}"
        );
        assert!(
            lines[0].contains("which is meant for your own use; sharing on it is your choice; they are still allowed"),
            "{lines:?}"
        );
        assert!(
            lines[0].ends_with(&format!("{SUBSCRIPTION_LOGIN_FIX}.")),
            "{lines:?}"
        );
        // An API key: nothing.
        std::fs::write(
            home.join("config.yaml"),
            "model:\n  provider: openrouter\n  default: x\n",
        )
        .unwrap();
        assert_eq!(starter_tasks_warnings(d.path(), &cfg), Vec::<String>::new());
    }

    /// The OpenClaw branch: `config_path` and `state_dir` from
    /// `connector.toml`, the shared agent's store under the state
    /// directory, and what can't be checked when the config is gone.
    #[test]
    fn an_openclaw_shared_agent_on_an_oauth_profile_is_found_from_the_config() {
        let d = tempfile::tempdir().unwrap();
        let oc = d.path().join("oc");
        let state = oc.join("state");
        std::fs::create_dir_all(state.join("agents/research/agent")).unwrap();
        let config = oc.join("openclaw.json");
        std::fs::write(
            &config,
            r#"{agents: {defaults: {model: {primary: "openrouter/x", fallbacks: ["openai/gpt-5.5"]}}, entries: {research: {workspace: "/w"}}}}"#,
        )
        .unwrap();
        std::fs::write(
            state.join("agents/research/agent/auth-profiles.json"),
            r#"{"version":1,"profiles":{"me@example.com":{"type":"oauth","provider":"openai","access":"x","refresh":"y","expires":1}}}"#,
        )
        .unwrap();
        let cfg = self::config(
            d.path(),
            &format!(
                "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:1\"\nconfig_path = {:?}\nstate_dir = {:?}",
                config.display().to_string(),
                state.display().to_string()
            ),
        );
        let found = detect(d.path(), &cfg);
        assert_eq!(
            found.providers(),
            [SubscriptionProvider::OpenaiCodex],
            "{found:?}"
        );
        let e = &found.logins[0].evidence;
        assert!(e.starts_with("fallback model openai/gpt-5.5:"), "{e}");
        assert!(!e.contains("example.com"), "{e}");
        assert!(found.not_checked.is_empty(), "{found:?}");
        // The config file gone: not checked, with why.
        std::fs::remove_file(&config).unwrap();
        let gone = detect(d.path(), &cfg);
        assert!(gone.logins.is_empty(), "{gone:?}");
        assert_eq!(gone.not_checked.len(), 1, "{gone:?}");
        assert!(
            gone.not_checked[0].starts_with("the OpenClaw config:"),
            "{gone:?}"
        );
    }

    #[test]
    fn the_fake_runtime_has_no_login() {
        let d = tempfile::tempdir().unwrap();
        let cfg = config(d.path(), "[runtime]\nkind = \"fake\"");
        assert_eq!(detect(d.path(), &cfg), Detection::default());
    }
}
