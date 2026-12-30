//! Fault 4a: a fresh Windows OpenClaw 2026.11.3 `openclaw onboard` with OpenRouter writes
//! `agents.defaults.models."openrouter/auto"` as `{"alias": "OpenRouter", "agentRuntime": {"id": "openclaw"}}`
//! and `agents.defaults.model` as a string `openrouter/auto@openrouter:setup-...`.
//! The lockdown accepts that one agentRuntime shape, and nothing broader.

use batonly_connector::lockdown::{
    GlobalToolsProfile, openclaw_kept_settings_problems, openclaw_removable_settings,
};
use batonly_connector::runtime::openclaw::OpenClawControl;
use batonly_connector::runtime::openclaw::onboard_defaults::{Offer, offer};
use serde_json::{Value, json};

const WINDOWS_ONBOARD: &str = include_str!("fixtures/openclaw-windows-openrouter.json");
const LINUX_ONBOARD: &str = include_str!("fixtures/openclaw-linux-openrouter.json");
const OLD_ONBOARD: &str = include_str!("fixtures/openclaw-onboard-openrouter.json");

struct NoCodex;

#[async_trait::async_trait]
impl OpenClawControl for NoCodex {
    async fn patch_config(
        &self,
        _: &Value,
        _: &[String],
    ) -> Result<(), batonly_connector::runtime::AdapterError> {
        panic!("no write expected")
    }
    async fn chat_history(
        &self,
        _: &str,
        _: u32,
    ) -> Result<Option<Value>, batonly_connector::runtime::AdapterError> {
        unreachable!()
    }
    async fn tools_catalog(
        &self,
        _: &str,
    ) -> Result<Value, batonly_connector::runtime::AdapterError> {
        unreachable!()
    }
    async fn tools_effective(
        &self,
        _: &str,
    ) -> Result<Value, batonly_connector::runtime::AdapterError> {
        unreachable!()
    }
    async fn live_config(&self) -> Result<Value, batonly_connector::runtime::AdapterError> {
        unreachable!()
    }
    async fn version(&self) -> Result<String, batonly_connector::runtime::AdapterError> {
        unreachable!()
    }
    async fn plugins_list(&self) -> Result<Value, batonly_connector::runtime::AdapterError> {
        Ok(json!({"plugins": [{"id": "anthropic", "origin": "bundled", "enabled": true}]}))
    }
}

fn with_entry(entry: Value) -> Value {
    let mut root: Value = serde_json::from_str(WINDOWS_ONBOARD).unwrap();
    root["agents"]["defaults"]["models"] = json!({"openrouter/auto": entry});
    root["plugins"]["entries"]
        .as_object_mut()
        .unwrap()
        .remove("codex");
    root
}

#[test]
fn windows_and_linux_onboards_refuse_only_codex_and_offer_removal() {
    for (name, raw, model) in [
        (
            "windows",
            WINDOWS_ONBOARD,
            "openrouter/auto@openrouter:setup-made-up-profile",
        ),
        (
            "linux",
            LINUX_ONBOARD,
            "openrouter/auto@openrouter:setup-made-up-linux-profile",
        ),
    ] {
        let root: Value = serde_json::from_str(raw).unwrap();
        assert_eq!(root["agents"]["defaults"]["model"], model, "{name}");
        assert!(root["gateway"]["auth"].get("token").is_none(), "{name}");
        let kept = openclaw_kept_settings_problems(&root, "shared", GlobalToolsProfile::Accepted);
        assert_eq!(kept.settings, ["plugins.entries.codex"], "{name}: {kept:?}");
        assert!(
            !kept.text().contains("agents.defaults.model"),
            "{name}: {}",
            kept.text()
        );
        assert_eq!(
            openclaw_removable_settings(&root, &kept),
            Some(vec!["plugins.entries.codex".to_owned()]),
            "{name}"
        );
        let offered = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(offer(
                &NoCodex,
                &root,
                "shared",
                GlobalToolsProfile::Accepted,
            ));
        assert_eq!(
            offered,
            Offer::Remove(vec!["plugins.entries.codex".to_owned()]),
            "{name}"
        );
        // With the Codex entry gone, nothing is refused: the model entry and its string model stay accepted.
        let mut fixed = root;
        fixed["plugins"]["entries"]
            .as_object_mut()
            .unwrap()
            .remove("codex");
        let kept = openclaw_kept_settings_problems(&fixed, "shared", GlobalToolsProfile::Accepted);
        assert!(kept.is_empty(), "{name}: {kept:?}");
    }
}

