//! Fault 4a: the real fresh Windows OpenClaw 2026.11.3 OpenRouter onboard leaves only the Codex
//! entry refused; the model entry with `agentRuntime: {id: "openclaw"}` and the string model are
//! accepted, and the doctor offers the one removal.

use super::*;
use crate::lockdown::GlobalToolsProfile;
use serde_json::{Value, json};

struct NoCodex;

#[async_trait::async_trait]
impl OpenClawControl for NoCodex {
    async fn patch_config(
        &self,
        _: &Value,
        _: &[String],
    ) -> Result<(), crate::runtime::AdapterError> {
        panic!("the doctor writes nothing")
    }
    async fn chat_history(
        &self,
        _: &str,
        _: u32,
    ) -> Result<Option<Value>, crate::runtime::AdapterError> {
        unreachable!()
    }
    async fn tools_catalog(&self, _: &str) -> Result<Value, crate::runtime::AdapterError> {
        unreachable!()
    }
    async fn tools_effective(&self, _: &str) -> Result<Value, crate::runtime::AdapterError> {
        unreachable!()
    }
    async fn live_config(&self) -> Result<Value, crate::runtime::AdapterError> {
        unreachable!()
    }
    async fn version(&self) -> Result<String, crate::runtime::AdapterError> {
        unreachable!()
    }
    async fn plugins_list(&self) -> Result<Value, crate::runtime::AdapterError> {
        Ok(json!({"plugins": [{"id": "anthropic", "origin": "bundled", "enabled": true}]}))
    }
}

#[test]
fn windows_and_linux_onboards_refuse_only_codex_with_removal_offered() {
    for (name, raw) in [
        (
            "windows",
            include_str!("../../../tests/fixtures/openclaw-windows-openrouter.json"),
        ),
        (
            "linux",
            include_str!("../../../tests/fixtures/openclaw-linux-openrouter.json"),
        ),
    ] {
        let root: Value = serde_json::from_str(raw).unwrap();
        let mut out = Vec::new();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(kept_settings(
                &mut out,
                &root,
                "shared",
                &NoCodex,
                ProfileRule::Known(GlobalToolsProfile::Accepted),
            ));
        let line = &out[0];
        assert_eq!(line.status, Status::Fail, "{name}");
        assert_eq!(line.name, KEPT_SETTINGS, "{name}");
        assert_eq!(
            line.fix,
            super::super::onboard_defaults::terminal_words::doctor_fix(),
            "{name}"
        );
        assert!(
            !line.detail.contains("config unset"),
            "{name}: {}",
            line.detail
        );
        assert!(
            line.detail
                .starts_with("plugins.entries.codex are settings of yours"),
            "{name}: {}",
            line.detail
        );
        assert!(
            !line.detail.contains("agents.defaults.models"),
            "{name}: {}",
            line.detail
        );
        let code = line.code.as_ref().unwrap();
        assert_eq!(
            code.params,
            vec![
                ("plugins", "codex".to_owned()),
                ("others", "0".to_owned()),
                ("removable", "plugins.entries.codex".to_owned()),
                ("codex_installed", "false".to_owned()),
            ],
            "{name}"
        );

        // With the Codex entry removed, the same file passes: the model entry and string model stay accepted.
        let mut fixed = root;
        fixed["plugins"]["entries"]
            .as_object_mut()
            .unwrap()
            .remove("codex");
        let mut out = Vec::new();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(kept_settings(
                &mut out,
                &fixed,
                "shared",
                &NoCodex,
                ProfileRule::Known(GlobalToolsProfile::Accepted),
            ));
        assert_eq!(out[0].status, Status::Pass, "{name}: {:?}", out[0]);
    }
}

#[test]
fn doctor_refusal_names_both_accepted_model_shapes() {
    let mut root: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/openclaw-windows-openrouter.json"
    ))
    .unwrap();
    root["agents"]["defaults"]["models"]["openrouter/auto"]["agentRuntime"]["id"] = json!("codex");
    let mut out = Vec::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(kept_settings(
            &mut out,
            &root,
            "shared",
            &NoCodex,
            ProfileRule::Known(GlobalToolsProfile::Accepted),
        ));
    let line = &out[0];
    assert_eq!(line.status, Status::Fail);
    for shape in [
        "{\"alias\": <text>}",
        "{\"alias\": <text>, \"agentRuntime\": {\"id\": \"openclaw\"}}",
    ] {
        assert!(line.detail.contains(shape), "{shape}: {}", line.detail);
    }
    assert!(
        !line.detail.contains("(only exactly {\"alias\": <text>})"),
        "{}",
        line.detail
    );
    let code = line.code.as_ref().unwrap();
    assert_eq!(
        code.params,
        vec![
            ("plugins", "codex".to_owned()),
            ("others", "1".to_owned()),
            ("removable", String::new()),
            ("codex_installed", "false".to_owned()),
        ]
    );
}