#[test]
fn accepted_model_entries_include_only_the_exact_openclaw_runtime() {
    for entry in [
        json!({"alias": "OpenRouter"}),
        json!({"alias": "OpenRouter", "agentRuntime": {"id": "openclaw"}}),
    ] {
        let kept = openclaw_kept_settings_problems(
            &with_entry(entry.clone()),
            "shared",
            GlobalToolsProfile::Accepted,
        );
        assert!(kept.is_empty(), "{entry}: {kept:?}");
    }
    // The existing fixture without agentRuntime stays accepted.
    let old: Value = serde_json::from_str(OLD_ONBOARD).unwrap();
    let kept = openclaw_kept_settings_problems(&old, "shared", GlobalToolsProfile::Accepted);
    assert!(
        !kept
            .settings
            .iter()
            .any(|s| s.starts_with("agents.defaults.models")),
        "{kept:?}"
    );
}

#[test]
fn other_runtime_ids_and_extra_fields_are_refused() {
    let refused = [
        (
            "codex",
            json!({"alias": "OpenRouter", "agentRuntime": {"id": "codex"}}),
        ),
        (
            "claude-cli",
            json!({"alias": "OpenRouter", "agentRuntime": {"id": "claude-cli"}}),
        ),
        (
            "openclaw uppercase",
            json!({"alias": "OpenRouter", "agentRuntime": {"id": "OpenClaw"}}),
        ),
        (
            "openclaw spaced",
            json!({"alias": "OpenRouter", "agentRuntime": {"id": " openclaw"}}),
        ),
        (
            "empty id",
            json!({"alias": "OpenRouter", "agentRuntime": {"id": ""}}),
        ),
        (
            "entry extra field",
            json!({"alias": "OpenRouter", "agentRuntime": {"id": "openclaw"}, "params": {"temperature": 1}}),
        ),
        (
            "entry extra key",
            json!({"alias": "OpenRouter", "agentRuntime": {"id": "openclaw"}, "x": 1}),
        ),
        (
            "runtime extra field",
            json!({"alias": "OpenRouter", "agentRuntime": {"id": "openclaw", "x": 1}}),
        ),
        (
            "runtime missing id",
            json!({"alias": "OpenRouter", "agentRuntime": {}}),
        ),
        (
            "runtime string",
            json!({"alias": "OpenRouter", "agentRuntime": "openclaw"}),
        ),
        (
            "runtime null",
            json!({"alias": "OpenRouter", "agentRuntime": null}),
        ),
        (
            "runtime array",
            json!({"alias": "OpenRouter", "agentRuntime": ["openclaw"]}),
        ),
        (
            "id number",
            json!({"alias": "OpenRouter", "agentRuntime": {"id": 1}}),
        ),
        (
            "id bool",
            json!({"alias": "OpenRouter", "agentRuntime": {"id": true}}),
        ),
        ("missing alias", json!({"agentRuntime": {"id": "openclaw"}})),
        (
            "alias number",
            json!({"alias": 1, "agentRuntime": {"id": "openclaw"}}),
        ),
        (
            "batonly alias",
            json!({"alias": "batonly-mode2/x", "agentRuntime": {"id": "openclaw"}}),
        ),
    ];
    for (name, entry) in refused {
        let kept = openclaw_kept_settings_problems(
            &with_entry(entry.clone()),
            "shared",
            GlobalToolsProfile::Accepted,
        );
        assert!(
            kept.settings
                .iter()
                .any(|s| s == "agents.defaults.models.openrouter/auto"),
            "{name}: {entry}: {kept:?}"
        );
    }
    // A batonly-* model reference stays refused with the accepted runtime shape.
    let mut root = with_entry(json!({"alias": "OpenRouter", "agentRuntime": {"id": "openclaw"}}));
    root["agents"]["defaults"]["models"] =
        json!({"batonly-mode2/m": {"alias": "OpenRouter", "agentRuntime": {"id": "openclaw"}}});
    let kept = openclaw_kept_settings_problems(&root, "shared", GlobalToolsProfile::Accepted);
    assert_eq!(
        kept.settings,
        ["agents.defaults.models.batonly-mode2/m"],
        "{kept:?}"
    );
}

#[test]
fn model_policy_allowlist_must_still_be_true() {
    let mut root = with_entry(json!({"alias": "OpenRouter", "agentRuntime": {"id": "openclaw"}}));
    root["meta"]["migrations"]["modelPolicyAllowlist"] = json!(false);
    let kept = openclaw_kept_settings_problems(&root, "shared", GlobalToolsProfile::Accepted);
    assert_eq!(kept.settings, ["agents.defaults.models"], "{kept:?}");
}

#[test]
fn refusal_text_names_both_accepted_model_shapes() {
    let root = with_entry(json!({"alias": "OpenRouter", "agentRuntime": {"id": "codex"}}));
    let kept = openclaw_kept_settings_problems(&root, "shared", GlobalToolsProfile::Accepted);
    let text = kept.text();
    assert!(text.contains("only exactly {\"alias\": <text>} or exactly {\"alias\": <text>, \"agentRuntime\": {\"id\": \"openclaw\"}}"), "{text}");
    assert!(
        !text.contains("(only exactly {\"alias\": <text>})"),
        "{text}"
    );
}
