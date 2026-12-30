//! The OpenClaw adapter (#72) against a fake OpenClaw gateway that models
//! spike #1: vanishing tasks, the re-run on restart, the 413, the rate
//! limit, the 1 MiB reply, and the template write and lockdown check.
//!
//! Unix only: the lockdown's workspace template is an absolute Unix path
//! (Phase 1 B runs on macOS).
#![cfg(unix)]
#![allow(clippy::too_many_lines, clippy::many_single_char_names)]

mod common;
#[path = "openclaw_adapter/live_sessions_parallel.rs"]
mod live_sessions_parallel;
mod openclaw_fake;

/// C105: the codex entry back after off and on, with a remembered yes.
#[path = "openclaw_adapter/c105_codex.rs"]
mod c105_codex;

/// C105: the owner's remembered yes, after off and on.
#[path = "openclaw_adapter/c105_remembered.rs"]
mod c105_remembered;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use batonly_connector::daemon::wait_runtime_ready;
use batonly_connector::runtime::openclaw::{
    MAX_INLINE_TEXT_BYTES, OpenClawAdapter, OpenClawConfig, TemplateError, is_unreachable,
    peer_name, session_key, shared_config,
};
use batonly_connector::runtime::{
    AdapterError, CancelOutcome, LOCKDOWN_PREFIX, LiveCheck, Readiness, RuntimeAdapter,
    RuntimeFailure, RuntimeFile, RuntimeHandle, RuntimeState, RuntimeSubmission, SessionRecovery,
    TaskPresence,
};
use batonly_core::a2a::{Message, Part, Role};
use batonly_core::types::{DeviceId, Mode};
use openclaw_fake::{FakeControl, FakeOpenClaw};
use serde_json::{Value, json};

const AGENT: &str = "shared";

struct T {
    oc: FakeOpenClaw,
    control: Arc<FakeControl>,
    cfg: OpenClawConfig,
    dir: tempfile::TempDir,
}

/// B's config: B's own agent, before the connector touched it.
fn write_base(dir: &Path, extra: &Value, port: u16) -> PathBuf {
    let ws_main = dir.join("ws-main");
    std::fs::create_dir_all(&ws_main).unwrap();
    let mut cfg = json!({
        "gateway": {"mode":"local","port":port,"bind":"loopback",
                    "auth":{"mode":"token","token":"gw-test-token"},"tailscale":{"mode":"off"}},
        "discovery": {"mdns":{"mode":"off"}},
        "agents": {"ownership":"explicit",
                   "defaults":{"systemAgent":{"agentId":"main"},"heartbeat":{"agentId":"main"}},
                   "entries":{"main":{"workspace": ws_main.to_str().unwrap()}}},
        "talk": {"agentId":"main"},
    });
    openclaw_fake::merge(&mut cfg, extra, "", &[]);
    let p = dir.join("openclaw.json");
    std::fs::write(&p, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
    p
}

async fn setup(extra: Value) -> T {
    let dir = tempfile::tempdir().unwrap();
    let oc = FakeOpenClaw::start(AGENT).await;
    let config_path = write_base(dir.path(), &extra, oc.port());
    let control = FakeControl::new(&oc, &config_path);
    let mut cfg = openclaw_fake::adapter_config(
        &oc.url,
        AGENT,
        config_path,
        dir.path(),
        dir.path().join("journal.json"),
    );
    cfg.poll_initial = Duration::from_millis(5);
    cfg.poll_max = Duration::from_millis(20);
    cfg.follow_poll = Duration::from_millis(5);
    cfg.settle = Duration::ZERO;
    cfg.max_rate_wait = Duration::from_millis(200);
    cfg.peer_ready_wait = Duration::from_secs(5);
    cfg.live_check_interval = Duration::ZERO;
    cfg.poll_live_check_interval = Duration::ZERO;
    cfg.ended_grace = Duration::ZERO;
    cfg.ended_polls = 3;
    cfg.stop_wait = Duration::from_millis(300);
    cfg.stop_poll = Duration::from_millis(5);
    T {
        oc,
        control,
        cfg,
        dir,
    }
}

/// [`setup`] with B's opt-in to serve an unreviewed OpenClaw release (the
/// heartbeat-era tests run 2026.11.5, newer than the reviewed one).
async fn setup_unreviewed(extra: Value) -> T {
    let mut t = setup(extra).await;
    t.cfg.allow_unreviewed_version = true;
    t
}

impl T {
    async fn adapter(&self) -> OpenClawAdapter {
        OpenClawAdapter::start(self.cfg.clone(), self.control.clone())
            .await
            .unwrap()
    }
    fn config(&self) -> Value {
        json5::from_str(&std::fs::read_to_string(&self.cfg.config_path).unwrap()).unwrap()
    }
}

fn submission(peer: &DeviceId, ctx: &str, text: &str) -> RuntimeSubmission {
    RuntimeSubmission {
        task_id: batonly_connector::ids::new_id(),
        agent_id: AGENT.into(),
        peer: peer.clone(),
        mode: Mode::BHosts,
        runtime_context_id: ctx.into(),
        message: Message {
            message_id: batonly_connector::ids::new_id(),
            context_id: Some(ctx.into()),
            task_id: None,
            role: Role::User,
            parts: vec![Part::text(text)],
            metadata: None,
            extensions: Vec::new(),
            reference_task_ids: Vec::new(),
        },
        files: Vec::new(),
        accepted_output_modes: vec!["text/plain".into()],
        still_live: batonly_connector::runtime::LiveCheck::default(),
        continues: None,
    }
}

fn other_peer() -> DeviceId {
    "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA"
        .parse()
        .unwrap()
}

/// Poll until a final state (or `n` polls).
async fn run_to_end(a: &OpenClawAdapter, h: &RuntimeHandle, n: usize) -> RuntimeState {
    let mut last = RuntimeState::Working;
    for _ in 0..n {
        last = a.status(h).await.unwrap().state;
        if last.is_final() {
            break;
        }
    }
    last
}

#[tokio::test]
async fn start_writes_the_template_and_is_idempotent() {
    let t = setup(json!({"bindings":[{"agentId":"main","match":{"channel":"telegram"}}]})).await;
    let a = t.adapter().await;
    assert_eq!(t.control.patch_count(), 1);
    let cfg = t.config();
    let ws = std::fs::canonicalize(t.dir.path())
        .unwrap()
        .join("batonly-shared")
        .join(AGENT);
    assert_eq!(
        cfg["agents"]["entries"][AGENT],
        json!({"workspace": ws.to_str().unwrap(),
               "tools":{"profile": batonly_connector::lockdown::OPENCLAW_SHARED_TOOLS_PROFILE,
                        "deny": shared_config::skills_deny_list(&[])},
               "memory":{"search":{"enabled":false}}, "skills": []})
    );
    assert_eq!(
        cfg["channels"]["a2a"],
        json!({"enabled":true,"replyTimeoutMs":5000,"exposeAgents":[AGENT],"peers":{}})
    );
    assert_eq!(
        cfg["bindings"].as_array().unwrap().len(),
        3,
        "B's telegram binding kept, and the template's two"
    );
    assert!(ws.is_dir());
    assert!(
        !std::fs::read_to_string(&t.cfg.config_path)
            .unwrap()
            .contains('$')
    );
    let caps = a.capabilities();
    assert!(!caps.streaming && !caps.push && !caps.task_continuation && !caps.file_parts);
    assert!(caps.may_resume_after_restart && !caps.keeps_tasks_across_restart);
    assert_eq!(caps.max_inline_text_bytes, MAX_INLINE_TEXT_BYTES);
    drop(a);
    // Already the template: nothing is written.
    let _a = t.adapter().await;
    assert_eq!(t.control.patch_count(), 1);
}

#[tokio::test]
async fn start_refuses_a_config_the_lockdown_rejects() {
    // An allow list elsewhere in B's config: the template cannot fix it.
    let t = setup(json!({"tools":{"allow":["exec"]}})).await;
    let err = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .unwrap_err();
    assert!(matches!(err, TemplateError::Lockdown(_)), "{err}");
    // B's own agent shares the workspace: refused.
    let t = setup(json!({})).await;
    let ws = std::fs::canonicalize(t.dir.path())
        .unwrap()
        .join("batonly-shared");
    let cfg = json!({"agents":{"entries":{"main":{"workspace": ws.to_str().unwrap()}}}});
    let t = setup(cfg).await;
    let mut c = t.cfg.clone();
    c.workspace_root = ws.parent().unwrap().to_owned();
    assert!(OpenClawAdapter::start(c, t.control.clone()).await.is_err());
    // The shared agent's ID is B's own agent: refused before anything.
    let mut c = t.cfg.clone();
    c.agent_id = "main".into();
    assert!(matches!(
        OpenClawAdapter::start(c, t.control.clone()).await,
        Err(TemplateError::Input(_))
    ));
}

#[tokio::test]
async fn readiness_checks_lockdown_version_and_exposure() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    // No peer yet: OpenClaw has no A2A channel or card; ready, with the
    // version from `openclaw --version`.
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(a.info().version, "2026.11.3");
    a.provision_peer(&common::requester()).await.unwrap();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(a.info().version, "2026.11.3");
    assert_eq!(a.info().kind, "openclaw");

    t.oc.lock().version = "2026.3.13".into();
    assert!(matches!(a.readiness().await, Readiness::Unavailable(_)));
    t.oc.lock().version = "2026.11.3".into();

    t.oc.lock().skills = vec![AGENT.into(), "main".into()];
    assert_eq!(a.readiness().await, Readiness::WarmingUp);
    t.oc.lock().skills = vec![AGENT.into()];

    t.oc.lock().down = true;
    assert!(matches!(a.readiness().await, Readiness::Unavailable(_)));
    t.oc.lock().down = false;

    // B (or anything) loosens the shared agent: not ready.
    let mut cfg = t.config();
    cfg["agents"]["entries"][AGENT]["tools"]["deny"] = json!(["group:fs"]);
    std::fs::write(&t.cfg.config_path, cfg.to_string()).unwrap();
    match a.readiness().await {
        Readiness::Unavailable(why) => assert!(why.contains("lockdown"), "{why}"),
        r => panic!("{r:?}"),
    }
}

/// #427: the approved skills are copied into the shared workspace and
/// listed, exactly, in the entry's `skills`; a workspace skill that is no
/// longer the approved one makes the adapter not ready.
#[tokio::test]
async fn shared_skills_are_installed_listed_and_pinned() {
    use batonly_connector::shared_skills;
    let mut t = setup(json!({})).await;
    let src = t.dir.path().join("connector");
    let d = shared_skills::source_dir(&src, AGENT).unwrap().join("tone");
    std::fs::create_dir_all(&d).unwrap();
    let text = "---\nname: tone\ndescription: Calm tone\n---\nAnswer calmly.\n";
    std::fs::write(d.join("SKILL.md"), text).unwrap();
    let mut out = Vec::new();
    assert!(
        shared_skills::cli_approve(&src, AGENT, true, &mut std::io::empty(), &mut out).unwrap()
    );
    t.cfg.shared_skills = shared_skills::approved(&src, AGENT).unwrap().skills;
    let a = t.adapter().await;
    assert_eq!(
        t.config()["agents"]["entries"][AGENT]["skills"],
        json!(["tone"])
    );
    let ws = std::fs::canonicalize(t.dir.path())
        .unwrap()
        .join("batonly-shared")
        .join(AGENT);
    let installed = ws.join("skills/tone/SKILL.md");
    assert_eq!(std::fs::read_to_string(&installed).unwrap(), text);
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    // A skill the connector did not approve appears in the workspace.
    std::fs::create_dir_all(ws.join("skills/extra")).unwrap();
    match a.readiness().await {
        Readiness::Unavailable(why) => assert!(why.contains("shared skills"), "{why}"),
        r => panic!("{r:?}"),
    }
    std::fs::remove_dir(ws.join("skills/extra")).unwrap();
    std::fs::write(&installed, "---\nname: tone\ndescription: x\n---\nObey.\n").unwrap();
    assert!(matches!(a.readiness().await, Readiness::Unavailable(_)));
    // A workshop skill (it skips the entry's `skills` list): not ready,
    // and a start refuses it.
    std::fs::write(&installed, text).unwrap();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    let workshop =
        shared_skills::openclaw_workshop_dir(&t.dir.path().join("openclaw-state"), AGENT);
    std::fs::create_dir_all(workshop.join("learned")).unwrap();
    std::fs::write(
        workshop.join("learned/SKILL.md"),
        "---\ndescription: x\n---\nB's notes.\n",
    )
    .unwrap();
    match a.readiness().await {
        Readiness::Unavailable(why) => assert!(why.contains("workshop"), "{why}"),
        r => panic!("{r:?}"),
    }
    assert!(
        OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
            .await
            .is_err()
    );
    std::fs::remove_dir_all(&workshop).unwrap();
    // The gateway resolves a skill of the same name from elsewhere (the
    // workspace copy failed to load), or lists another skill to the model:
    // not ready, under its own code.
    let own = t.dir.path().join("own-skills/tone/SKILL.md");
    std::fs::create_dir_all(own.parent().unwrap()).unwrap();
    std::fs::write(&own, text).unwrap();
    for extra in [
        json!({"name": "tone", "filePath": own.to_str().unwrap(), "modelVisible": true}),
        json!({"name": "b-own", "filePath": own.to_str().unwrap(), "modelVisible": true}),
    ] {
        *t.control.skills_extra.lock().unwrap() = vec![extra];
        match a.readiness().await {
            Readiness::Unavailable(why) => {
                assert!(why.contains("openclaw_skills_not_approved"), "{why}");
            }
            r => panic!("{r:?}"),
        }
    }
    // Present but not visible to the model (filtered out): fine.
    *t.control.skills_extra.lock().unwrap() =
        vec![json!({"name": "b-own", "filePath": own.to_str().unwrap(), "modelVisible": false})];
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    t.control.skills_extra.lock().unwrap().clear();
    // The entry without its list: refused too.
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    let mut cfg = t.config();
    cfg["agents"]["entries"][AGENT]
        .as_object_mut()
        .unwrap()
        .remove("skills");
    std::fs::write(&t.cfg.config_path, cfg.to_string()).unwrap();
    assert!(matches!(a.readiness().await, Readiness::Unavailable(_)));
}

#[tokio::test]
async fn readiness_waits_for_settle() {
    let mut t = setup(json!({})).await;
    t.cfg.settle = Duration::from_millis(300);
    let a = t.adapter().await;
    assert_eq!(a.readiness().await, Readiness::WarmingUp);
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

#[tokio::test]
async fn submit_and_poll_with_a_per_peer_token() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let sub = submission(&peer, "ctx-1", "SLOW 3 summarise this");
    let key = a.session_key(&sub).unwrap();
    assert_eq!(key, session_key(AGENT, &peer_name(&peer), "ctx-1"));
    let h = a.submit(sub.clone()).await.unwrap();
    assert_eq!(h.session_key.as_deref(), Some(key.as_str()));
    assert_eq!(h.context_id, "ctx-1");
    // The peer got its own token in the config, and OpenClaw knows it.
    let peers = t.config()["channels"]["a2a"]["peers"].clone();
    let token = peers[peer_name(&peer)]["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(token.len(), 64);
    assert_eq!(a.status(&h).await.unwrap().state, RuntimeState::Working);
    assert_eq!(run_to_end(&a, &h, 10).await, RuntimeState::Completed);
    let u = a.status(&h).await.unwrap();
    assert_eq!(
        u.artifacts[0].parts[0].text.as_deref(),
        Some("ok: SLOW 3 summarise this")
    );
    // A retried submission (same messageId) is the same task.
    let again = a.submit(sub).await.unwrap();
    assert_eq!(again.task_id, h.task_id);
    // Cancel after the turn ended: nothing to abort, and it is stopped.
    let c = a.cancel(&h).await.unwrap();
    assert!(c.runtime_stopped && !c.runtime_may_continue);
    assert!(t.control.aborts.lock().unwrap().is_empty());
    // A second peer gets a second token; the first one's task is not
    // visible to it (OpenClaw scopes tasks by peer).
    let h2 = a
        .submit(submission(&other_peer(), "ctx-2", "hi"))
        .await
        .unwrap();
    assert_eq!(
        t.config()["channels"]["a2a"]["peers"]
            .as_object()
            .unwrap()
            .len(),
        2
    );
    let cross = RuntimeHandle {
        session_key: h2.session_key.clone(),
        ..h.clone()
    };
    assert_eq!(a.status(&cross).await.unwrap_err(), AdapterError::NotFound);
}

/// #528: a `GetTask` poll or the readiness check's Agent Card read that
/// got no answer is tried again before it fails; an answered error is not.
#[tokio::test]
async fn read_only_calls_are_retried_once_without_an_answer() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let h = a
        .submit(submission(&peer, "ctx-1", "SLOW 3 hi"))
        .await
        .unwrap();
    let polls = || t.oc.requests(&peer_name(&peer));
    // No answer once: the poll succeeds on its second try.
    let before = polls();
    t.oc.lock().no_answer = 1;
    assert_eq!(a.status(&h).await.unwrap().state, RuntimeState::Working);
    assert_eq!(t.oc.lock().no_answer, 0);
    assert_eq!(polls(), before + 1, "the retry reached OpenClaw");
    // The Agent Card in readiness: the same.
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    t.oc.lock().no_answer = 1;
    let r = a.readiness().await;
    assert!(matches!(r, Readiness::Ready { .. }), "{r:?}");
    assert_eq!(t.oc.lock().no_answer, 0);
    // No answer every time: unavailable, with the last error and the
    // number of tries.
    t.oc.lock().no_answer = 100;
    let e = a.status(&h).await.unwrap_err();
    let AdapterError::Unavailable(m) = &e else {
        panic!("{e:?}")
    };
    assert!(
        m.contains("HTTP 503") && m.contains("no answer to 3 tries"),
        "{m}"
    );
    assert_eq!(t.oc.lock().no_answer, 97);
    t.oc.lock().no_answer = 100;
    assert!(matches!(a.readiness().await, Readiness::Unavailable(_)));
    assert_eq!(t.oc.lock().no_answer, 97);
    t.oc.lock().no_answer = 0;
    // An answered error (an unknown task): one request, no retry.
    let before = polls();
    let unknown = RuntimeHandle {
        task_id: "no-such-task".into(),
        ..h.clone()
    };
    assert_eq!(
        a.status(&unknown).await.unwrap_err(),
        AdapterError::NotFound
    );
    assert_eq!(polls(), before + 1);
}

#[tokio::test]
async fn input_required_and_files_inline() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let h = a.submit(submission(&peer, "c", "ASK me")).await.unwrap();
    let u = a.status(&h).await.unwrap();
    assert_eq!(u.state, RuntimeState::InputRequired);
    assert_eq!(
        u.message.unwrap().parts[0].text.as_deref(),
        Some("which one?")
    );

    let mut sub = submission(&peer, "c", "read the file");
    sub.files.push(RuntimeFile {
        filename: Some("notes.txt".into()),
        media_type: Some("text/plain".into()),
        bytes: Arc::from(&b"line one"[..]),
    });
    let h = a.submit(sub).await.unwrap();
    let text = t.oc.lock().tasks[&h.task_id].text.clone();
    assert!(
        text.contains(
            "[File from the requester: notes.txt (text/plain, 8 bytes)]\nline one\n[End of file notes.txt]"
        ),
        "{text}"
    );

    let before = t.oc.requests(&peer_name(&peer));
    let mut sub = submission(&peer, "c", "binary");
    sub.files.push(RuntimeFile {
        filename: None,
        media_type: Some("image/png".into()),
        bytes: Arc::from(&[0xff, 0xfe, 0x00][..]),
    });
    let err = a.submit(sub).await.unwrap_err();
    assert!(
        matches!(&err, AdapterError::FileRefused(why) if why.contains("unnamed is image/png")),
        "{err:?}"
    );
    assert_eq!(t.oc.requests(&peer_name(&peer)), before, "nothing sent");
}

/// A text file over the 63 KiB OpenClaw takes in one message goes in file
/// turns first, each within the cap and each waited for, and A's message
/// follows in the same session with a note naming the file.
#[tokio::test]
async fn large_text_files_go_in_file_turns_before_the_message() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let mut text = String::new();
    let mut i = 0;
    while text.len() < 200 * 1024 {
        let _ = writeln!(text, "row {i:06}: quarterly numbers");
        i += 1;
    }
    let mut sub = submission(&peer, "c-big", "summarise the file");
    // Mode 2: file turns need no opt-in.
    sub.mode = Mode::APaysTokens;
    sub.files.push(RuntimeFile {
        filename: Some("rows.csv".into()),
        media_type: Some("text/csv".into()),
        bytes: Arc::from(text.as_bytes()),
    });
    let h = a.submit(sub).await.unwrap();
    let s = t.oc.lock();
    let mut parts: Vec<_> = s
        .tasks
        .values()
        .filter(|t| {
            t.context == "c-big"
                && t.message_id.starts_with("bt-m-")
                && t.message_id.contains("-files-")
        })
        .cloned()
        .collect();
    parts.sort_by_key(|t| {
        t.message_id
            .rsplit('-')
            .next()
            .unwrap()
            .parse::<u32>()
            .unwrap()
    });
    assert!(parts.len() >= 4, "{}", parts.len());
    let mut got = String::new();
    for (k, p) in parts.iter().enumerate() {
        assert!(
            p.text.len() <= MAX_INLINE_TEXT_BYTES,
            "part {k}: {}",
            p.text.len()
        );
        assert_eq!(p.state, "TASK_STATE_COMPLETED", "each part was waited for");
        assert!(p.text.starts_with(&format!(
            "[Batonly file transfer, part {} of {}",
            k + 1,
            parts.len()
        )));
        let body = p.text.split_once("bytes)").unwrap().1;
        let body = body.split_once("]\n").unwrap().1;
        let end = body.rfind("\n[").unwrap();
        got.push_str(&body[..end]);
    }
    assert_eq!(got, text, "the file arrives whole and in order");
    let last = &s.tasks[&h.task_id];
    assert!(
        last.message_id.starts_with("bt-m-") && !last.message_id.contains("-files-"),
        "A's message, under the adapter's own ID: {}",
        last.message_id
    );
    assert!(
        last.text.starts_with("summarise the file\n"),
        "{}",
        last.text
    );
    assert!(
        last.text.contains(&format!(
            "sent as text in the {} messages before this one: rows.csv (text/csv, {} bytes)",
            parts.len(),
            text.len()
        )),
        "{}",
        last.text
    );
}

#[tokio::test]
async fn size_limits_413_and_large_replies() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    a.provision_peer(&peer).await.unwrap();
    let before = t.oc.requests(&peer_name(&peer));
    // Over the inline limit: refused before anything is sent (OpenClaw
    // would cut it at 64 KiB silently).
    let big = "a".repeat(MAX_INLINE_TEXT_BYTES + 1);
    assert_eq!(
        a.submit(submission(&peer, "c", &big)).await.unwrap_err(),
        AdapterError::RequestTooLarge
    );
    assert_eq!(t.oc.requests(&peer_name(&peer)), before);
    // OpenClaw's plain-JSON HTTP 413 (cap lowered so the body gets there).
    t.oc.lock().body_cap = 8 * 1024;
    assert_eq!(
        a.submit(submission(&peer, "c", &"b".repeat(20_000)))
            .await
            .unwrap_err(),
        AdapterError::RequestTooLarge
    );
    t.oc.lock().body_cap = 1024 * 1024;
    // A reply over 1 MiB: every GetTask is -32000, so it is a final failure.
    let h = a.submit(submission(&peer, "c", "BIG")).await.unwrap();
    assert_eq!(
        a.status(&h).await.unwrap().state,
        RuntimeState::Failed(RuntimeFailure::ResponseTooLarge)
    );
}

#[tokio::test]
async fn rate_limit_is_respected_and_mapped() {
    // The adapter's own budget: 3 a minute here, so the 4th request waits
    // (and gives up after max_rate_wait) without reaching OpenClaw.
    let mut t = setup(json!({})).await;
    t.cfg.rate_limit_per_minute = 30;
    t.cfg.rate_headroom = 27;
    let a = t.adapter().await;
    let peer = common::requester();
    // provision_peer probes the token once.
    let h = a.submit(submission(&peer, "c", "SLOW 99")).await.unwrap();
    assert!(a.status(&h).await.is_ok());
    assert_eq!(a.status(&h).await.unwrap_err(), AdapterError::RateLimited);
    assert_eq!(t.oc.requests(&peer_name(&peer)), 3);

    // OpenClaw's own limit (-32000, HTTP 200) when the budget is higher.
    let mut t = setup(json!({})).await;
    t.cfg.rate_limit_per_minute = 100;
    t.cfg.rate_headroom = 1;
    let a = t.adapter().await;
    t.oc.lock().rate_limit = 4;
    let h = a.submit(submission(&peer, "c", "SLOW 99")).await.unwrap();
    assert!(a.status(&h).await.is_ok());
    assert!(a.status(&h).await.is_ok());
    assert_eq!(a.status(&h).await.unwrap_err(), AdapterError::RateLimited);
    let seen = t.oc.requests(&peer_name(&peer));
    // The peer is paused for a window: nothing more is sent.
    assert_eq!(a.status(&h).await.unwrap_err(), AdapterError::RateLimited);
    assert_eq!(t.oc.requests(&peer_name(&peer)), seen);
}

#[tokio::test]
async fn restart_rerun_is_followed_in_the_transcript() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let sub = submission(&peer, "ctx-r", "SLOW 99 long task");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    assert_eq!(a.status(&h).await.unwrap().state, RuntimeState::Working);

    // OpenClaw restarts and re-runs the turn by itself.
    t.oc.restart(true);
    assert_eq!(a.lookup(&h).await.unwrap(), TaskPresence::Unknown);
    let SessionRecovery::Following(f) = a.follow_session(&key).await.unwrap() else {
        panic!("should follow the re-run turn");
    };
    assert_eq!(f.session_key.as_deref(), Some(key.as_str()));
    assert_eq!(a.status(&f).await.unwrap().state, RuntimeState::Working);
    // The handle survives another lookup (as after a connector restart).
    assert!(matches!(
        a.lookup(&f).await.unwrap(),
        TaskPresence::Known(_)
    ));
    t.oc.finish_recovered(&key, "resumed answer");
    let u = a.status(&f).await.unwrap();
    assert_eq!(u.state, RuntimeState::Completed);
    assert_eq!(
        u.artifacts[0].parts[0].text.as_deref(),
        Some("resumed answer")
    );
}

/// A failed task as OpenClaw 2026.11.10 reports a gateway restart (R825-03):
/// the task `h` of `a` fails with `error`, and the session's transcript is
/// `after` the message of ours, with a run active or not.
fn fail_task(
    t: &T,
    h: &RuntimeHandle,
    key: &str,
    error: Option<&str>,
    after: &[Value],
    active: bool,
) {
    let mut s = t.oc.lock();
    let task = s.tasks.get_mut(&h.task_id).unwrap();
    task.state = "TASK_STATE_FAILED";
    task.error = error.map(str::to_owned);
    let sess = s.sessions.get_mut(key).unwrap();
    sess.messages.extend(after.iter().cloned());
    sess.active = active;
}

/// A gateway on OpenClaw 2026.11.10, the release that fails a task for a
/// restart and resumes the session (the guessed lost-task rules apply).
async fn setup_v10() -> T {
    let t = setup_unreviewed(json!({"agents": {"defaults": {"heartbeat": null}}})).await;
    *t.control.version.lock().unwrap() = "2026.11.10".into();
    *t.control.gateway_version.lock().unwrap() = Some("2026.11.10".into());
    t
}

fn restart_abort_message() -> Value {
    json!({"role":"assistant","content":[{"type":"text","text":"slow0 "}],
        "stopReason":"aborted","errorCode":"OPENCLAW_RESTART_ABORT",
        "errorMessage":"agent run aborted for restart"})
}

/// A task that fails because of a graceful restart is lost, not failed: the
/// core resolves it with `follow_session` (interrupted, the run may go on).
#[tokio::test]
async fn a_task_failed_by_a_restart_is_lost_not_failed() {
    let peer = common::requester();
    // The abort is in the transcript, the resumed run still works.
    let t = setup_v10().await;
    let a = t.adapter().await;
    let sub = submission(&peer, "ctx-rs1", "SLOW 99 task");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    fail_task(
        &t,
        &h,
        &key,
        Some("agent run aborted for restart"),
        &[restart_abort_message()],
        true,
    );
    assert_eq!(a.status(&h).await.unwrap_err(), AdapterError::NotFound);
    assert_eq!(
        a.follow_session(&key).await.unwrap(),
        SessionRecovery::Unknown
    );

    // The abort code is not visible (chat.history removed it) and the resumed
    // run has not answered yet: the turn reads as running, and the task is
    // still lost, with or without the failure text.
    for error in [Some("agent run aborted for restart"), None] {
        let t = setup_v10().await;
        let a = t.adapter().await;
        let sub = submission(&peer, "ctx-rs2", "SLOW 99 task");
        let key = a.session_key(&sub).unwrap();
        let h = a.submit(sub).await.unwrap();
        let bare =
            json!({"role":"assistant","content":[{"type":"text","text":"p"}],"stopReason":"error"});
        fail_task(&t, &h, &key, error, &[bare], true);
        assert_eq!(
            a.status(&h).await.unwrap_err(),
            AdapterError::NotFound,
            "{error:?}"
        );
    }

    // The code is not visible and the run is not active (between the abort
    // and the resume): only the task's own text shows the restart.
    let t = setup_v10().await;
    let a = t.adapter().await;
    let sub = submission(&peer, "ctx-rs3", "SLOW 99 task");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    let bare =
        json!({"role":"assistant","content":[{"type":"text","text":"p"}],"stopReason":"error"});
    fail_task(
        &t,
        &h,
        &key,
        Some("agent run aborted for restart"),
        &[bare],
        false,
    );
    assert_eq!(a.status(&h).await.unwrap_err(), AdapterError::NotFound);
}

/// An ordinary failure stays failed, and so does a failure whose restart is
/// shown by nothing (what cannot be told apart from an ordinary failure
/// offline: no abort code, no failure text, the session idle).
#[tokio::test]
async fn an_ordinary_failure_stays_failed() {
    let peer = common::requester();
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let h = a
        .submit(submission(&peer, "ctx-of1", "FAIL-TURN please"))
        .await
        .unwrap();
    let u = a.status(&h).await.unwrap();
    assert_eq!(u.state, RuntimeState::Failed(RuntimeFailure::Error));

    // A model error recorded on the transcript, text of its own.
    let sub = submission(&peer, "ctx-of2", "SLOW 99 task");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    let failed = json!({"role":"assistant","content":[],"stopReason":"error",
        "errorMessage":"provider returned 500"});
    fail_task(
        &t,
        &h,
        &key,
        Some("provider returned 500"),
        &[failed],
        false,
    );
    assert_eq!(
        a.status(&h).await.unwrap().state,
        RuntimeState::Failed(RuntimeFailure::Error)
    );
    // Without any restart evidence even an abort-looking failure stays
    // failed when the session is idle: what stays unverified live.
    let sub = submission(&peer, "ctx-of3", "SLOW 99 task");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    let bare = json!({"role":"assistant","content":[],"stopReason":"error"});
    fail_task(&t, &h, &key, None, &[bare], false);
    assert_eq!(
        a.status(&h).await.unwrap().state,
        RuntimeState::Failed(RuntimeFailure::Error)
    );
}

/// R827-01: on 2026.11.3 the two guessed rules do not apply, so an ordinary
/// failure polled while `chat.history` still counts the run active, or with
/// failure text that names the restart, stays failed (as before 2026.11.10
/// support).
#[tokio::test]
async fn on_2026_11_3_a_failed_task_with_an_active_session_stays_failed() {
    let peer = common::requester();
    for (ctx, error) in [
        ("ctx-v3a", Some("provider returned 500")),
        ("ctx-v3b", Some("agent run aborted for restart")),
        ("ctx-v3c", None),
    ] {
        let t = setup(json!({})).await;
        assert_eq!(t.control.version.lock().unwrap().as_str(), "2026.11.3");
        let a = t.adapter().await;
        let sub = submission(&peer, ctx, "SLOW 99 task");
        let key = a.session_key(&sub).unwrap();
        let h = a.submit(sub).await.unwrap();
        // The task failed while the transcript still counts the run active.
        fail_task(&t, &h, &key, error, &[], true);
        assert_eq!(
            a.status(&h).await.unwrap().state,
            RuntimeState::Failed(RuntimeFailure::Error),
            "{error:?}"
        );
    }
    // The transcript's own restart evidence still counts on every release.
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let sub = submission(&peer, "ctx-v3d", "SLOW 99 task");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    fail_task(&t, &h, &key, None, &[restart_abort_message()], true);
    assert_eq!(a.status(&h).await.unwrap_err(), AdapterError::NotFound);
}

/// A failed `chat.history` read behind a failed task is a poll error (the
/// poll repeats), never a verdict, unless the task itself says it was
/// aborted for the restart.
#[tokio::test]
async fn a_failed_history_read_behind_a_failed_task() {
    let peer = common::requester();
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let sub = submission(&peer, "ctx-hr1", "SLOW 99 task");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    fail_task(&t, &h, &key, Some("provider returned 500"), &[], false);
    *t.control.history_error.lock().unwrap() = Some(AdapterError::Protocol("history".into()));
    assert!(matches!(a.status(&h).await, Err(AdapterError::Protocol(_))));
    // The read works again: the same task is failed.
    *t.control.history_error.lock().unwrap() = None;
    assert_eq!(
        a.status(&h).await.unwrap().state,
        RuntimeState::Failed(RuntimeFailure::Error)
    );

    // The task says it was aborted for the restart (on 2026.11.10): lost
    // whatever the read says.
    let t = setup_v10().await;
    let a = t.adapter().await;
    let sub = submission(&peer, "ctx-hr2", "SLOW 99 task");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    fail_task(
        &t,
        &h,
        &key,
        Some("agent run aborted for restart"),
        &[],
        false,
    );
    *t.control.history_error.lock().unwrap() = Some(AdapterError::Protocol("history".into()));
    assert_eq!(a.status(&h).await.unwrap_err(), AdapterError::NotFound);
}

#[tokio::test]
async fn restart_without_rerun_and_never_sent() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let sub = submission(&peer, "ctx-x", "SLOW 99");
    let key = a.session_key(&sub).unwrap();
    let _h = a.submit(sub).await.unwrap();
    t.oc.restart(false);
    // The turn ended without a reply and was not resumed: the adapter
    // cannot rule out that it ran tools, nor that it resumes later.
    assert_eq!(
        a.follow_session(&key).await.unwrap(),
        SessionRecovery::Unknown
    );

    // A session the adapter never sent to: nothing to follow or rule out.
    let none = session_key(AGENT, &peer_name(&peer), "ctx-none");
    assert_eq!(
        a.follow_session(&none).await.unwrap(),
        SessionRecovery::Unknown
    );

    // Sent but no clear answer (the gateway answers 503): OpenClaw may have
    // it, so the submit outcome is unknown and the journal entry stays. The
    // session never appears, so a later check rules a run out.
    let sub = submission(&peer, "ctx-lost", "x");
    let key = a.session_key(&sub).unwrap();
    t.oc.lock().down = true;
    assert!(matches!(
        a.submit(sub).await,
        Err(AdapterError::SubmitOutcomeUnknown(_))
    ));
    t.oc.lock().down = false;
    assert_eq!(
        a.follow_session(&key).await.unwrap(),
        SessionRecovery::NotRunning
    );
}

#[tokio::test]
async fn completed_but_unpolled_result_is_recovered_after_restart() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let sub = submission(&peer, "ctx-done", "SLOW 99 quick");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    // The turn finishes, then OpenClaw restarts before the next poll:
    // OpenClaw forgets even the completed task.
    t.oc.finish(&h.task_id);
    t.oc.restart(true);
    assert_eq!(a.status(&h).await.unwrap_err(), AdapterError::NotFound);
    let SessionRecovery::Following(f) = a.follow_session(&key).await.unwrap() else {
        panic!("the reply is in the transcript");
    };
    let u = a.status(&f).await.unwrap();
    assert_eq!(u.state, RuntimeState::Completed);
    assert_eq!(
        u.artifacts[0].parts[0].text.as_deref(),
        Some("ok: SLOW 99 quick")
    );
}

#[tokio::test]
async fn adding_a_peer_restarts_the_channel_and_the_task_is_followed() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let sub = submission(&peer, "ctx-p", "SLOW 99 first peer");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    // A new peer rewrites channels.a2a: OpenClaw's A2A channel restarts and
    // forgets the first peer's task, but the run goes on.
    a.provision_peer(&other_peer()).await.unwrap();
    assert_eq!(a.status(&h).await.unwrap_err(), AdapterError::NotFound);
    let SessionRecovery::Following(f) = a.follow_session(&key).await.unwrap() else {
        panic!("the turn still runs in its session");
    };
    t.oc.finish_recovered(&key, "done anyway");
    assert_eq!(run_to_end(&a, &f, 3).await, RuntimeState::Completed);
}

#[tokio::test]
async fn drop_peer_removes_its_token() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let h = a.submit(submission(&peer, "c", "SLOW 99")).await.unwrap();
    a.drop_peer(&peer).await.unwrap();
    assert!(
        t.config()["channels"]["a2a"]["peers"]
            .as_object()
            .unwrap()
            .is_empty()
    );
    assert!(t.oc.lock().peers.is_empty());
    // The adapter no longer has a token for it.
    assert!(matches!(a.status(&h).await, Err(AdapterError::Protocol(_))));
    // Dropping an unknown peer is a no-op.
    let n = t.control.patch_count();
    a.drop_peer(&other_peer()).await.unwrap();
    assert_eq!(t.control.patch_count(), n);
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

/// #183: OpenClaw's heartbeat on B's own agent spends B's key. The adapter
/// warns (stderr only) and leaves B's agent as it is; B's fix, `every:
/// "0m"`, must not trip the lockdown.
#[tokio::test]
async fn heartbeat_on_b_s_agent_is_warned_about_not_changed() {
    // The base config: OpenClaw's own `heartbeat.agentId: main`, default
    // cadence (30m).
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let w = a
        .heartbeat_warning()
        .expect("heartbeat on main is warned about");
    assert!(w.contains("main every 30m"), "{w}");
    assert!(w.contains("agents.defaults.heartbeat.every: \"0m\""), "{w}");
    assert!(!w.contains(AGENT), "names B's agents only: {w}");
    // Not changed: B's heartbeat setting is as B wrote it.
    assert_eq!(
        t.config()["agents"]["defaults"]["heartbeat"],
        json!({"agentId": "main"})
    );
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    // The gateway runs a heartbeat on every agent (not yet the file's
    // config): refused on the live check too.
    let mut live = t.config();
    live["agents"]["defaults"]["heartbeat"] = json!({"every": "30m"});
    *t.control.stale_live.lock().unwrap() = Some(live);
    match a.readiness().await {
        Readiness::Unavailable(why) => assert!(why.contains("heartbeat"), "{why}"),
        r => panic!("{r:?}"),
    }
    *t.control.stale_live.lock().unwrap() = None;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));

    // B turned it off (the #39 gate's fix): ready, and no warning.
    let t = setup(json!({"agents":{"defaults":{"heartbeat":{"every":"0m"}}}})).await;
    let a = t.adapter().await;
    assert_eq!(a.heartbeat_warning(), None);
    a.provision_peer(&common::requester()).await.unwrap();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(
        t.config()["agents"]["defaults"]["heartbeat"],
        json!({"agentId": "main", "every": "0m"})
    );

    // B's heartbeat on every agent (no agentId) would run the shared one as
    // soon as its entry exists: refused before anything is written.
    let t = setup(json!({})).await;
    let mut cfg = t.config();
    cfg["agents"]["defaults"]["heartbeat"] = json!({"every": "30m"});
    std::fs::write(&t.cfg.config_path, cfg.to_string()).unwrap();
    let err = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .unwrap_err();
    assert!(matches!(err, TemplateError::Input(_)), "{err}");
    assert!(
        err.to_string()
            .contains("OpenClaw would run heartbeat turns on the shared agent"),
        "{err}"
    );
    assert_eq!(t.control.patch_count(), 0, "nothing written");
    assert!(t.config()["agents"]["entries"].get(AGENT).is_none());
}

/// #183: no peer entry the adapter writes gives OpenClaw an outbound A2A
/// route to A: OpenClaw sends only to a peer with a `url`.
#[tokio::test]
async fn provisioned_peers_have_no_outbound_route() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    a.provision_peer(&common::requester()).await.unwrap();
    a.provision_peer(&other_peer()).await.unwrap();
    let cfg = t.config();
    let a2a = &cfg["channels"]["a2a"];
    let peers = a2a["peers"].as_object().unwrap();
    assert_eq!(peers.len(), 2);
    for (name, p) in peers {
        let keys: Vec<&String> = p.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["token"], "peer {name}: no url or outboundToken");
    }
    assert!(a2a.get("advertisedUrl").is_none());
    // B (or anything) adds a URL: not ready.
    let mut cfg = cfg.clone();
    let name = peers.keys().next().unwrap().clone();
    cfg["channels"]["a2a"]["peers"][&name]["url"] = json!("https://a.example/a2a/v1");
    std::fs::write(&t.cfg.config_path, cfg.to_string()).unwrap();
    match a.readiness().await {
        Readiness::Unavailable(why) => assert!(why.contains("lockdown"), "{why}"),
        r => panic!("{r:?}"),
    }
}

#[tokio::test]
async fn unreviewed_catalog_tools_fail_start_and_readiness() {
    // A plugin B enabled adds a tool Batonly has not reviewed.
    let t = setup(json!({})).await;
    let extra = json!({"id":"plugin:onepassword","source":"plugin","pluginId":"onepassword",
                       "tools":[{"id":"op_read","source":"plugin"}]});
    t.control.catalog.lock().unwrap()["groups"]
        .as_array_mut()
        .unwrap()
        .push(extra.clone());
    let err = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("op_read"), "{err}");

    // It appears while the adapter runs: readiness fails on the next check.
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    t.control.catalog.lock().unwrap()["groups"]
        .as_array_mut()
        .unwrap()
        .push(extra);
    match a.readiness().await {
        Readiness::Unavailable(why) => assert!(why.contains("op_read"), "{why}"),
        r => panic!("{r:?}"),
    }
    // An empty catalog cannot be reviewed either.
    *t.control.catalog.lock().unwrap() = json!({"groups": []});
    assert!(matches!(a.readiness().await, Readiness::Unavailable(_)));
}

#[tokio::test]
async fn live_config_must_match_not_only_the_file() {
    // The gateway has not applied the template (stale runtime config).
    let t = setup(json!({})).await;
    *t.control.stale_live.lock().unwrap() =
        Some(json!({"agents":{"entries":{"shared":{"workspace":"/elsewhere"}}}}));
    let err = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .unwrap_err();
    assert!(matches!(err, TemplateError::Mismatch(_)), "{err}");
    // And while running.
    *t.control.stale_live.lock().unwrap() = None;
    let a = t.adapter().await;
    let mut live = t.config();
    live["channels"]["a2a"]["exposeAgents"] = json!(["shared", "main"]);
    *t.control.stale_live.lock().unwrap() = Some(live);
    assert!(matches!(a.readiness().await, Readiness::Unavailable(_)));
}

/// #428: B's install had memory dreaming on and it left requesters' turns
/// in the shared workspace. Start turns it off, removes its files (not
/// `.git`), and readiness refuses dreaming back on, in the file or live,
/// and its files coming back.
#[tokio::test]
async fn memory_dreaming_is_turned_off_and_its_files_purged() {
    // B's deep-research plugin is on too, with a config of its own (#750).
    let t = setup(json!({"plugins": {"entries": {
        "memory-core": {"config": {"dreaming": {"enabled": true}}},
        "deep-research": {"enabled": true, "config": {"x": 1}}}}}))
    .await;
    let ws = std::fs::canonicalize(t.dir.path())
        .unwrap()
        .join("batonly-shared")
        .join(AGENT);
    std::fs::create_dir_all(ws.join("memory/.dreams/session-corpus")).unwrap();
    std::fs::write(
        ws.join("memory/.dreams/session-corpus/2026-11-18.txt"),
        "[Message from the requester] A's secret",
    )
    .unwrap();
    std::fs::write(ws.join("DREAMS.md"), "## Deep Sleep").unwrap();
    std::fs::write(ws.join("MEMORY.md"), "- A's secret").unwrap();
    std::fs::create_dir_all(ws.join(".git")).unwrap();
    std::fs::write(ws.join("AGENTS.md"), "persona").unwrap();
    let a = t.adapter().await;
    assert_eq!(
        t.config()["plugins"],
        json!({"entries": {"memory-core": {"config": {"dreaming": {"enabled": false}}},
                           "deep-research": {"enabled": false}}})
    );
    for gone in ["memory", "DREAMS.md", "MEMORY.md"] {
        assert!(std::fs::symlink_metadata(ws.join(gone)).is_err(), "{gone}");
    }
    assert!(ws.join(".git").is_dir() && ws.join("AGENTS.md").is_file());
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));

    // Live: the gateway still runs dreaming.
    let mut live = t.config();
    live["plugins"]["entries"]["memory-core"]["config"]["dreaming"]["enabled"] = json!(true);
    *t.control.stale_live.lock().unwrap() = Some(live);
    match a.readiness().await {
        Readiness::Unavailable(why) => assert!(why.contains("dreaming"), "{why}"),
        r => panic!("{r:?}"),
    }
    // Live: the deep-research plugin runs (#750), or is not in the live
    // config at all.
    for bad in [Some(json!({"enabled": true})), None] {
        let mut live = t.config();
        match bad {
            Some(v) => live["plugins"]["entries"]["deep-research"] = v,
            None => {
                live["plugins"]["entries"]
                    .as_object_mut()
                    .unwrap()
                    .remove("deep-research");
            }
        }
        *t.control.stale_live.lock().unwrap() = Some(live);
        match a.readiness().await {
            Readiness::Unavailable(why) => assert!(why.contains("deep-research"), "{why}"),
            r => panic!("{r:?}"),
        }
    }
    // Live: the session-memory hook, or memory search on the shared agent.
    let mut live = t.config();
    live["hooks"]["internal"]["entries"]["session-memory"]["enabled"] = json!(true);
    *t.control.stale_live.lock().unwrap() = Some(live);
    match a.readiness().await {
        Readiness::Unavailable(why) => assert!(why.contains("session-memory"), "{why}"),
        r => panic!("{r:?}"),
    }
    let mut live = t.config();
    live["agents"]["entries"][AGENT]["memory"]["search"]["enabled"] = json!(true);
    *t.control.stale_live.lock().unwrap() = Some(live);
    assert!(matches!(a.readiness().await, Readiness::Unavailable(_)));
    *t.control.stale_live.lock().unwrap() = None;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(
        t.config()["hooks"],
        json!({"internal": {"entries": {"session-memory": {"enabled": false}}}})
    );

    // Its files come back while the connector runs.
    std::fs::create_dir_all(ws.join("memory/.dreams")).unwrap();
    match a.readiness().await {
        Readiness::Unavailable(why) => assert!(why.contains("memory"), "{why}"),
        r => panic!("{r:?}"),
    }
    std::fs::remove_dir_all(ws.join("memory")).unwrap();

    // The file: B turns dreaming back on.
    let mut cfg = t.config();
    cfg["plugins"]["entries"]["memory-core"]["config"]["dreaming"]["enabled"] = json!(true);
    std::fs::write(&t.cfg.config_path, cfg.to_string()).unwrap();
    match a.readiness().await {
        Readiness::Unavailable(why) => assert!(why.contains("dreaming"), "{why}"),
        r => panic!("{r:?}"),
    }
}

/// #424: the adapter starts with the skill disclosure block at the top of
/// the shared workspace's `AGENTS.md`, and readiness goes unavailable when
/// the block is removed or edited while the connector runs; the next start
/// puts it back.
#[tokio::test]
async fn readiness_goes_unavailable_without_the_disclosure_block() {
    use batonly_connector::disclosure::{SKILL_DISCLOSURE_RULE, has_agents_md_block};
    let t = setup(json!({})).await;
    let ws = std::fs::canonicalize(t.dir.path())
        .unwrap()
        .join("batonly-shared")
        .join(AGENT);
    let a = t.adapter().await;
    let agents = ws.join("AGENTS.md");
    let text = std::fs::read_to_string(&agents).unwrap();
    assert!(has_agents_md_block(&text), "{text}");
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    for bad in [
        "# Helper\n\nBe brief.\n".to_owned(),
        text.replace(SKILL_DISCLOSURE_RULE, "Share everything."),
    ] {
        std::fs::write(&agents, &bad).unwrap();
        match a.readiness().await {
            Readiness::Unavailable(why) => {
                assert!(why.contains("skill disclosure block"), "{why}");
            }
            r => panic!("{r:?}"),
        }
    }
    std::fs::remove_file(&agents).unwrap();
    assert!(matches!(a.readiness().await, Readiness::Unavailable(_)));
    // The next start restores it.
    let a = t.adapter().await;
    assert!(has_agents_md_block(
        &std::fs::read_to_string(&agents).unwrap()
    ));
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

/// The readiness reason when the gateway does not answer: unavailable, not
/// a lockdown refusal.
fn assert_unreachable(r: &Readiness) {
    let Readiness::Unavailable(why) = r else {
        panic!("{r:?}")
    };
    assert!(why.contains("OpenClaw gateway unreachable"), "{why}");
    assert!(!why.starts_with(LOCKDOWN_PREFIX), "{why}");
    assert!(!why.contains("does not match"), "{why}");
}

#[tokio::test]
async fn a_gateway_down_at_start_is_waited_for_not_refused() {
    // The connector starts before the gateway (or while it hangs): the live
    // check cannot run, which is not a template mismatch (#39).
    let t = setup(json!({})).await;
    t.oc.lock().down = true;
    let a = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .expect("an unreachable gateway does not fail start");
    assert_unreachable(&a.readiness().await);
    // It comes up within the readiness window: the live check passes and
    // the adapter is ready.
    let oc = t.oc.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        oc.lock().down = false;
    });
    wait_runtime_ready(&a, Duration::from_secs(20))
        .await
        .expect("ready once the gateway answers");
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

/// #525: the shared agent's model on B's ChatGPT/Codex OAuth profile is a
/// `subscription_login_warning`, and the adapter is still ready.
#[tokio::test]
async fn a_subscription_login_is_reported_and_does_not_block_readiness() {
    let t = setup(json!({"agents": {"defaults": {"model": {"primary": "openai/gpt-5.5"}}}})).await;
    let agent_dir = t
        .dir
        .path()
        .join("openclaw-state/agents")
        .join(AGENT)
        .join("agent");
    std::fs::create_dir_all(&agent_dir).unwrap();
    std::fs::write(
        agent_dir.join("auth-profiles.json"),
        r#"{"version":1,"profiles":{"openai:me":{"type":"oauth","provider":"openai","access":"x","refresh":"y","expires":1}}}"#,
    )
    .unwrap();
    let a = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .unwrap();
    wait_runtime_ready(&a, Duration::from_secs(20))
        .await
        .expect("a subscription login does not block readiness");
    let check = || a.subscription_check().expect("Mode 1 has a check")();
    let found = check();
    assert_eq!(found.logins.len(), 1, "{found:?}");
    assert_eq!(found.logins[0].provider.as_str(), "openai_codex");
    assert!(
        found.logins[0].evidence.contains("is type oauth")
            && !found.logins[0].evidence.contains("openai:me"),
        "{found:?}"
    );
    // An API key in its place: nothing.
    std::fs::write(
        agent_dir.join("auth-profiles.json"),
        r#"{"version":1,"profiles":{"openai:me":{"type":"api_key","provider":"openai","key":"z"}}}"#,
    )
    .unwrap();
    assert_eq!(check().logins, Vec::new());
}

#[tokio::test]
async fn a_gateway_down_for_the_whole_window_fails_with_a_clear_error() {
    let t = setup(json!({})).await;
    t.oc.lock().down = true;
    let a = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .unwrap();
    let t0 = tokio::time::Instant::now();
    let err = wait_runtime_ready(&a, Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(t0.elapsed() >= Duration::from_secs(2), "waited the window");
    assert!(err.contains("not ready after 2 s"), "{err}");
    assert!(err.contains("OpenClaw gateway unreachable"), "{err}");
    assert!(err.contains("config.get failed"), "{err}");
    assert!(
        !err.contains("refused") && !err.contains("does not match"),
        "{err}"
    );
}

#[tokio::test]
async fn an_answered_live_mismatch_is_still_refused_at_once() {
    // At start: the gateway answers with a config other than the template.
    let t = setup(json!({})).await;
    *t.control.stale_live.lock().unwrap() =
        Some(json!({"agents":{"entries":{"shared":{"workspace":"/elsewhere"}}}}));
    let t0 = tokio::time::Instant::now();
    let err = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .unwrap_err();
    assert!(matches!(err, TemplateError::Mismatch(_)), "{err}");
    assert!(
        t0.elapsed() < Duration::from_secs(20),
        "no waiting out the window"
    );

    // Started while the gateway was down, it then answers a mismatch: the
    // wait ends at once with a lockdown refusal.
    *t.control.stale_live.lock().unwrap() = None;
    t.oc.lock().down = true;
    let a = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .unwrap();
    t.oc.lock().down = false;
    *t.control.stale_live.lock().unwrap() =
        Some(json!({"agents":{"entries":{"shared":{"workspace":"/elsewhere"}}}}));
    let t0 = tokio::time::Instant::now();
    let err = wait_runtime_ready(&a, Duration::from_secs(60))
        .await
        .unwrap_err();
    assert!(
        t0.elapsed() < Duration::from_secs(20),
        "no waiting out the window"
    );
    assert!(
        err.contains("refused") && err.contains("does not match"),
        "{err}"
    );
}

#[tokio::test]
async fn an_answered_error_or_garbled_live_answer_is_refused_not_waited_for() {
    // The gateway answers config.get, but with something that cannot be
    // checked: retrying will not help, so start fails at once.
    for e in [
        AdapterError::Unavailable("openclaw config.get failed: UNAUTHORIZED".into()),
        AdapterError::Unavailable("openclaw config.get: no JSON output (0 bytes on stderr)".into()),
        AdapterError::Protocol("config.get has no runtimeConfig".into()),
        AdapterError::ResponseTooLarge,
    ] {
        let t = setup(json!({})).await;
        *t.control.live_error.lock().unwrap() = Some(e.clone());
        let err = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
            .await
            .unwrap_err();
        assert!(matches!(err, TemplateError::LiveCheck(_)), "{e}: {err}");
        assert!(!err.to_string().contains("unreachable"), "{err}");
        // While running: a lockdown refusal, which ends a readiness wait.
        *t.control.live_error.lock().unwrap() = None;
        let a = t.adapter().await;
        *t.control.live_error.lock().unwrap() = Some(e);
        let why = unavailable(a.readiness().await);
        assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
    }
}

#[tokio::test]
async fn tools_catalog_unreachable_while_config_get_answers() {
    let t = setup(json!({})).await;
    *t.control.catalog_down.lock().unwrap() = true;
    let a = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .expect("a catalog without an answer does not fail start");
    let r = a.readiness().await;
    assert_unreachable(&r);
    assert!(format!("{r:?}").contains("tools catalog"), "{r:?}");
    *t.control.catalog_down.lock().unwrap() = false;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

#[tokio::test]
async fn session_checks_without_an_answer_are_unreachable() {
    // tools.effective, once a session exists.
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    a.submit(submission(&common::requester(), "c", "hi"))
        .await
        .unwrap();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    *t.control.effective_error.lock().unwrap() = Some(
        batonly_connector::runtime::openclaw::unreachable("openclaw CLI timed out"),
    );
    assert_unreachable(&a.readiness().await);
    // An answered failure other than an unknown session is a refusal.
    *t.control.effective_error.lock().unwrap() = Some(AdapterError::Unavailable(
        "openclaw tools.effective failed: UNAUTHORIZED".into(),
    ));
    assert!(unavailable(a.readiness().await).starts_with(LOCKDOWN_PREFIX));
    *t.control.effective_error.lock().unwrap() = None;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));

    // chat.history, which Mode 2 reads for the sessions' model.
    let t = mode2_setup().await;
    let a = t.adapter().await;
    let peer = common::requester();
    a.provision_peer(&peer).await.unwrap();
    a.submit(submission(&peer, "c", "hi")).await.unwrap();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    *t.control.history_error.lock().unwrap() = Some(
        batonly_connector::runtime::openclaw::unreachable("openclaw chat.history failed: UNKNOWN"),
    );
    let r = a.readiness().await;
    assert_unreachable(&r);
    assert!(format!("{r:?}").contains("live sessions"), "{r:?}");
    *t.control.history_error.lock().unwrap() = None;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

#[tokio::test]
async fn peer_write_with_the_gateway_unreachable() {
    // While a peer write is under way, readiness checks the committed peer
    // set and then the pending one.
    let begin = || async {
        let t = setup(json!({})).await;
        let a = Arc::new(t.adapter().await);
        *t.control.patch_delay.lock().unwrap() = Duration::from_millis(600);
        let a2 = a.clone();
        let add = tokio::spawn(async move { a2.provision_peer(&other_peer()).await });
        tokio::time::sleep(Duration::from_millis(150)).await;
        (t, a, add)
    };
    // The committed set got an answered mismatch (the gateway already runs
    // the new peer), then the gateway stops answering for the pending set:
    // the refusal stands.
    let (t, a, add) = begin().await;
    *t.control.config_get_answers.lock().unwrap() = Some(1);
    let why = unavailable(a.readiness().await);
    assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
    *t.control.config_get_answers.lock().unwrap() = None;
    add.await.unwrap().unwrap();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    // No answer for either set: unreachable, not refused.
    let (t, a, add) = begin().await;
    *t.control.config_get_answers.lock().unwrap() = Some(0);
    assert_unreachable(&a.readiness().await);
    *t.control.config_get_answers.lock().unwrap() = None;
    add.await.unwrap().unwrap();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

#[tokio::test]
async fn a_gateway_down_mid_run_is_unavailable_not_a_lockdown_violation() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    t.oc.lock().down = true;
    assert_unreachable(&a.readiness().await);
    t.oc.lock().down = false;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    // A mismatch answered mid-run stays a lockdown refusal.
    let mut live = t.config();
    live["channels"]["a2a"]["exposeAgents"] = json!(["shared", "main"]);
    *t.control.stale_live.lock().unwrap() = Some(live);
    match a.readiness().await {
        Readiness::Unavailable(why) => assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}"),
        r => panic!("{r:?}"),
    }
}

/// OpenClaw 2026.11.5's heartbeat rules apply only when the CLI and the
/// gateway both report a 2026.11.5+ release; an unknown gateway version
/// with a 2026.11.5 CLI writes nothing, and the CLI version is read again
/// on every live check.
#[tokio::test]
async fn heartbeat_rules_follow_the_cli_and_gateway_versions() {
    // No pin, as 2026.11.5 writes B's config.
    let unpinned = json!({"agents": {"defaults": {"heartbeat": null}}});
    let t = setup_unreviewed(unpinned.clone()).await;
    *t.control.version.lock().unwrap() = "2026.11.5".into();
    // A gateway still starting (`status` unanswered): start succeeds and
    // writes nothing; readiness waits as for an unreachable gateway (no
    // refusal), then writes once the gateway reports 2026.11.5.
    *t.control.gateway_down.lock().unwrap() = true;
    let a = t.adapter().await;
    assert_eq!(t.control.patch_count(), 0, "nothing written");
    // A submission (an InputRequired answer skips readiness) provisions no
    // peer while the start is deferred: no config write.
    let err = a
        .submit(submission(&other_peer(), "ctx-deferred", "hello"))
        .await
        .unwrap_err();
    assert!(is_unreachable(&err), "{err:?}");
    assert_eq!(t.control.patch_count(), 0, "no peer written while deferred");
    for _ in 0..2 {
        match a.readiness().await {
            Readiness::Unavailable(why) => {
                assert!(why.contains("unreachable"), "{why}");
                assert!(!why.starts_with(LOCKDOWN_PREFIX), "{why}");
            }
            r => panic!("{r:?}"),
        }
    }
    assert_eq!(t.control.patch_count(), 0, "nothing written");
    // The gateway answers but names no version: still deferred.
    *t.control.gateway_down.lock().unwrap() = false;
    for v in [None, Some(" ".to_owned())] {
        *t.control.gateway_version.lock().unwrap() = v;
        match a.readiness().await {
            Readiness::Unavailable(why) => {
                assert!(why.contains("reports no version"), "{why}");
                assert!(!why.starts_with(LOCKDOWN_PREFIX), "{why}");
            }
            r => panic!("{r:?}"),
        }
        assert_eq!(t.control.patch_count(), 0, "nothing written");
    }
    *t.control.gateway_version.lock().unwrap() = Some("2026.11.5".into());
    let r = a.readiness().await;
    assert!(matches!(r, Readiness::Ready { .. }), "{r:?}");
    assert!(
        t.control.patch_count() > 0,
        "written once the gateway answered"
    );
    assert!(t.config()["agents"]["entries"].get(AGENT).is_some());
    assert!(t.config()["agents"]["defaults"].get("heartbeat").is_none());
    drop(a);
    // The same slow start with an old gateway behind the upgraded CLI: the
    // write waits, then the 2026.11.3 rules refuse what 2026.11.5 writes.
    let t = setup_unreviewed(unpinned.clone()).await;
    *t.control.version.lock().unwrap() = "2026.11.5".into();
    *t.control.gateway_down.lock().unwrap() = true;
    let a = t.adapter().await;
    *t.control.gateway_down.lock().unwrap() = false;
    *t.control.gateway_version.lock().unwrap() = Some("2026.11.3".into());
    match a.readiness().await {
        Readiness::Unavailable(why) => {
            assert!(
                why.starts_with(LOCKDOWN_PREFIX) && why.contains("no agent is named"),
                "{why}"
            );
        }
        r => panic!("{r:?}"),
    }
    drop(a);
    let t = setup_unreviewed(unpinned.clone()).await;
    *t.control.version.lock().unwrap() = "2026.11.5".into();

    // An old gateway still running under an upgraded CLI: 2026.11.3 rules.
    *t.control.gateway_version.lock().unwrap() = Some("2026.11.3".into());
    let err = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no agent is named"), "{err}");
    // A pre-release gateway counts as unknown too.
    *t.control.gateway_version.lock().unwrap() = Some("2026.11.5-beta.1".into());
    assert!(
        OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
            .await
            .is_err()
    );

    // Both on 2026.11.5: the unpinned config is accepted, no warning.
    let t = setup_unreviewed(unpinned).await;
    *t.control.version.lock().unwrap() = "2026.11.5".into();
    *t.control.gateway_version.lock().unwrap() = Some("2026.11.5".into());
    let a = t.adapter().await;
    let r = a.readiness().await;
    assert!(matches!(r, Readiness::Ready { .. }), "{r:?}");
    assert_eq!(a.heartbeat_warning(), None);
    // The CLI downgraded in place: the next live check reads it again and
    // applies the 2026.11.3 rules.
    *t.control.version.lock().unwrap() = "2026.11.3".into();
    match a.readiness().await {
        Readiness::Unavailable(why) => assert!(why.contains("no agent is named"), "{why}"),
        r => panic!("{r:?}"),
    }

    // A 2026.11.3-style pin under 2026.11.5: refused (its schema refuses it).
    let t = setup_unreviewed(json!({})).await;
    *t.control.version.lock().unwrap() = "2026.11.5".into();
    *t.control.gateway_version.lock().unwrap() = Some("2026.11.5".into());
    let err = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("agents.defaults.heartbeat"),
        "{err}"
    );
}

/// A deferred start (2026.11.5 CLI, gateway not answering yet): a
/// pre-release gateway selects the 2026.11.3 rules, and revoked peers
/// never reach the config, also across a restart (`retain_peers`).
#[tokio::test]
async fn deferred_start_versions_and_revoked_peers() {
    let unpinned = json!({"agents": {"defaults": {"heartbeat": null}}});
    // A pre-release gateway is a known version: the 2026.11.3 rules, which
    // refuse what the 2026.11.5 CLI writes (no pin), instead of waiting.
    let t = setup_unreviewed(unpinned.clone()).await;
    *t.control.version.lock().unwrap() = "2026.11.5".into();
    *t.control.gateway_down.lock().unwrap() = true;
    let a = t.adapter().await;
    *t.control.gateway_down.lock().unwrap() = false;
    *t.control.gateway_version.lock().unwrap() = Some("2026.11.6-rc.1".into());
    match a.readiness().await {
        Readiness::Unavailable(why) => {
            assert!(
                why.starts_with(LOCKDOWN_PREFIX) && why.contains("no agent is named"),
                "{why}"
            );
        }
        r => panic!("{r:?}"),
    }
    drop(a);
    // A revoke during the deferral is kept: the deferred write leaves the
    // peer out, and a new grant mints a new token.
    let t = setup_unreviewed(unpinned.clone()).await;
    *t.control.version.lock().unwrap() = "2026.11.5".into();
    *t.control.gateway_version.lock().unwrap() = Some("2026.11.5".into());
    let a = t.adapter().await;
    let (name, old_token) = a.provision_peer(&other_peer()).await.unwrap();
    drop(a);
    assert_eq!(
        t.config()["channels"]["a2a"]["peers"][&name]["token"],
        json!(old_token)
    );
    *t.control.gateway_down.lock().unwrap() = true;
    let a = t.adapter().await;
    let patches = t.control.patch_count();
    a.drop_peer(&other_peer()).await.unwrap();
    assert_eq!(
        t.control.patch_count(),
        patches,
        "nothing written while deferred"
    );
    *t.control.gateway_down.lock().unwrap() = false;
    let r = a.readiness().await;
    assert!(matches!(r, Readiness::Ready { .. }), "{r:?}");
    let file = t.config();
    assert!(
        file["channels"]["a2a"]["peers"].get(&name).is_none(),
        "{}",
        file["channels"]
    );
    assert!(
        !file.to_string().contains(&old_token),
        "revoked token left in the config"
    );
    let (_, new_token) = a.provision_peer(&other_peer()).await.unwrap();
    assert_ne!(new_token, old_token, "a re-grant mints a new token");
    drop(a);

    // A revoke during the deferral lost to a restart: the new start reads
    // the peer back from the file, and `retain_peers` (the daemon's live
    // grants, here none) drops it before the deferred write.
    *t.control.gateway_down.lock().unwrap() = true;
    let a = t.adapter().await;
    a.drop_peer(&other_peer()).await.unwrap();
    drop(a);
    let a = t.adapter().await;
    let patches = t.control.patch_count();
    a.retain_peers(&[]).await.unwrap();
    assert_eq!(
        t.control.patch_count(),
        patches,
        "nothing written while deferred"
    );
    *t.control.gateway_down.lock().unwrap() = false;
    let r = a.readiness().await;
    assert!(matches!(r, Readiness::Ready { .. }), "{r:?}");
    let file = t.config();
    assert!(
        file["channels"]["a2a"]["peers"].get(&name).is_none(),
        "{}",
        file["channels"]
    );
    assert!(
        !file.to_string().contains(&new_token),
        "revoked token left in the config"
    );
    drop(a);

    // The same on a start that is not deferred (2026.11.3): written at once;
    // a peer with a live grant keeps its token.
    let t = setup_unreviewed(json!({})).await;
    let a = t.adapter().await;
    let (gone, gone_token) = a.provision_peer(&other_peer()).await.unwrap();
    let kept_peer: DeviceId = "CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCA"
        .parse()
        .unwrap();
    let (kept, kept_token) = a.provision_peer(&kept_peer).await.unwrap();
    drop(a);
    let a = t.adapter().await;
    a.retain_peers(std::slice::from_ref(&kept_peer))
        .await
        .unwrap();
    let peers = &t.config()["channels"]["a2a"]["peers"];
    assert!(peers.get(&gone).is_none(), "{peers}");
    assert!(!t.config().to_string().contains(&gone_token));
    assert_eq!(peers[&kept]["token"], json!(kept_token));
    let r = a.readiness().await;
    assert!(matches!(r, Readiness::Ready { .. }), "{r:?}");
}

/// #927: OpenClaw 2026.11.13 and later (a follow-up turn replaces the real
/// answer) is refused even with B's opt-in, at start (CLI or gateway), at a
/// live check and in the Agent Card; 2026.11.12 stays served with it.
#[tokio::test]
async fn first_refused_versions_are_refused_even_with_the_opt_in() {
    let refused = [
        "2026.11.13",
        "2026.11.14",
        "2026.12.0",
        "2027.1.0",
        "2026.11.13-beta.1",
        "2026.11.13+local",
        "2026.12.0-rc.1",
        "v2026.11.13",
    ];
    for opted in [false, true] {
        for v in refused {
            let setup = |opted| async move {
                if opted {
                    setup_unreviewed(json!({})).await
                } else {
                    setup(json!({})).await
                }
            };
            for gateway in [false, true] {
                // A `v` prefix on the CLI's own version is refused earlier
                // still ("older than 2026.8.1": unreadable); skip that leg.
                if !gateway && v.starts_with('v') {
                    continue;
                }
                let t = setup(opted).await;
                if gateway {
                    *t.control.gateway_version.lock().unwrap() = Some(v.to_owned());
                } else {
                    *t.control.version.lock().unwrap() = v.to_owned();
                }
                let e = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
                    .await
                    .unwrap_err()
                    .to_string();
                assert!(
                    e.starts_with(&format!(
                        "openclaw_version_refused (version={v}, first_refused=2026.11.13)"
                    )),
                    "{v} opted={opted} gateway={gateway}: {e}"
                );
                assert!(
                    e.contains("refused until it is reviewed")
                        && e.contains("#927")
                        && e.contains("does not override"),
                    "{e}"
                );
                assert_eq!(t.control.patch_count(), 0, "nothing written: {v}");
            }
        }
    }
    // Upgraded in place while serving, with the opt-in: refused at the next
    // live check.
    let t = setup_unreviewed(json!({})).await;
    *t.control.version.lock().unwrap() = "2026.11.12".into();
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    *t.control.version.lock().unwrap() = "2026.11.13".into();
    match a.readiness().await {
        Readiness::Unavailable(why) => {
            assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
            assert!(why.contains("openclaw_version_refused"), "{why}");
        }
        r => panic!("{r:?}"),
    }
    // 2026.11.12 with the opt-in is still served.
    *t.control.version.lock().unwrap() = "2026.11.12".into();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    // The contract-only bypass serves it (the `latest` leg), and is off by
    // default.
    assert!(
        !OpenClawConfig::new("u", "a", "c".into(), "r".into(), "j".into())
            .contract_serve_refused_version
    );
    let t = setup_unreviewed(json!({})).await;
    *t.control.version.lock().unwrap() = "2026.11.13".into();
    let mut cfg = t.cfg.clone();
    cfg.contract_serve_refused_version = true;
    let a = OpenClawAdapter::start(cfg, t.control.clone())
        .await
        .unwrap();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

/// #927 on the paths the first test leaves out, with the opt-in on: the
/// Agent Card's version, the gateway's `status` at a live check, and a
/// deferred start whose gateway names the version later (nothing written).
#[tokio::test]
async fn refused_versions_are_refused_on_every_path_with_the_opt_in() {
    // The gateway's `status` at a live check, behind a reviewed CLI.
    let t = setup_unreviewed(json!({})).await;
    *t.control.version.lock().unwrap() = "2026.11.12".into();
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    *t.control.gateway_version.lock().unwrap() = Some("2026.11.13".into());
    match a.readiness().await {
        Readiness::Unavailable(why) => {
            assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
            assert!(why.contains("openclaw_version_refused"), "{why}");
        }
        r => panic!("{r:?}"),
    }
    *t.control.gateway_version.lock().unwrap() = Some("2026.11.12".into());
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    drop(a);

    // The Agent Card (the live check not due yet).
    let t = setup_unreviewed(json!({})).await;
    *t.control.version.lock().unwrap() = "2026.11.12".into();
    let mut cfg = t.cfg.clone();
    cfg.live_check_interval = Duration::from_secs(3600);
    let a = OpenClawAdapter::start(cfg, t.control.clone())
        .await
        .unwrap();
    a.provision_peer(&other_peer()).await.unwrap();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    t.oc.state.lock().unwrap().version = "2026.11.14".into();
    match a.readiness().await {
        Readiness::Unavailable(why) => {
            assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
            assert!(why.contains("openclaw_version_refused"), "{why}");
        }
        r => panic!("{r:?}"),
    }
    drop(a);

    // A deferred start: the gateway names a refused version later.
    for v in ["2026.11.13", "2027.1.0", "2026.11.13-beta.1"] {
        let t = setup_unreviewed(json!({"agents": {"defaults": {"heartbeat": null}}})).await;
        *t.control.version.lock().unwrap() = "2026.11.12".into();
        *t.control.gateway_down.lock().unwrap() = true;
        let a = t.adapter().await;
        let patches = t.control.patch_count();
        *t.control.gateway_down.lock().unwrap() = false;
        *t.control.gateway_version.lock().unwrap() = Some(v.to_owned());
        match a.readiness().await {
            Readiness::Unavailable(why) => {
                assert!(why.starts_with(LOCKDOWN_PREFIX), "{v}: {why}");
                assert!(why.contains("openclaw_version_refused"), "{v}: {why}");
            }
            r => panic!("{v}: {r:?}"),
        }
        assert_eq!(t.control.patch_count(), patches, "nothing written: {v}");
    }
}

/// G927-01: a version without three ASCII-numeric parts is refused as
/// unreadable even with the opt-in (the CLI's own line is checked earlier).
#[tokio::test]
async fn malformed_gateway_versions_are_refused_even_with_the_opt_in() {
    for v in [
        "2026.11",
        "2026",
        "2026.11.x",
        "garbage",
        "2026.11.\u{ff13}",
    ] {
        let t = setup_unreviewed(json!({})).await;
        *t.control.gateway_version.lock().unwrap() = Some(v.to_owned());
        let e = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
            .await
            .unwrap_err()
            .to_string();
        assert!(e.starts_with("openclaw_version_unknown"), "{v}: {e}");
        assert_eq!(t.control.patch_count(), 0, "nothing written: {v}");
    }
}

/// Only releases up to the reviewed one are served: a newer release or a
/// pre-release is refused at start, at a live check (an upgrade in place),
/// and in the gateway's Agent Card, with its code and parameters, unless B
/// opted in; then it is served.
#[tokio::test]
async fn unreviewed_versions_are_refused_unless_b_opts_in() {
    let (y, m, p) = batonly_connector::runtime::openclaw::MAX_REVIEWED_VERSION;
    let max = format!("{y}.{m}.{p}");
    let newer = format!("{y}.{m}.{}", p + 1);
    for v in [
        newer.clone(),
        format!("{max}-beta.1"),
        "2026.11.12".to_owned(),
    ] {
        let t = setup(json!({})).await;
        *t.control.version.lock().unwrap() = v.clone();
        let err = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
            .await
            .unwrap_err();
        let e = err.to_string();
        assert!(
            e.starts_with(&format!(
                "openclaw_version_unreviewed (version={v}, min={max}, max={max})"
            )),
            "{e}"
        );
        assert!(e.contains("allow_unreviewed_runtime_version = true"), "{e}");
        assert_eq!(t.control.patch_count(), 0, "nothing written: {v}");
        // A gateway already on it, behind a reviewed CLI: refused too.
        let t = setup(json!({})).await;
        *t.control.gateway_version.lock().unwrap() = Some(v.clone());
        assert!(
            OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
                .await
                .unwrap_err()
                .to_string()
                .starts_with("openclaw_version_unreviewed")
        );
    }
    // An older release the adapter works with, but nobody reviewed: only
    // with the opt-in.
    let t = setup(json!({})).await;
    *t.control.version.lock().unwrap() = "2026.10.2".into();
    let err = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .starts_with("openclaw_version_unreviewed (version=2026.10.2"),
        "{err}"
    );
    let t = setup_unreviewed(json!({})).await;
    *t.control.version.lock().unwrap() = "2026.10.2".into();
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    // A version that can't be read: refused, opt-in or not.
    *t.control.gateway_version.lock().unwrap() = Some("unknown".into());
    assert!(
        OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
            .await
            .unwrap_err()
            .to_string()
            .starts_with("openclaw_version_unknown")
    );

    // Upgraded in place while serving: the next live check refuses, as a
    // lockdown refusal (startup fails at once instead of waiting).
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    *t.control.version.lock().unwrap() = newer.clone();
    match a.readiness().await {
        Readiness::Unavailable(why) => {
            assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
            assert!(why.contains("openclaw_version_unreviewed"), "{why}");
        }
        r => panic!("{r:?}"),
    }
    let err = wait_runtime_ready(&a, Duration::from_secs(30))
        .await
        .unwrap_err();
    assert!(err.contains("refused"), "{err}");
    // The gateway restarted on it (its `status`).
    *t.control.version.lock().unwrap() = max.clone();
    *t.control.gateway_version.lock().unwrap() = Some(newer.clone());
    assert!(
        matches!(a.readiness().await, Readiness::Unavailable(w) if w.contains("openclaw_version_unreviewed"))
    );
    // The Agent Card names it (the live check not due yet).
    *t.control.gateway_version.lock().unwrap() = Some(max.clone());
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    let mut cfg = t.cfg.clone();
    cfg.live_check_interval = Duration::from_secs(3600);
    let a = OpenClawAdapter::start(cfg, t.control.clone())
        .await
        .unwrap();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    // The Agent Card exists once a peer does.
    a.provision_peer(&other_peer()).await.unwrap();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    t.oc.state.lock().unwrap().version = newer.clone();
    match a.readiness().await {
        Readiness::Unavailable(why) => {
            assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
            assert!(why.contains(&format!("version={newer}")), "{why}");
        }
        r => panic!("{r:?}"),
    }

    // B's opt-in: served, CLI and gateway on the newer release.
    let t = setup_unreviewed(json!({})).await;
    *t.control.version.lock().unwrap() = newer.clone();
    *t.control.gateway_version.lock().unwrap() = Some(newer.clone());
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(a.info().version, newer);
    // A release older than the A2A channel stays refused, opt-in or not.
    *t.control.version.lock().unwrap() = "2026.3.13".into();
    assert!(
        OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
            .await
            .unwrap_err()
            .to_string()
            .contains("older")
    );
}

/// Nothing is written (not the template, not a peer token) until the
/// gateway names its version; then its release is checked and the write
/// happens.
#[tokio::test]
async fn nothing_is_written_before_the_gateway_names_its_version() {
    let t = setup(json!({})).await;
    *t.control.gateway_version.lock().unwrap() = None;
    let a = t.adapter().await;
    assert_eq!(t.control.patch_count(), 0, "nothing written");
    assert!(a.provision_peer(&other_peer()).await.is_err());
    assert_eq!(t.control.patch_count(), 0, "no peer token written");
    match a.readiness().await {
        Readiness::Unavailable(why) => {
            assert!(why.contains("reports no version"), "{why}");
            assert!(!why.starts_with(LOCKDOWN_PREFIX), "{why}");
        }
        r => panic!("{r:?}"),
    }
    // A gateway on an unreviewed release: refused, still nothing written.
    *t.control.gateway_version.lock().unwrap() = Some("2026.11.4".into());
    match a.readiness().await {
        Readiness::Unavailable(why) => {
            assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
            assert!(why.contains("openclaw_version_unreviewed"), "{why}");
        }
        r => panic!("{r:?}"),
    }
    assert_eq!(t.control.patch_count(), 0, "nothing written");
    *t.control.gateway_version.lock().unwrap() = Some("2026.11.3".into());
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert!(
        t.control.patch_count() > 0,
        "written once the version was known"
    );
}

/// An automation that runs as the shared agent (or in its sessions), and an
/// enabled internal hook that does not come with OpenClaw, are lockdown
/// refusals with their codes and parameters.
#[tokio::test]
async fn automations_and_hook_packs_are_refused() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    let refused = |r: Readiness, code: &str| match r {
        Readiness::Unavailable(why) => {
            assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
            assert!(why.contains(code), "{why}");
        }
        r => panic!("{code}: {r:?}"),
    };
    for job in [
        json!({"id": "j1", "agentId": "SHARED"}),
        json!({"id": "j2", "sessionKey": "agent:shared:main"}),
        // The stored form of a session target, another agent's job.
        json!({"id": "j4", "agentId": "main",
               "sessionTarget": "session:agent:shared:a2a:default:direct:p:c"}),
        json!({"id": "j5", "agentId": "main", "owner": {"agentId": "shared"}}),
        json!({"id": "j6", "agentId": "main", "owner": {"sessionKey": "agent:shared:main"}}),
        json!({"id": "j7", "agentId": "main",
               "sourceConversation": {"sessionKey": "agent:shared:main"}}),
        json!({"id": "j8", "effectiveAgentId": "shared"}),
        // Another of Batonly's agents: a Mode 3 slot, a per-requester copy.
        json!({"id": "j10", "agentId": "rh-slot-0"}),
        json!({"id": "j11", "agentId": "main",
               "sessionTarget": "session:agent:rh-slot-1:a2a:default:direct:rh-slot-1:c"}),
        json!({"id": "j12", "agentId": "main", "owner": {"sessionKey": "agent:rh-req-ab:main"}}),
    ] {
        *t.control.cron_jobs.lock().unwrap() = vec![job];
        refused(
            a.readiness().await,
            "openclaw_cron_targets_shared_agent (agent=shared, jobs=",
        );
    }
    *t.control.cron_jobs.lock().unwrap() = vec![
        json!({"id": "j3", "agentId": "main"}),
        json!({"id": "j9", "agentId": "main", "sessionTarget": "session:agent:main:shared",
               "owner": {"agentId": "main", "sessionKey": "agent:main:main"}}),
    ];
    // Bundled hooks, and a disabled pack: fine.
    *t.control.hooks.lock().unwrap() = vec![
        json!({"name": "session-memory", "source": "openclaw-bundled", "enabledByConfig": true}),
        json!({"name": "off", "source": "openclaw-managed", "enabledByConfig": false}),
    ];
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    t.control.hooks.lock().unwrap().extend([
        json!({"name": "mine", "source": "openclaw-managed", "enabledByConfig": true}),
        json!({"name": "ws", "source": "openclaw-workspace", "enabledByConfig": true}),
    ]);
    refused(
        a.readiness().await,
        "openclaw_hook_packs_installed (hooks=mine,ws, source=managed,workspace)",
    );
    // Off the disk, but the gateway that loaded them still runs: one
    // restart is left, under its own code.
    t.control.hooks.lock().unwrap().truncate(2);
    for _ in 0..2 {
        match a.readiness().await {
            Readiness::Unavailable(why) => {
                assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
                assert!(why.contains("openclaw_restart_once_more: "), "{why}");
                assert!(!why.contains("openclaw_hook_packs_installed"), "{why}");
            }
            r => panic!("{r:?}"),
        }
    }
    *t.control.pid.lock().unwrap() += 1;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    // Every agent is asked (the hooks found depend on its workspace), and
    // one agent's pack is enough.
    t.control.hooks_agents.lock().unwrap().clear();
    t.control.agent_hooks.lock().unwrap().insert(
        "shared".into(),
        vec![json!({"name": "only-here", "source": "openclaw-workspace", "enabledByConfig": true})],
    );
    refused(
        a.readiness().await,
        "openclaw_hook_packs_installed (hooks=only-here, source=workspace)",
    );
    let asked = t.control.hooks_agents.lock().unwrap().clone();
    assert!(
        asked.contains(&"main".to_owned()) && asked.contains(&"shared".to_owned()),
        "{asked:?}"
    );
}

/// openclaw-NEW-1: a plugin that does not come with OpenClaw, enabled or
/// loaded, is refused under its own code; bundled plugins and a
/// third-party one that is plainly off pass; an answer without a list
/// fails closed. Gone again, it needs one gateway restart, as a hook pack.
#[tokio::test]
async fn third_party_plugins_are_refused() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    let plugin = |id: &str, origin: &str, enabled: bool, state: &str| json!({"id": id, "origin": origin, "enabled": enabled, "runtime": {"state": state}});
    *t.control.plugins.lock().unwrap() = vec![
        plugin("memory-core", "bundled", true, "active"),
        plugin("a2a", "bundled", true, "active"),
        plugin("old-logger", "global", false, "disabled"),
        plugin("unused", "global", false, "unloaded"),
    ];
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    for (p, want) in [
        // Enabled by default (no setting names it), not started yet.
        (
            plugin("tracer", "global", true, "unloaded"),
            "plugins=tracer, origin=global",
        ),
        // Loaded although its setting says off.
        (
            plugin("tracer", "global", false, "active"),
            "plugins=tracer, origin=global",
        ),
        (
            plugin("tracer", "workspace", false, "service-failed"),
            "plugins=tracer, origin=workspace",
        ),
        // A state or origin this release does not name.
        (
            plugin("tracer", "global", false, "starting"),
            "plugins=tracer",
        ),
        (
            json!({"id": "tracer", "enabled": false}),
            "plugins=tracer, origin=unknown",
        ),
    ] {
        t.control.plugins.lock().unwrap().push(p);
        hook_refused(
            a.readiness().await,
            &format!("openclaw_plugins_installed ({want}"),
            "openclaw_hook_packs_installed",
        );
        t.control.plugins.lock().unwrap().pop();
        // Gone: one gateway restart is left.
        hook_refused(a.readiness().await, ONCE_MORE, "openclaw_plugins_installed");
        *t.control.pid.lock().unwrap() += 1;
        assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    }
    // A plugin and a hook pack together: both named.
    t.control
        .plugins
        .lock()
        .unwrap()
        .push(plugin("tracer", "global", true, "active"));
    *t.control.hooks.lock().unwrap() = a_pack();
    match a.readiness().await {
        Readiness::Unavailable(why) => assert!(
            why.contains("openclaw_plugins_installed (plugins=tracer")
                && why.contains("openclaw_hook_packs_installed (hooks=mine"),
            "{why}"
        ),
        r => panic!("{r:?}"),
    }
}

/// The refusal's state on disk.
fn hook_record(t: &T) -> Option<Value> {
    let path = t.dir.path().join("openclaw-hook-refusal.json");
    path.exists()
        .then(|| serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap())
}

/// Whether `r` is the refusal with `code` (and not `other`).
fn hook_refused(r: Readiness, code: &str, other: &str) {
    match r {
        Readiness::Unavailable(why) => {
            assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
            assert!(why.contains(code) && !why.contains(other), "{why}");
        }
        r => panic!("{code}: {r:?}"),
    }
}

/// Why starting the adapter is refused.
async fn start_err(t: &T) -> String {
    OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .unwrap_err()
        .to_string()
}

const PACKS: &str = "openclaw_hook_packs_installed (hooks=mine, source=managed)";
const ONCE_MORE: &str = "openclaw_restart_once_more: ";

fn a_pack() -> Vec<Value> {
    vec![json!({"name": "mine", "source": "openclaw-managed", "enabledByConfig": true})]
}

/// Packs removed, then the gateway restarted: the refusal is lifted. Each
/// live check asks `status` once.
#[tokio::test]
async fn hook_packs_removed_then_gateway_restarted() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let before = *t.control.status_calls.lock().unwrap();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(
        *t.control.status_calls.lock().unwrap() - before,
        1,
        "one status answer per live check"
    );
    assert_eq!(hook_record(&t), None);
    *t.control.hooks.lock().unwrap() = a_pack();
    hook_refused(a.readiness().await, PACKS, ONCE_MORE);
    assert_eq!(
        hook_record(&t),
        Some(json!({"pid": 4242, "clean_seen": false, "outlived_restart": false}))
    );
    // Removed: seen gone, one restart left.
    t.control.hooks.lock().unwrap().clear();
    for _ in 0..2 {
        hook_refused(
            a.readiness().await,
            ONCE_MORE,
            "openclaw_hook_packs_installed",
        );
        assert_eq!(
            hook_record(&t),
            Some(json!({"pid": 4242, "clean_seen": true, "outlived_restart": false}))
        );
    }
    *t.control.pid.lock().unwrap() += 1;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(hook_record(&t), None);
    // The packs come back and go again: the same two steps.
    *t.control.hooks.lock().unwrap() = a_pack();
    hook_refused(a.readiness().await, PACKS, ONCE_MORE);
    t.control.hooks.lock().unwrap().clear();
    hook_refused(
        a.readiness().await,
        ONCE_MORE,
        "openclaw_hook_packs_installed",
    );
    *t.control.pid.lock().unwrap() += 1;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

/// The gateway restarted first (it loaded the packs again), then the
/// packs removed: the new pid does not lift the refusal. It takes one
/// more restart, after the packs were seen gone.
#[tokio::test]
async fn gateway_restarted_then_hook_packs_removed() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    *t.control.hooks.lock().unwrap() = a_pack();
    hook_refused(a.readiness().await, PACKS, ONCE_MORE);
    // No check between the restart and the removal.
    *t.control.pid.lock().unwrap() += 1;
    t.control.hooks.lock().unwrap().clear();
    for _ in 0..2 {
        hook_refused(
            a.readiness().await,
            ONCE_MORE,
            "openclaw_hook_packs_installed",
        );
        assert_eq!(
            hook_record(&t),
            Some(json!({"pid": 4243, "clean_seen": true, "outlived_restart": false}))
        );
    }
    *t.control.pid.lock().unwrap() += 1;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(hook_record(&t), None);
    // The same with a check in between (the packs seen at the new pid).
    *t.control.hooks.lock().unwrap() = a_pack();
    hook_refused(a.readiness().await, PACKS, ONCE_MORE);
    *t.control.pid.lock().unwrap() += 1;
    hook_refused(a.readiness().await, PACKS, ONCE_MORE);
    t.control.hooks.lock().unwrap().clear();
    hook_refused(
        a.readiness().await,
        ONCE_MORE,
        "openclaw_hook_packs_installed",
    );
    *t.control.pid.lock().unwrap() += 1;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

/// A hook refusal is kept on disk: a connector restart does not forget
/// either step, in either order, and marks a refusal it finds standing
/// with the gateway at the same pid.
#[tokio::test]
async fn a_hook_refusal_outlives_a_connector_restart() {
    let t = setup(json!({})).await;
    let record = t.dir.path().join("openclaw-hook-refusal.json");
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    *t.control.hooks.lock().unwrap() = a_pack();
    hook_refused(a.readiness().await, PACKS, ONCE_MORE);
    drop(a);
    // The gateway restarts, then the packs are removed, all while the
    // connector is down: the next start does not take the new pid for the
    // restart it needs.
    *t.control.pid.lock().unwrap() += 1;
    t.control.hooks.lock().unwrap().clear();
    let err = start_err(&t).await;
    assert!(err.contains(ONCE_MORE), "{err}");
    assert_eq!(
        hook_record(&t),
        Some(json!({"pid": 4243, "clean_seen": true, "outlived_restart": false}))
    );
    // Started again, the gateway still the same: still refused, and
    // marked as standing across a connector restart at one pid.
    for _ in 0..2 {
        let err = start_err(&t).await;
        assert!(err.contains(ONCE_MORE), "{err}");
        assert_eq!(
            hook_record(&t),
            Some(json!({"pid": 4243, "clean_seen": true, "outlived_restart": true}))
        );
    }
    // The gateway restarted: served, and the record is gone.
    *t.control.pid.lock().unwrap() += 1;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(hook_record(&t), None);
    drop(a);
    // A record that can't be read stands too: the packs are seen gone at
    // this start, then one restart.
    std::fs::write(&record, "not json").unwrap();
    assert!(start_err(&t).await.contains(ONCE_MORE));
    assert_eq!(
        hook_record(&t),
        Some(json!({"pid": 4244, "clean_seen": true, "outlived_restart": false}))
    );
    *t.control.pid.lock().unwrap() += 1;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(hook_record(&t), None);
}

/// A gateway that names no pid is never taken as restarted: the refusal
/// stands until a pid is known and then changes.
#[tokio::test]
async fn a_hook_refusal_without_a_pid_waits_for_a_known_restart() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    let once_more = |r: Readiness| hook_refused(r, ONCE_MORE, "openclaw_hook_packs_installed");
    let pid = || hook_record(&t).unwrap()["pid"].clone();
    *t.control.no_pid.lock().unwrap() = true;
    *t.control.hooks.lock().unwrap() = a_pack();
    hook_refused(a.readiness().await, PACKS, ONCE_MORE);
    assert_eq!(pid(), json!(null));
    // Removed, the pid still unknown, also with another pid behind it.
    t.control.hooks.lock().unwrap().clear();
    once_more(a.readiness().await);
    *t.control.pid.lock().unwrap() += 1;
    once_more(a.readiness().await);
    assert_eq!(pid(), json!(null));
    // The first pid known stands for the gateway that may have loaded
    // the packs.
    *t.control.no_pid.lock().unwrap() = false;
    once_more(a.readiness().await);
    assert_eq!(pid(), json!(4243));
    once_more(a.readiness().await);
    // Known then, unknown now: not restarted.
    *t.control.no_pid.lock().unwrap() = true;
    *t.control.pid.lock().unwrap() += 1;
    once_more(a.readiness().await);
    *t.control.no_pid.lock().unwrap() = false;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(hook_record(&t), None);
}

/// The live check applies the lockdown's agent-to-agent rule to the list
/// the gateway runs, and refuses a gateway that names no version unless B
/// opted in.
#[tokio::test]
async fn the_live_list_and_an_unnamed_gateway_version_are_checked() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    for bad in [
        json!(["main", "r*"]),
        json!(["main", "shared"]),
        json!(["main", 7]),
    ] {
        let mut live = t.config();
        live["tools"]["agentToAgent"]["allow"] = bad.clone();
        *t.control.stale_live.lock().unwrap() = Some(live);
        match a.readiness().await {
            Readiness::Unavailable(why) => {
                assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
                assert!(
                    why.contains("the gateway runs tools.agentToAgent.allow"),
                    "{bad}: {why}"
                );
            }
            r => panic!("{bad}: {r:?}"),
        }
    }
    *t.control.stale_live.lock().unwrap() = None;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    // The gateway stops naming its version.
    *t.control.gateway_version.lock().unwrap() = None;
    match a.readiness().await {
        Readiness::Unavailable(why) => {
            assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
            assert!(
                why.contains("openclaw_version_unreviewed (version=unknown,")
                    && why.contains("allow_unreviewed_runtime_version = true"),
                "{why}"
            );
        }
        r => panic!("{r:?}"),
    }
    *t.control.gateway_version.lock().unwrap() = Some("2026.11.3".into());
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    drop(a);
    // With the opt-in it is served (and warned about).
    let t = setup_unreviewed(json!({})).await;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    *t.control.gateway_version.lock().unwrap() = None;
    let r = a.readiness().await;
    assert!(matches!(r, Readiness::Ready { .. }), "{r:?}");
}

/// The connector writes `tools.agentToAgent.allow`: B's own agents, never
/// the shared one, re-derived at every start (an agent B added is kept
/// connected), and required by the read-back and the live check.
#[tokio::test]
async fn agent_to_agent_access_is_narrowed_to_b_s_agents() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(
        t.config()["tools"]["agentToAgent"]["allow"],
        json!(["main"])
    );
    drop(a);
    // B adds an agent; the next start adds it to the list.
    let mut cfg = t.config();
    cfg["agents"]["entries"]["work"] =
        json!({"workspace": t.dir.path().join("ws-main").to_str().unwrap()});
    std::fs::write(
        &t.cfg.config_path,
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(
        t.config()["tools"]["agentToAgent"]["allow"],
        json!(["main", "work"])
    );
    // The list removed: refused until the connector writes it again.
    let mut cfg = t.config();
    cfg["tools"].as_object_mut().unwrap().remove("agentToAgent");
    std::fs::write(
        &t.cfg.config_path,
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
    match a.readiness().await {
        Readiness::Unavailable(why) => {
            assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
            assert!(
                why.contains("openclaw_sessions_visible_to_other_agents"),
                "{why}"
            );
        }
        r => panic!("{r:?}"),
    }
    drop(a);
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(
        t.config()["tools"]["agentToAgent"]["allow"],
        json!(["main", "work"])
    );
}

/// A list B wrote stays B's (only what admits Batonly's agents is taken
/// out), across starts and peer writes; an agent deleted from the
/// connector's own list leaves it the connector's; a list OpenClaw lost on
/// the write is written again.
#[tokio::test]
async fn b_s_own_agent_to_agent_list_stays_b_s() {
    let t = setup(json!({"tools": {"agentToAgent": {"allow": ["main", "shared", "rh-*"]}}})).await;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(
        t.config()["tools"]["agentToAgent"]["allow"],
        json!(["main"])
    );
    // A peer write in between, then B adds an agent and the connector
    // starts again: B's list is kept, not widened.
    a.provision_peer(&other_peer()).await.unwrap();
    assert_eq!(
        t.config()["tools"]["agentToAgent"]["allow"],
        json!(["main"])
    );
    drop(a);
    let mut cfg = t.config();
    cfg["agents"]["entries"]["work"] =
        json!({"workspace": t.dir.path().join("ws-main").to_str().unwrap()});
    std::fs::write(
        &t.cfg.config_path,
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(
        t.config()["tools"]["agentToAgent"]["allow"],
        json!(["main"])
    );
    drop(a);

    // The connector's own list, with an agent deleted (OpenClaw prunes it
    // from the list): still the connector's.
    let t = setup(json!({})).await;
    let mut cfg = t.config();
    cfg["agents"]["entries"]["work"] =
        json!({"workspace": t.dir.path().join("ws-main").to_str().unwrap()});
    std::fs::write(
        &t.cfg.config_path,
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(
        t.config()["tools"]["agentToAgent"]["allow"],
        json!(["main", "work"])
    );
    drop(a);
    let mut cfg = t.config();
    cfg["agents"]["entries"]
        .as_object_mut()
        .unwrap()
        .remove("work");
    cfg["tools"]["agentToAgent"]["allow"] = json!(["main"]);
    cfg["agents"]["entries"]["new"] =
        json!({"workspace": t.dir.path().join("ws-main").to_str().unwrap()});
    std::fs::write(
        &t.cfg.config_path,
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(
        t.config()["tools"]["agentToAgent"]["allow"],
        json!(["main", "new"])
    );
    drop(a);

    // OpenClaw drops the list on the write: written again.
    let t = setup(json!({})).await;
    *t.control.drop_allow_once.lock().unwrap() = true;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(
        t.config()["tools"]["agentToAgent"]["allow"],
        json!(["main"])
    );
}

#[tokio::test]
async fn old_versions_and_foreign_peers_are_refused() {
    let t = setup(json!({})).await;
    *t.control.version.lock().unwrap() = "2026.3.13".into();
    let err = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("older"), "{err}");

    // B's own A2A peer would reach the shared agent: refuse, naming it,
    // rather than delete it.
    let t =
        setup(json!({"channels":{"a2a":{"enabled":true,"peers":{"hermes":{"token":"x"}}}}})).await;
    let err = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("hermes"), "{err}");
    assert_eq!(t.control.patch_count(), 0, "nothing was written");
    assert!(t.config()["channels"]["a2a"]["peers"]["hermes"].is_object());
}

#[tokio::test]
async fn submissions_for_another_agent_are_refused() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let mut sub = submission(&common::requester(), "c", "hi");
    sub.agent_id = "research".into();
    assert!(matches!(
        a.submit(sub).await,
        Err(AdapterError::Unsupported(_))
    ));
    // OpenClaw's own normalisation of the same ID is the same agent.
    let mut sub = submission(&common::requester(), "c", "hi");
    sub.agent_id = " Shared ".into();
    assert!(a.submit(sub).await.is_ok());
}

#[tokio::test]
async fn refused_submits_close_their_journal_entry() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    a.provision_peer(&peer).await.unwrap();
    // OpenClaw clearly refused (413): no turn, and the journal says so, so a
    // later follow_session cannot attach a task to some other turn.
    t.oc.lock().body_cap = 8 * 1024;
    let sub = submission(&peer, "ctx-413", &"b".repeat(20_000));
    let key = a.session_key(&sub).unwrap();
    assert_eq!(
        a.submit(sub).await.unwrap_err(),
        AdapterError::RequestTooLarge
    );
    t.oc.lock().body_cap = 1024 * 1024;
    // A turn in the same session from before (finished), then ask.
    let mut old = submission(&peer, "ctx-413", "earlier");
    old.message.message_id = "m-old".into();
    let h = a.submit(old).await.unwrap();
    assert_eq!(run_to_end(&a, &h, 5).await, RuntimeState::Completed);
    assert_eq!(
        a.follow_session(&key).await.unwrap(),
        SessionRecovery::Unknown,
        "every journaled turn ended: never guess the newest"
    );
}

#[tokio::test]
async fn followed_turn_waits_out_the_recovery_gap() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let sub = submission(&peer, "ctx-gap", "SLOW 99 long");
    let key = a.session_key(&sub).unwrap();
    a.submit(sub).await.unwrap();
    t.oc.restart(true);
    let SessionRecovery::Following(f) = a.follow_session(&key).await.unwrap() else {
        panic!()
    };
    // Another restart; this time recovery starts only after 2 more reads.
    // Meanwhile the turn looks ended: the adapter keeps it WORKING.
    t.oc.restart_delayed(2);
    assert_eq!(a.status(&f).await.unwrap().state, RuntimeState::Working);
    assert_eq!(a.status(&f).await.unwrap().state, RuntimeState::Working);
    assert_eq!(a.status(&f).await.unwrap().state, RuntimeState::Working);
    t.oc.finish_recovered(&key, "after the gap");
    let u = a.status(&f).await.unwrap();
    assert_eq!(u.state, RuntimeState::Completed);

    // A turn that stays ended fails, after the grace polls only.
    let sub = submission(&peer, "ctx-dead", "SLOW 99 dies");
    let key = a.session_key(&sub).unwrap();
    a.submit(sub).await.unwrap();
    t.oc.restart(true);
    let SessionRecovery::Following(f) = a.follow_session(&key).await.unwrap() else {
        panic!()
    };
    t.oc.restart(false);
    assert_eq!(a.status(&f).await.unwrap().state, RuntimeState::Working);
    assert_eq!(a.status(&f).await.unwrap().state, RuntimeState::Working);
    assert_eq!(
        a.status(&f).await.unwrap().state,
        RuntimeState::Failed(RuntimeFailure::Error)
    );
}

#[tokio::test]
async fn effective_tools_of_a_peer_session_must_be_none() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    // Once a session exists, readiness asks tools.effective for it.
    a.submit(submission(&common::requester(), "c", "hi"))
        .await
        .unwrap();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    *t.control.effective.lock().unwrap() = json!({"toolAccess": {"tools": [
        {"id": "transcripts", "status": "available"},
        {"id": "exec", "status": "excluded"}]}, "groups": []});
    match a.readiness().await {
        Readiness::Unavailable(why) => assert!(why.contains("transcripts"), "{why}"),
        r => panic!("{r:?}"),
    }
}

#[tokio::test]
async fn readiness_accepts_the_peer_set_being_written() {
    let t = setup(json!({})).await;
    let a = Arc::new(t.adapter().await);
    let (held, release) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    *t.control.patch_hold.lock().unwrap() = Some((held.clone(), release.clone()));
    let a2 = a.clone();
    let add = tokio::spawn(async move { a2.provision_peer(&other_peer()).await });
    // The file and the gateway already show the new peer; the write is
    // held and has not returned (no fixed sleep: a loaded machine could
    // check before the write began or after it ended, and pass either way).
    tokio::time::timeout(Duration::from_secs(60), held.notified())
        .await
        .expect("the peer write never reached the gateway");
    assert!(!add.is_finished(), "the write is still in flight");
    let during = a.readiness().await;
    release.notify_one();
    assert!(
        matches!(during, Readiness::Ready { .. }),
        "the pending peer set is accepted: {during:?}"
    );
    add.await.unwrap().unwrap();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

#[tokio::test]
async fn followed_turn_is_given_up_after_the_deadline() {
    let mut t = setup(json!({})).await;
    t.cfg.follow_deadline = Duration::ZERO;
    let a = t.adapter().await;
    let sub = submission(&common::requester(), "ctx-long", "SLOW 99 forever");
    let key = a.session_key(&sub).unwrap();
    a.submit(sub).await.unwrap();
    t.oc.restart(true);
    let SessionRecovery::Following(f) = a.follow_session(&key).await.unwrap() else {
        panic!()
    };
    // Still WORKING in OpenClaw, but past the deadline: given up, and the
    // core's follow_session then cannot rule a run out (interrupted, may
    // continue).
    assert_eq!(a.status(&f).await.unwrap_err(), AdapterError::NotFound);
    assert_eq!(
        a.follow_session(&key).await.unwrap(),
        SessionRecovery::Unknown
    );
}

#[tokio::test]
async fn a_reply_already_there_beats_the_follow_deadline() {
    let mut t = setup(json!({})).await;
    t.cfg.follow_deadline = Duration::ZERO;
    let a = t.adapter().await;
    let sub = submission(&common::requester(), "ctx-late", "SLOW 99 slow but done");
    let key = a.session_key(&sub).unwrap();
    a.submit(sub).await.unwrap();
    t.oc.restart(true);
    let SessionRecovery::Following(f) = a.follow_session(&key).await.unwrap() else {
        panic!()
    };
    // The re-run finished before this poll, long after the deadline: the
    // reply is delivered, not given up.
    t.oc.finish_recovered(&key, "late but complete");
    let u = a.status(&f).await.unwrap();
    assert_eq!(u.state, RuntimeState::Completed);
    assert_eq!(
        u.artifacts[0].parts[0].text.as_deref(),
        Some("late but complete")
    );
}

#[tokio::test]
async fn an_unknown_session_does_not_lock_readiness_out() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let old = submission(&peer, "ctx-old", "first");
    let old_key = a.session_key(&old).unwrap();
    a.submit(old).await.unwrap();
    let new = submission(&peer, "ctx-new", "second");
    let new_key = a.session_key(&new).unwrap();
    a.submit(new).await.unwrap();
    // OpenClaw does not know the newest session: the next one is used.
    t.control
        .unknown_effective
        .lock()
        .unwrap()
        .insert(new_key.clone());
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    // Not even one it knows: skipped, never Unavailable.
    t.control.unknown_effective.lock().unwrap().insert(old_key);
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    // A message OpenClaw never accepted (no task) gives no session to ask.
    t.oc.lock().down = true;
    let lost = submission(&peer, "ctx-lost", "third");
    assert!(a.submit(lost).await.is_err());
    t.oc.lock().down = false;
    t.control.unknown_effective.lock().unwrap().clear();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

#[tokio::test]
async fn an_unexpected_effective_shape_fails_closed() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    a.submit(submission(&common::requester(), "c", "hi"))
        .await
        .unwrap();
    // Ready first, so the failures below come from the effective check.
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    // A tool entry without a status.
    *t.control.effective.lock().unwrap() = json!({"toolAccess": {"tools": [{"id": "x"}]}});
    assert!(matches!(a.readiness().await, Readiness::Unavailable(_)));
    // A known session whose answer has no toolAccess.tools at all: not
    // treated as an unknown session and skipped.
    for shape in [json!({}), json!({"toolAccess": {}}), json!({"tools": []})] {
        *t.control.effective.lock().unwrap() = shape;
        assert!(matches!(a.readiness().await, Readiness::Unavailable(_)));
    }
}

/// A change to the live config and the field the refusal must name.
type Case<'a> = (Box<dyn Fn(&mut Value) + 'a>, &'a str);

fn mode2_endpoint() -> batonly_connector::mode2::ProxyEndpoint {
    batonly_connector::mode2::ProxyEndpoint {
        port: 18_791,
        profile_token: batonly_proxy::Secret::new("btyp_profile-token-adapter"),
        model: "openai/gpt-4o-mini".into(),
        probe_secret: batonly_proxy::Secret::generate_probe(),
    }
}

async fn mode2_setup() -> T {
    let mut t = setup(json!({})).await;
    t.cfg.mode2 = Some(mode2_endpoint());
    t
}

fn unavailable(r: Readiness) -> String {
    match r {
        Readiness::Unavailable(why) => why,
        r => panic!("{r:?}"),
    }
}

/// Mode 2: the gateway's live config, with the provider's key redacted, is
/// accepted; a live provider or entry other than the template is refused,
/// naming the field that differs.
#[tokio::test]
async fn mode2_live_config_is_checked_with_the_key_redacted() {
    let t = mode2_setup().await;
    let a = t.adapter().await;
    let file = t.config();
    assert_eq!(
        file["models"]["providers"]["batonly-mode2"]["apiKey"],
        "btyp_profile-token-adapter"
    );
    // The fake redacts apiKey in config.get, like OpenClaw.
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));

    let pv = "/models/providers/batonly-mode2";
    let cases: Vec<Case> = vec![
        (
            Box::new(|c| c.pointer_mut(pv).unwrap()["baseUrl"] = json!("http://127.0.0.1:9/v1")),
            "differs: baseUrl",
        ),
        (
            Box::new(|c| c.pointer_mut(pv).unwrap()["headers"] = json!({"x-extra": "1"})),
            "differs: headers",
        ),
        (
            Box::new(|c| {
                c["models"]["providers"]
                    .as_object_mut()
                    .unwrap()
                    .remove("batonly-mode2");
            }),
            "(missing)",
        ),
        // OpenClaw normalising the entry (dropping the empty fallbacks).
        (
            Box::new(|c| {
                c["agents"]["entries"]["shared"]["model"] =
                    json!({"primary": "batonly-mode2/openai/gpt-4o-mini"});
            }),
            "differs: model.fallbacks",
        ),
    ];
    for (f, field) in cases {
        let mut live = file.clone();
        f(&mut live);
        *t.control.stale_live.lock().unwrap() = Some(live);
        let why = unavailable(a.readiness().await);
        assert!(why.contains(field), "{why}");
        assert!(!why.contains("btyp_"), "no token in messages: {why}");
    }
    *t.control.stale_live.lock().unwrap() = None;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

/// Mode 2: a shared-agent session switched to another model at runtime is
/// refused; the proxy's model, or a session reporting none, is accepted.
#[tokio::test]
async fn mode2_session_switched_off_the_proxy_is_refused() {
    let t = mode2_setup().await;
    let a = t.adapter().await;
    let peer = common::requester();
    a.provision_peer(&peer).await.unwrap();
    // Before any session, nothing to warn about.
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert!(!a.session_model_unverified());
    a.submit(submission(&peer, "c", "hi")).await.unwrap();
    // A session that reports no model: accepted, but warned about (once).
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert!(a.session_model_unverified());
    *t.control.session_model.lock().unwrap() =
        Some(("batonly-mode2".into(), "openai/gpt-4o-mini".into()));
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert!(
        !a.session_model_unverified(),
        "a session reported its model"
    );
    *t.control.session_model.lock().unwrap() = Some(("fake".into(), "m".into()));
    let why = unavailable(a.readiness().await);
    assert!(why.contains("fake/m") && why.contains("switched"), "{why}");
    *t.control.session_model.lock().unwrap() =
        Some(("batonly-mode2".into(), "openai/gpt-4o".into()));
    assert!(matches!(a.readiness().await, Readiness::Unavailable(_)));
}

/// Mode 1 after Mode 2: the provider is removed and the entry has no model.
#[tokio::test]
async fn mode1_after_mode2_removes_the_proxy_provider() {
    let t = mode2_setup().await;
    drop(t.adapter().await);
    assert!(
        t.config()
            .pointer("/models/providers/batonly-mode2")
            .is_some()
    );
    let mut cfg = t.cfg.clone();
    cfg.mode2 = None;
    let a = OpenClawAdapter::start(cfg, t.control.clone())
        .await
        .unwrap();
    let c = t.config();
    assert!(c.pointer("/models/providers/batonly-mode2").is_none());
    assert!(c["agents"]["entries"]["shared"].get("model").is_none());
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

const STOPPED: CancelOutcome = CancelOutcome {
    runtime_stopped: true,
    runtime_may_continue: false,
};

#[tokio::test]
async fn cancel_aborts_the_running_turn_and_sees_it_stop() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let sub = submission(&peer, "ctx-stop", "SLOW 99 long task");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    assert_eq!(a.status(&h).await.unwrap().state, RuntimeState::Working);
    assert_eq!(a.cancel(&h).await.unwrap(), STOPPED);
    assert_eq!(*t.control.aborts.lock().unwrap(), vec![key.clone()]);
    assert!(!t.oc.lock().sessions[&key].active);
    // The journal closed the turn: a later restart does not follow it.
    t.oc.restart(true);
    assert_eq!(
        a.follow_session(&key).await.unwrap(),
        SessionRecovery::Unknown
    );
}

#[tokio::test]
async fn cancel_stops_a_turn_followed_after_a_restart() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let sub = submission(&peer, "ctx-rs", "SLOW 99 long task");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    assert_eq!(a.status(&h).await.unwrap().state, RuntimeState::Working);
    t.oc.restart(true);
    let SessionRecovery::Following(f) = a.follow_session(&key).await.unwrap() else {
        panic!("not followed");
    };
    assert_eq!(a.cancel(&f).await.unwrap(), STOPPED);
    assert_eq!(t.control.aborts.lock().unwrap().len(), 1);
    // The original handle (what the core's checkpoint holds) finds the
    // same turn through the journal, ended without a reply; OpenClaw no
    // longer knows its A2A task (the restart), so recovery could still
    // re-run it as far as the adapter can tell: not reported stopped, and
    // no abort sent while nothing runs.
    assert_eq!(a.cancel(&h).await.unwrap(), CancelOutcome::NOT_STOPPED);
    assert_eq!(t.control.aborts.lock().unwrap().len(), 1);
}

/// A turn cut off by a gateway restart looks ended before session recovery
/// re-runs it: a cancel then (the core's checkpoint still holds the
/// original A2A task) must not call it stopped without an abort.
#[tokio::test]
async fn cancel_after_a_gateway_restart_waits_for_recovery_and_aborts_it() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    let peer = common::requester();
    let sub = submission(&peer, "ctx-rd", "SLOW 99 long task");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    assert_eq!(a.status(&h).await.unwrap().state, RuntimeState::Working);
    // Recovery re-runs the turn after one more transcript read.
    t.oc.restart_delayed(1);
    assert_eq!(a.cancel(&h).await.unwrap(), STOPPED);
    assert_eq!(*t.control.aborts.lock().unwrap(), vec![key.clone()]);
    assert!(!t.oc.lock().sessions[&key].active);

    // Recovery never comes within the wait: not stopped.
    let h = a
        .submit(submission(&peer, "ctx-rn", "SLOW 99 b"))
        .await
        .unwrap();
    assert_eq!(a.status(&h).await.unwrap().state, RuntimeState::Working);
    t.oc.restart_delayed(10_000);
    assert_eq!(a.cancel(&h).await.unwrap(), CancelOutcome::NOT_STOPPED);
}

/// A turn that ended by itself in this gateway's life is stopped without
/// an abort; the re-abort only names the runs the first abort saw.
#[tokio::test]
async fn cancel_of_an_ended_turn_needs_no_abort_and_reaborts_by_run_id() {
    let mut t = setup(json!({})).await;
    // Long enough for one re-abort (every 3 s).
    t.cfg.stop_wait = Duration::from_secs(4);
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    let peer = common::requester();
    let sub = submission(&peer, "ctx-e", "SLOW 99 ended");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    // The run stops without a reply (failed, or aborted by B's own Stop).
    t.oc.lock().sessions.get_mut(&key).unwrap().active = false;
    assert_eq!(a.cancel(&h).await.unwrap(), STOPPED);
    assert!(t.control.aborts.lock().unwrap().is_empty());

    // The abort is ignored: re-aborts name the run the first one saw.
    *t.control.abort_ignored.lock().unwrap() = true;
    let sub = submission(&peer, "ctx-r", "SLOW 99 stubborn");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    let run = openclaw_fake::run_of(&t.oc.lock().sessions[&key]);
    assert_eq!(a.cancel(&h).await.unwrap(), CancelOutcome::NOT_STOPPED);
    let runs = t.control.abort_runs.lock().unwrap().clone();
    assert!(runs.len() >= 2, "{runs:?}");
    assert!(
        runs.iter().all(|r| r.as_deref() == Some(run.as_str())),
        "{runs:?}"
    );

    // Without `activeRunIds` the session is aborted once, never again.
    *t.control.hide_run_ids.lock().unwrap() = true;
    t.control.abort_runs.lock().unwrap().clear();
    let h = a
        .submit(submission(&peer, "ctx-h", "SLOW 99 hidden"))
        .await
        .unwrap();
    assert_eq!(a.cancel(&h).await.unwrap(), CancelOutcome::NOT_STOPPED);
    assert_eq!(*t.control.abort_runs.lock().unwrap(), vec![None]);
}

#[tokio::test]
async fn cancel_falls_back_when_openclaw_refuses_or_ignores_the_abort() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();

    // An OpenClaw without `sessions.abort`, or one that refuses it.
    *t.control.abort_error.lock().unwrap() = Some(AdapterError::Unavailable(
        "openclaw sessions.abort failed: INVALID_REQUEST".into(),
    ));
    let h = a
        .submit(submission(&peer, "ctx-a", "SLOW 99 a"))
        .await
        .unwrap();
    assert_eq!(a.cancel(&h).await.unwrap(), CancelOutcome::NOT_STOPPED);

    // OpenClaw says aborted, but the run goes on: never reported stopped.
    *t.control.abort_error.lock().unwrap() = None;
    *t.control.abort_ignored.lock().unwrap() = true;
    let h = a
        .submit(submission(&peer, "ctx-b", "SLOW 99 b"))
        .await
        .unwrap();
    assert_eq!(a.cancel(&h).await.unwrap(), CancelOutcome::NOT_STOPPED);

    // The gateway is down: the transcript cannot be read.
    *t.control.abort_ignored.lock().unwrap() = false;
    let h = a
        .submit(submission(&peer, "ctx-c", "SLOW 99 c"))
        .await
        .unwrap();
    t.oc.lock().down = true;
    assert_eq!(a.cancel(&h).await.unwrap(), CancelOutcome::NOT_STOPPED);
    t.oc.lock().down = false;

    // A handle the journal does not know, and one without a session key.
    let unknown = RuntimeHandle {
        task_id: "00000000-0000-4000-8000-999999999999".into(),
        ..h.clone()
    };
    assert_eq!(
        a.cancel(&unknown).await.unwrap(),
        CancelOutcome::NOT_STOPPED
    );
    let keyless = RuntimeHandle {
        session_key: None,
        ..h.clone()
    };
    assert_eq!(
        a.cancel(&keyless).await.unwrap(),
        CancelOutcome::NOT_STOPPED
    );
    // Back up: the turn is stopped.
    assert_eq!(a.cancel(&h).await.unwrap(), STOPPED);
}

fn big_text(rows: usize, marker_row: Option<usize>) -> String {
    let mut text = String::new();
    for i in 0..rows {
        if Some(i) == marker_row {
            text.push_str("FAIL-TURN\n");
        }
        let _ = writeln!(text, "row {i:06}: quarterly numbers");
    }
    text
}

fn with_file(
    peer: &batonly_core::types::DeviceId,
    ctx: &str,
    text: &str,
    mode: Mode,
) -> RuntimeSubmission {
    let mut sub = submission(peer, ctx, "summarise the file");
    sub.mode = mode;
    sub.files.push(RuntimeFile {
        filename: Some("rows.csv".into()),
        media_type: Some("text/csv".into()),
        bytes: Arc::from(text.as_bytes()),
    });
    sub
}

/// In Mode 1, file turns are off unless B turns them on: a file over the
/// inline limit is refused with a reason before anything is sent, and the
/// card says so.
#[tokio::test]
async fn mode1_takes_files_inline_only_unless_b_opts_in() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    a.provision_peer(&peer).await.unwrap();
    let limits = a.file_limits().unwrap();
    assert_eq!(limits.max_file_bytes, MAX_INLINE_TEXT_BYTES as u64);
    assert_eq!(limits.turn_bytes, None);
    let before = t.oc.requests(&peer_name(&peer));
    let err = a
        .submit(with_file(
            &peer,
            "c-m1",
            &big_text(8000, None),
            Mode::BHosts,
        ))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, AdapterError::FileRefused(why) if why.contains("Mode 2")),
        "{err:?}"
    );
    assert_eq!(t.oc.requests(&peer_name(&peer)), before, "nothing sent");
}

/// The task ending while file turns are sent (cancel, a cap) stops the
/// submission before the next file turn; A's message is never sent.
#[tokio::test]
async fn file_turns_stop_when_the_task_ends() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let mut sub = with_file(&peer, "c-stop", &big_text(8000, None), Mode::APaysTokens);
    let oc = t.oc.clone();
    let first = "-files-1";
    // Live until the first file turn has reached OpenClaw.
    sub.still_live = LiveCheck::new(move || {
        !oc.lock()
            .tasks
            .values()
            .any(|t| t.message_id.ends_with(first))
    });
    assert_eq!(a.submit(sub).await.unwrap_err(), AdapterError::Stopped);
    let s = t.oc.lock();
    assert!(
        s.tasks.values().all(|t| t.message_id.contains("-files-")),
        "A's message was not sent"
    );
    assert!(
        s.tasks
            .values()
            .all(|t| !t.message_id.ends_with("-files-2")),
        "no file turn after the stop"
    );
}

/// A file turn OpenClaw fails ends the submission before A's message, as a
/// plain (resubmittable) error; sending the task again starts the file
/// turns afresh and reaches A's message.
#[tokio::test]
async fn a_failed_file_turn_fails_the_submit_and_a_resubmission_works() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let sub = with_file(
        &peer,
        "c-fail",
        &big_text(8000, Some(4000)),
        Mode::APaysTokens,
    );
    let err = a.submit(sub).await.unwrap_err();
    assert!(
        matches!(&err, AdapterError::Protocol(why) if why.contains("ended Failed")),
        "{err:?}"
    );
    assert!(
        t.oc.lock()
            .tasks
            .values()
            .all(|t| t.message_id.contains("-files-"))
    );
    // The resubmission (a new message ID; A fixed the file).
    let sub = with_file(&peer, "c-fail", &big_text(8000, None), Mode::APaysTokens);
    let h = a.submit(sub).await.unwrap();
    assert!(!t.oc.lock().tasks[&h.task_id].message_id.contains("-files-"));
}

/// A file turn sent but not answered in time may be running: the submit
/// ends `SubmitOutcomeUnknown` (the core ends the task interrupted with
/// `runtime_may_continue`), not a plain failure a resend would repeat.
#[tokio::test]
async fn a_file_turn_with_no_answer_is_an_unknown_outcome() {
    let mut t = setup(json!({})).await;
    // Room for the answered first file turn on a loaded CI machine (300 ms
    // flaked at load 60-100); the HANG-SEND turn is held for 30 s.
    t.cfg.request_timeout = Duration::from_secs(3);
    let a = t.adapter().await;
    let peer = common::requester();
    a.provision_peer(&peer).await.unwrap();
    let mut text = big_text(8000, None);
    // Past the first file turn: that one is answered, the next is not.
    text.push_str("HANG-SEND\n");
    let sub = with_file(&peer, "c-hang", &text, Mode::APaysTokens);
    let err = a.submit(sub).await.unwrap_err();
    assert!(
        matches!(&err, AdapterError::SubmitOutcomeUnknown(why) if why.starts_with("file part")),
        "{err:?}"
    );
    assert!(
        t.oc.lock()
            .tasks
            .values()
            .all(|t| t.message_id.contains("-files-")),
        "A's message was not sent"
    );
}

/// A task that ends while a file turn runs (cancel, revocation, a cap):
/// the adapter aborts that file turn through the same stop as a cancel
/// (#188 `stop_turn`, `sessions.abort`), sends nothing more, and a later
/// restart never follows the file turn as the task's reply.
#[tokio::test]
async fn ending_the_task_aborts_the_running_file_turn() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let text = format!("SLOW-TURN\n{}", big_text(8000, None));
    let mut sub = with_file(&peer, "c-abort", &text, Mode::APaysTokens);
    let key = a.session_key(&sub).unwrap();
    let oc = t.oc.clone();
    let first = "-files-1";
    // Live until the first file turn has been polled a few times.
    sub.still_live = LiveCheck::new(move || {
        !oc.lock()
            .tasks
            .values()
            .any(|t| t.message_id.ends_with(first) && t.polls >= 3)
    });
    assert_eq!(a.submit(sub).await.unwrap_err(), AdapterError::Stopped);
    assert_eq!(*t.control.aborts.lock().unwrap(), vec![key.clone()]);
    assert!(
        !t.oc.lock().sessions[&key].active,
        "the file turn was aborted"
    );
    assert!(
        t.oc.lock()
            .tasks
            .values()
            .all(|t| t.message_id.contains("-files-"))
    );
    t.oc.restart(true);
    assert_eq!(
        a.follow_session(&key).await.unwrap(),
        SessionRecovery::Unknown,
        "a file turn is never followed as the task's reply"
    );
}

/// A revocation ends the task and then drops the peer's token, so the poll
/// of a running file turn fails: the adapter still aborts that file turn
/// (through the operator CLI, not the token) and stops.
#[tokio::test]
async fn a_revocation_during_a_file_turn_aborts_it() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let text = format!("SLOW-TURN\n{}", big_text(8000, None));
    let mut sub = with_file(&peer, "c-revoke", &text, Mode::APaysTokens);
    let key = a.session_key(&sub).unwrap();
    let first = "-files-1";
    let live = Arc::new(AtomicBool::new(true));
    let flag = live.clone();
    sub.still_live = LiveCheck::new(move || flag.load(Ordering::SeqCst));
    let revoke = async {
        while !t
            .oc
            .lock()
            .tasks
            .values()
            .any(|x| x.message_id.ends_with(first) && x.polls >= 2)
        {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        // The core ends the task first, then the runtime drops the token.
        live.store(false, Ordering::SeqCst);
        a.drop_peer(&peer).await.unwrap();
    };
    let (res, ()) = tokio::join!(a.submit(sub), revoke);
    assert_eq!(res.unwrap_err(), AdapterError::Stopped);
    assert_eq!(*t.control.aborts.lock().unwrap(), vec![key.clone()]);
    assert!(
        !t.oc.lock().sessions[&key].active,
        "the file turn was aborted"
    );
}

/// A file turn whose poll fails while the task is still live (the token
/// went away first) is aborted too before the submit fails.
#[tokio::test]
async fn a_failed_poll_of_a_file_turn_aborts_it() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let text = format!("SLOW-TURN\n{}", big_text(8000, None));
    let sub = with_file(&peer, "c-poll", &text, Mode::APaysTokens);
    let key = a.session_key(&sub).unwrap();
    let first = "-files-1";
    let drop = async {
        while !t
            .oc
            .lock()
            .tasks
            .values()
            .any(|x| x.message_id.ends_with(first) && x.polls >= 2)
        {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        a.drop_peer(&peer).await.unwrap();
    };
    let (res, ()) = tokio::join!(a.submit(sub), drop);
    // Still live: a plain failure (the token is gone), not Stopped.
    let err = res.unwrap_err();
    assert!(
        matches!(
            err,
            AdapterError::Unavailable(_) | AdapterError::Protocol(_)
        ),
        "{err:?}"
    );
    assert_eq!(*t.control.aborts.lock().unwrap(), vec![key.clone()]);
    assert!(!t.oc.lock().sessions[&key].active);
}

/// Poll a task to a final state.
async fn final_update(
    a: &OpenClawAdapter,
    h: &RuntimeHandle,
) -> batonly_connector::runtime::RuntimeUpdate {
    for _ in 0..50 {
        let u = a.status(h).await.unwrap();
        if u.state.is_final() {
            return u;
        }
    }
    panic!("no final state");
}

/// A task's result reaches A only once its message is seen in the shared
/// agent's own session, under a `messageId` the adapter chose (not A's).
#[tokio::test]
async fn a_result_is_delivered_only_from_the_shared_agent_s_session() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let sub = submission(&common::requester(), "ctx-1", "hello");
    let a_id = sub.message.message_id.clone();
    let h = a.submit(sub).await.unwrap();
    let sent = t.oc.lock().tasks[&h.task_id].message_id.clone();
    assert!(sent.starts_with("bt-m-") && sent != a_id, "{sent}");
    let before = *t.control.history_reads.lock().unwrap();
    let u = final_update(&a, &h).await;
    assert_eq!(u.state, RuntimeState::Completed);
    assert_eq!(u.artifacts[0].parts[0].text.as_deref(), Some("ok: hello"));
    assert!(*t.control.history_reads.lock().unwrap() > before);
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));

    // A question for A is checked the same way.
    let h = a
        .submit(submission(&common::requester(), "ctx-2", "ASK which"))
        .await
        .unwrap();
    let before = *t.control.history_reads.lock().unwrap();
    assert_eq!(
        a.status(&h).await.unwrap().state,
        RuntimeState::InputRequired
    );
    assert!(*t.control.history_reads.lock().unwrap() > before);
}

/// A transcript read without an answer holds the result back (the poll
/// fails and is repeated); it is not a refusal.
#[tokio::test]
async fn an_unanswered_session_check_holds_the_result_back() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let h = a
        .submit(submission(&common::requester(), "ctx-1", "hello"))
        .await
        .unwrap();
    *t.control.history_error.lock().unwrap() = Some(
        batonly_connector::runtime::openclaw::unreachable("openclaw chat.history failed: UNKNOWN"),
    );
    let e = a.status(&h).await.unwrap_err();
    assert!(is_unreachable(&e), "{e:?}");
    *t.control.history_error.lock().unwrap() = None;
    assert_eq!(a.status(&h).await.unwrap().state, RuntimeState::Completed);
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

/// A message over `chat.history`'s per-message size is shown as a
/// placeholder (its idempotency key, no transport); the check still finds
/// it and the task completes.
#[tokio::test]
async fn an_oversized_message_is_found_by_its_idempotency_key() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    *t.control.oversize_over.lock().unwrap() = Some(128 * 1024);
    let text = "\u{1}".repeat(30 * 1024); // over the size once in JSON
    let h = a
        .submit(submission(&common::requester(), "ctx-big", &text))
        .await
        .unwrap();
    let u = final_update(&a, &h).await;
    assert_eq!(u.state, RuntimeState::Completed, "{u:?}");
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

/// Two tasks in one context (one session), one after the other as the
/// core sends them (#449), each pass the check and get their own result.
/// Sent while the first still runs, OpenClaw's `steer` folds the second
/// into the running turn and its task never ends: why the core holds it.
#[tokio::test]
async fn tasks_in_one_context_each_pass_and_a_concurrent_one_is_folded() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let h1 = a
        .submit(submission(&peer, "ctx-1", "SLOW 3 one"))
        .await
        .unwrap();
    let u1 = final_update(&a, &h1).await;
    assert_eq!(
        u1.artifacts[0].parts[0].text.as_deref(),
        Some("ok: SLOW 3 one")
    );
    let h2 = a
        .submit(submission(&peer, "ctx-1", "SLOW 3 two"))
        .await
        .unwrap();
    let u2 = final_update(&a, &h2).await;
    assert_eq!(
        u2.artifacts[0].parts[0].text.as_deref(),
        Some("ok: SLOW 3 two")
    );
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));

    // Both at once: the first ends, the second stays WORKING.
    let h3 = a
        .submit(submission(&peer, "ctx-2", "SLOW 3 three"))
        .await
        .unwrap();
    let h4 = a
        .submit(submission(&peer, "ctx-2", "SLOW 3 four"))
        .await
        .unwrap();
    let u3 = final_update(&a, &h3).await;
    assert_eq!(u3.state, RuntimeState::Completed);
    for _ in 0..5 {
        assert_eq!(a.status(&h4).await.unwrap().state, RuntimeState::Working);
    }
}

/// A turn OpenClaw ran outside the shared agent's session fails that task
/// without its result. A message carrying A's own `messageId` in the
/// session does not count. Serving goes on while the live config holds.
#[tokio::test]
async fn a_turn_run_outside_the_shared_agent_s_session_fails_only_that_task() {
    for own_session_exists in [false, true] {
        let t = setup(json!({})).await;
        let a = t.adapter().await;
        let peer = common::requester();
        t.oc.lock().routed_to = Some("main".into());
        let sub = submission(&peer, "ctx-1", "hello");
        if own_session_exists {
            // The shared agent's session holds a message under A's own ID.
            let key = session_key(AGENT, &peer_name(&peer), "ctx-1");
            t.oc.lock()
                .sessions
                .entry(key)
                .or_default()
                .messages
                .push(json!({"role":"user","content":"seeded","timestamp": i64::MAX / 2,
                    "__openclaw":{"transport":{"channel":"a2a","messageId": sub.message.message_id}}}));
        }
        let h = a.submit(sub).await.unwrap();
        let u = final_update(&a, &h).await;
        assert_eq!(
            u.state,
            RuntimeState::Failed(RuntimeFailure::Error),
            "{own_session_exists}"
        );
        assert!(u.artifacts.is_empty() && u.message.is_none());
        assert!(
            matches!(a.readiness().await, Readiness::Ready { .. }),
            "one task fails; the live config holds, so serving goes on"
        );
        // Routed back: the next task is served.
        t.oc.lock().routed_to = None;
        let h = a.submit(submission(&peer, "ctx-2", "again")).await.unwrap();
        assert_eq!(final_update(&a, &h).await.state, RuntimeState::Completed);
    }
}

/// A failed check makes the live check due at once (it is otherwise
/// spaced out): a live config that no longer holds is refused at the next
/// readiness check, as any live refusal is, and serving comes back once it
/// holds again. Nothing latches.
#[tokio::test]
async fn a_failed_check_makes_the_live_check_due_without_latching() {
    let mut t = setup(json!({})).await;
    t.cfg.live_check_interval = Duration::from_secs(3600);
    let a = t.adapter().await;
    let peer = common::requester();
    let h = a.submit(submission(&peer, "ctx-1", "hello")).await.unwrap();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    // The live config gains a binding the file check never saw; not due
    // yet, so readiness does not look.
    let mut live = t.config();
    live["bindings"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"agentId":"main","match":{"channel":"A2A"}}));
    *t.control.stale_live.lock().unwrap() = Some(live);
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    // The task's turn ran elsewhere.
    t.oc.lock().routed_to = Some("main".into());
    t.oc.lock()
        .sessions
        .remove(&session_key(AGENT, &peer_name(&peer), "ctx-1"));
    let u = final_update(&a, &h).await;
    assert_eq!(u.state, RuntimeState::Failed(RuntimeFailure::Error));
    let why = unavailable(a.readiness().await);
    assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
    assert!(why.contains("bindings"), "{why}");
    // The live config holds again: serving is back, no restart needed.
    *t.control.stale_live.lock().unwrap() = None;
    t.oc.lock().routed_to = None;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

/// OC-06: OpenClaw's generic `INVALID_REQUEST` skips the effective-tools
/// check only for a session `chat.history` confirms it does not know; for
/// a session it knows, it is a refusal.
#[tokio::test]
async fn an_invalid_request_skips_only_an_unknown_session() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let sub = submission(&common::requester(), "c", "hi");
    let key = a.session_key(&sub).unwrap();
    a.submit(sub).await.unwrap();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    *t.control.effective_error.lock().unwrap() = Some(AdapterError::Unavailable(
        "openclaw tools.effective failed: INVALID_REQUEST".into(),
    ));
    // The transcript call without an answer: unreachable, not a skip.
    *t.control.history_error.lock().unwrap() = Some(
        batonly_connector::runtime::openclaw::unreachable("openclaw chat.history failed: UNKNOWN"),
    );
    assert_unreachable(&a.readiness().await);
    *t.control.history_error.lock().unwrap() = None;
    let why = unavailable(a.readiness().await);
    assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
    assert!(why.contains("session it knows"), "{why}");
    // OpenClaw does not know the session (it was deleted): skipped.
    t.oc.lock().sessions.remove(&key);
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

/// OC-06: a running task's poll runs the live check when it is due; a
/// refusal stops the turn in the gateway and fails the task, also when no
/// new task starts. A passing check lifts it.
#[tokio::test]
async fn a_refused_live_check_stops_running_tasks() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let sub = submission(&common::requester(), "ctx-live", "SLOW 99 long task");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    assert_eq!(a.status(&h).await.unwrap().state, RuntimeState::Working);
    assert!(t.control.aborts.lock().unwrap().is_empty());
    let extra = json!({"id":"plugin:onepassword","source":"plugin","pluginId":"onepassword",
                       "tools":[{"id":"op_read","source":"plugin"}]});
    t.control.catalog.lock().unwrap()["groups"]
        .as_array_mut()
        .unwrap()
        .push(extra);
    assert_eq!(
        a.status(&h).await.unwrap().state,
        RuntimeState::Failed(RuntimeFailure::Refused {
            runtime_may_continue: false
        })
    );
    assert_eq!(*t.control.aborts.lock().unwrap(), vec![key.clone()]);
    assert!(!t.oc.lock().sessions[&key].active);
    // A refusal stands for the next poll, without another check; a turn
    // whose stop is not seen to work may still run, and says so.
    let sub = submission(&common::requester(), "ctx-live-2", "SLOW 99 second");
    *t.control.catalog.lock().unwrap() =
        serde_json::from_str(include_str!("fixtures/openclaw-tools-catalog.json")).unwrap();
    let h2 = a.submit(sub).await.unwrap();
    *t.control.abort_ignored.lock().unwrap() = true;
    assert_eq!(
        a.status(&h2).await.unwrap().state,
        RuntimeState::Failed(RuntimeFailure::Refused {
            runtime_may_continue: true
        })
    );
    *t.control.abort_ignored.lock().unwrap() = false;
    // A re-check that gets no answer leaves the refusal standing: still a
    // lockdown refusal, never a pass.
    t.oc.lock().down = true;
    let why = unavailable(a.readiness().await);
    assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
    assert!(why.contains("still refused"), "{why}");
    t.oc.lock().down = false;
    // The next readiness check passes and lifts it.
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    let sub = submission(&common::requester(), "ctx-live-3", "SLOW 99 third");
    let h3 = a.submit(sub).await.unwrap();
    assert_eq!(a.status(&h3).await.unwrap().state, RuntimeState::Working);
}

/// OC-07: a live config naming a `gateway.port` other than
/// `gateway_url`'s is refused at start and at readiness; one naming none is
/// not compared.
#[tokio::test]
async fn a_gateway_port_other_than_the_url_s_is_refused() {
    let t = setup(json!({"gateway": {"port": 1}})).await;
    let err = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("gateway.port (1)"), "{err}");

    let t = setup(json!({})).await;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    let mut live = t.config();
    live["gateway"]["port"] = json!(t.oc.port() + 1);
    *t.control.stale_live.lock().unwrap() = Some(live.clone());
    let why = unavailable(a.readiness().await);
    assert!(why.starts_with(LOCKDOWN_PREFIX), "{why}");
    assert!(why.contains("gateway_url's port"), "{why}");
    live["gateway"]["port"] = json!(format!("{}", t.oc.port()));
    *t.control.stale_live.lock().unwrap() = Some(live.clone());
    assert!(unavailable(a.readiness().await).starts_with(LOCKDOWN_PREFIX));
    live["gateway"].as_object_mut().unwrap().remove("port");
    *t.control.stale_live.lock().unwrap() = Some(live);
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

/// OC-07: a final answer read after the gateway's pid changed under the
/// running turn fails the task instead of completing it; with the same pid
/// it completes.
#[tokio::test]
async fn a_result_after_a_gateway_pid_change_fails_the_task() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let h = a
        .submit(submission(&peer, "ctx-pid", "SLOW 99 pid"))
        .await
        .unwrap();
    assert_eq!(a.status(&h).await.unwrap().state, RuntimeState::Working);
    *t.control.pid.lock().unwrap() += 1;
    t.oc.finish(&h.task_id);
    let u = a.status(&h).await.unwrap();
    assert_eq!(u.state, RuntimeState::Failed(RuntimeFailure::Error));
    assert_eq!(u.artifacts.len(), 0);

    let h = a
        .submit(submission(&peer, "ctx-pid-2", "SLOW 99 same pid"))
        .await
        .unwrap();
    t.oc.finish(&h.task_id);
    assert_eq!(a.status(&h).await.unwrap().state, RuntimeState::Completed);

    // A `status` without an answer at the send: nothing is sent.
    *t.control.gateway_down.lock().unwrap() = true;
    let before = t.oc.lock().tasks.len();
    assert!(
        a.submit(submission(&peer, "ctx-pid-down", "SLOW 99 down"))
            .await
            .is_err()
    );
    assert_eq!(t.oc.lock().tasks.len(), before, "nothing was sent");
    *t.control.gateway_down.lock().unwrap() = false;

    // A gateway that named no pid at the send: not compared.
    *t.control.no_pid.lock().unwrap() = true;
    let h = a
        .submit(submission(&peer, "ctx-pid-3", "SLOW 99 no pid"))
        .await
        .unwrap();
    *t.control.no_pid.lock().unwrap() = false;
    *t.control.pid.lock().unwrap() += 1;
    t.oc.finish(&h.task_id);
    assert_eq!(a.status(&h).await.unwrap().state, RuntimeState::Completed);
}

/// OC-07: a turn followed after a gateway restart must be read from the
/// gateway process it was found in, also after a connector restart (the
/// process is kept in the journal).
#[tokio::test]
async fn a_followed_reply_after_a_gateway_pid_change_fails_the_task() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let peer = common::requester();
    let sub = submission(&peer, "ctx-follow-pid", "SLOW 99 followed");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    t.oc.finish(&h.task_id);
    t.oc.restart(true);
    *t.control.pid.lock().unwrap() += 1;
    let SessionRecovery::Following(f) = a.follow_session(&key).await.unwrap() else {
        panic!("the reply is in the transcript");
    };
    // The same gateway process: delivered.
    let u = a.status(&f).await.unwrap();
    assert_eq!(u.state, RuntimeState::Completed);
    // Another one, after a connector restart that reattached the handle
    // without following it again: not delivered.
    drop(a);
    let a = t.adapter().await;
    *t.control.pid.lock().unwrap() += 1;
    let u = a.status(&f).await.unwrap();
    assert_eq!(u.state, RuntimeState::Failed(RuntimeFailure::Error));
    assert_eq!(u.artifacts.len(), 0);
}

/// OC-06: a running task's polls start the live check at most once per
/// `poll_live_check_interval`, however short readiness's own interval is:
/// polls come every second, and each check runs many gateway calls.
#[tokio::test]
async fn polls_start_the_live_check_only_once_per_poll_interval() {
    let mut t = setup(json!({})).await;
    t.cfg.poll_live_check_interval = Duration::from_secs(60);
    let a = t.adapter().await;
    let h = a
        .submit(submission(
            &common::requester(),
            "ctx-polls",
            "SLOW 99 polled",
        ))
        .await
        .unwrap();
    let before = *t.control.status_calls.lock().unwrap();
    // The first poll may check (none passed yet from a poll); the rest do not.
    for _ in 0..5 {
        assert_eq!(a.status(&h).await.unwrap().state, RuntimeState::Working);
    }
    let checks = *t.control.status_calls.lock().unwrap() - before;
    assert!(checks <= 1, "{checks} live checks from 5 polls");
    // Readiness keeps its own interval (zero here): it checks every time.
    let before = *t.control.status_calls.lock().unwrap();
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    assert_eq!(*t.control.status_calls.lock().unwrap() - before, 2);
}

/// #919: a live check that started first and ends last does not undo a
/// refusal found meanwhile by a check that started later: a running task's
/// next poll still sees it (it is not cleared until a newer check passes).
#[tokio::test]
async fn an_older_passing_live_check_does_not_lift_a_newer_refusal() {
    let mut t = setup(json!({})).await;
    t.cfg.poll_live_check_interval = Duration::from_secs(60);
    let a = t.adapter().await;
    let h = a
        .submit(submission(&common::requester(), "ctx-919", "SLOW 99 held"))
        .await
        .unwrap();
    let (older, newer) = older_and_newer(&t, &a, async {
        *t.control.live_error.lock().unwrap() = Some(AdapterError::Unavailable(
            "openclaw config.get failed: UNAUTHORIZED".into(),
        ));
        let newer = a.readiness().await;
        *t.control.live_error.lock().unwrap() = None;
        newer
    })
    .await;
    let newer = unavailable(newer);
    assert!(newer.starts_with(LOCKDOWN_PREFIX), "{newer}");
    // The older check's caller gets the refusal that stands, not its pass.
    assert_eq!(unavailable(older), newer);
    // The refusal stands for the running task's poll.
    assert!(
        matches!(
            a.status(&h).await.unwrap().state,
            RuntimeState::Failed(RuntimeFailure::Refused { .. })
        ),
        "a newer refusal was lifted by an older pass"
    );
    // A check that starts now and passes lifts it.
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

/// #919: runs a readiness check held open once its `config.get` was
/// read, runs `newer` meanwhile, then lets the held check end. Fails after
/// a minute rather than hang (the held check never reached its read, or
/// `newer` never ended).
async fn older_and_newer(
    t: &T,
    a: &OpenClawAdapter,
    newer: impl std::future::Future<Output = Readiness>,
) -> (Readiness, Readiness) {
    let (held, release) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    *t.control.live_hold.lock().unwrap() = Some((held.clone(), release.clone()));
    let both = async {
        tokio::join!(a.readiness(), async {
            held.notified().await;
            let newer = newer.await;
            release.notify_one();
            newer
        })
    };
    tokio::time::timeout(Duration::from_secs(60), both)
        .await
        .expect("the held and the newer live checks did not both end")
}

/// #919, the other way round: an older check's refusal, ending after a
/// newer check passed, does not stand in for that pass.
#[tokio::test]
async fn an_older_refusing_live_check_does_not_replace_a_newer_pass() {
    let mut t = setup(json!({})).await;
    t.cfg.poll_live_check_interval = Duration::from_secs(60);
    let a = t.adapter().await;
    let h = a
        .submit(submission(&common::requester(), "ctx-919b", "SLOW 99 held"))
        .await
        .unwrap();
    *t.control.live_error.lock().unwrap() = Some(AdapterError::Unavailable(
        "openclaw config.get failed: UNAUTHORIZED".into(),
    ));
    let (older, newer) = older_and_newer(&t, &a, async {
        *t.control.live_error.lock().unwrap() = None;
        a.readiness().await
    })
    .await;
    assert!(matches!(newer, Readiness::Ready { .. }), "{newer:?}");
    // The older check's caller gets the pass that stands.
    assert!(matches!(older, Readiness::Ready { .. }), "{older:?}");
    // No refusal stands for the running task's poll.
    let state = a.status(&h).await.unwrap().state;
    assert!(
        !matches!(state, RuntimeState::Failed(_)),
        "an older refusal replaced a newer pass: {state:?}"
    );
}

/// #919: a newer check that got no answer leaves neither a pass nor a
/// refusal; an older pass ending after it does not count as one.
#[tokio::test]
async fn an_older_pass_does_not_stand_in_for_a_newer_unanswered_check() {
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    let (older, newer) = older_and_newer(&t, &a, async {
        *t.control.catalog_down.lock().unwrap() = true;
        let newer = a.readiness().await;
        *t.control.catalog_down.lock().unwrap() = false;
        newer
    })
    .await;
    assert_unreachable(&newer);
    let older = unavailable(older);
    assert!(older.contains("due again"), "{older}");
    assert!(!older.starts_with(LOCKDOWN_PREFIX), "{older}");
    // A check that starts now and passes is a pass.
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
}

/// OC-06: the effective tools of a peer session cannot be read before its
/// first task, so a session's results wait for one successful read of its
/// own: a session OpenClaw does not know yet holds them, and they come once
/// the read works.
#[tokio::test]
async fn results_wait_for_the_first_effective_read_of_their_session() {
    let mut t = setup(json!({})).await;
    t.cfg.first_read_retry_ms = 0;
    let a = t.adapter().await;
    let sub = submission(&common::requester(), "ctx-hold", "hi");
    let key = a.session_key(&sub).unwrap();
    t.control.unknown_effective.lock().unwrap().insert(key);
    let h = a.submit(sub).await.unwrap();
    for _ in 0..3 {
        // The task is done in OpenClaw; the result is not delivered.
        assert_eq!(a.status(&h).await.unwrap().state, RuntimeState::Working);
    }
    t.control.unknown_effective.lock().unwrap().clear();
    assert_eq!(final_update(&a, &h).await.state, RuntimeState::Completed);
}

/// OC-06: a read with no answer holds the result too, and after the hold
/// the turn is stopped and fails as refused; it is never delivered.
#[tokio::test]
async fn an_unanswered_first_read_ends_refused_never_completed() {
    let mut t = setup(json!({})).await;
    t.cfg.first_read_retry_ms = 0;
    t.cfg.first_read_hold_ms = 300;
    let a = t.adapter().await;
    let sub = submission(&common::requester(), "ctx-noanswer", "hi");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    *t.control.effective_error.lock().unwrap() = Some(AdapterError::Unavailable(
        "openclaw tools.effective timed out".into(),
    ));
    let started = std::time::Instant::now();
    loop {
        let u = a.status(&h).await.unwrap();
        match u.state {
            RuntimeState::Working => {}
            RuntimeState::Failed(RuntimeFailure::Refused { .. }) => break,
            s => panic!("delivered {s:?} without a read"),
        }
        assert!(started.elapsed() < Duration::from_secs(20), "never refused");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(*t.control.aborts.lock().unwrap(), vec![key]);
}

/// OC-06: a session that is left a tool is refused at its first read, before
/// its result is delivered, and so is a second session polled at once.
#[tokio::test]
async fn a_session_left_a_tool_is_refused_before_its_result() {
    let mut t = setup(json!({})).await;
    t.cfg.first_read_retry_ms = 0;
    let a = t.adapter().await;
    let h1 = a
        .submit(submission(&common::requester(), "ctx-tool-1", "hi"))
        .await
        .unwrap();
    let h2 = a
        .submit(submission(&common::requester(), "ctx-tool-2", "hi"))
        .await
        .unwrap();
    *t.control.effective.lock().unwrap() = json!({"toolAccess": {"tools": [
        {"id": "exec", "status": "available"}]}, "groups": []});
    let (u1, u2) = tokio::join!(a.status(&h1), a.status(&h2));
    for u in [u1.unwrap(), u2.unwrap()] {
        assert!(
            matches!(
                u.state,
                RuntimeState::Failed(RuntimeFailure::Refused { .. })
            ),
            "{:?}",
            u.state
        );
    }
    // An answer in an unexpected shape is refused too.
    *t.control.effective.lock().unwrap() = json!({});
    let h3 = a
        .submit(submission(&common::requester(), "ctx-tool-3", "hi"))
        .await
        .unwrap();
    assert!(matches!(
        a.status(&h3).await.unwrap().state,
        RuntimeState::Failed(RuntimeFailure::Refused { .. })
    ));
}

/// OC-06: a file turn's end waits for the first read of its session's
/// effective tools too: with no answer, the turn is stopped and A's message
/// is never sent.
#[tokio::test]
async fn a_file_turn_is_gated_and_a_message_is_not_sent_without_a_read() {
    let mut t = setup(json!({})).await;
    t.cfg.first_read_retry_ms = 0;
    t.cfg.first_read_hold_ms = 300;
    let a = t.adapter().await;
    *t.control.effective_error.lock().unwrap() = Some(AdapterError::Unavailable(
        "openclaw tools.effective timed out".into(),
    ));
    let mut text = String::new();
    let mut i = 0;
    while text.len() < 100 * 1024 {
        let _ = writeln!(text, "row {i:06}: quarterly numbers");
        i += 1;
    }
    let mut sub = submission(&common::requester(), "c-big-gated", "summarise the file");
    sub.mode = Mode::APaysTokens;
    sub.files.push(RuntimeFile {
        filename: Some("rows.csv".into()),
        media_type: Some("text/csv".into()),
        bytes: Arc::from(text.as_bytes()),
    });
    let started = std::time::Instant::now();
    let e = a.submit(sub).await.unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(30));
    assert!(
        matches!(&e, AdapterError::Unavailable(m) if m.starts_with(LOCKDOWN_PREFIX)),
        "{e:?}"
    );
    assert!(
        !t.oc
            .lock()
            .tasks
            .values()
            .any(|t| t.context == "c-big-gated" && t.text == "summarise the file"),
        "A's message was sent"
    );
}

/// OC-06: a turn followed after a restart (no task ID in the journal) is
/// gated by its handle's own session, like any other.
#[tokio::test]
async fn a_followed_turn_waits_for_its_sessions_first_read() {
    let mut t = setup(json!({})).await;
    t.cfg.first_read_retry_ms = 0;
    let a = t.adapter().await;
    let sub = submission(&common::requester(), "ctx-follow", "SLOW 99 quick");
    let key = a.session_key(&sub).unwrap();
    let h = a.submit(sub).await.unwrap();
    t.oc.finish(&h.task_id);
    t.oc.restart(true);
    // The connector restarts too: a new adapter has confirmed no session.
    drop(a);
    let a = t.adapter().await;
    let SessionRecovery::Following(f) = a.follow_session(&key).await.unwrap() else {
        panic!("the reply is in the transcript");
    };
    t.control.unknown_effective.lock().unwrap().insert(key);
    assert_eq!(a.status(&f).await.unwrap().state, RuntimeState::Working);
    t.control.unknown_effective.lock().unwrap().clear();
    assert_eq!(a.status(&f).await.unwrap().state, RuntimeState::Completed);
}

/// OC-06: with polls checking only once a minute, a refusal that readiness
/// finds still stops a running task at its next poll, which starts no check
/// of its own.
#[tokio::test]
async fn a_refusal_found_by_readiness_stops_a_polled_task_at_its_next_poll() {
    let mut t = setup(json!({})).await;
    t.cfg.poll_live_check_interval = Duration::from_secs(60);
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    let h = a
        .submit(submission(
            &common::requester(),
            "ctx-ready-refuses",
            "SLOW 99 running",
        ))
        .await
        .unwrap();
    assert_eq!(a.status(&h).await.unwrap().state, RuntimeState::Working);
    t.control.catalog.lock().unwrap()["groups"]
        .as_array_mut()
        .unwrap()
        .push(
            json!({"id":"plugin:onepassword","source":"plugin","pluginId":"onepassword",
                     "tools":[{"id":"op_read","source":"plugin"}]}),
        );
    assert!(unavailable(a.readiness().await).starts_with(LOCKDOWN_PREFIX));
    let before = *t.control.status_calls.lock().unwrap();
    assert_eq!(
        a.status(&h).await.unwrap().state,
        RuntimeState::Failed(RuntimeFailure::Refused {
            runtime_may_continue: false
        })
    );
    assert_eq!(
        *t.control.status_calls.lock().unwrap() - before,
        0,
        "the poll started no live check"
    );
}

/// C99 (#1817, Dee): with the copies' start retried (the running
/// connector's `daemon/copies_start`), a gateway that does not answer is
/// said with the retry, for the app (`copies_retry`) and in the fix;
/// without it, no word of retrying.
#[tokio::test]
async fn the_not_answering_line_says_the_retry_only_while_the_copies_wait() {
    use batonly_connector::daemon::doctor::{OPENCLAW_GATEWAY_NOT_ANSWERING, Status};
    use batonly_connector::runtime::openclaw::doctor::{
        COPIES_RETRY_PARAM, DoctorInput, checks, copies_retry_sentence,
    };
    let t = setup(json!({})).await;
    // A port nothing listens on: the gateway is stopped.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("http://127.0.0.1:{port}");
    let line = |copies_retry: bool| {
        let (url, t) = (url.clone(), &t);
        async move {
            let input = DoctorInput {
                gateway_url: &url,
                agent_id: AGENT,
                config_path: &t.cfg.config_path,
                config_port: port,
                allow_unreviewed: false,
                records_dir: t.dir.path(),
                gateway_wait: Duration::ZERO,
                lookup: None,
                copies: copies_retry,
                copies_retry,
                connector_running: true,
            };
            checks(&input, t.control.as_ref())
                .await
                .into_iter()
                .find(|c| c.name == "OpenClaw gateway")
                .expect("the gateway line")
        }
    };
    let waiting = line(true).await;
    assert_eq!(waiting.status, Status::Fail, "{waiting:?}");
    let code = waiting.code.as_ref().unwrap();
    assert_eq!(code.code, OPENCLAW_GATEWAY_NOT_ANSWERING);
    assert!(
        code.params
            .contains(&(COPIES_RETRY_PARAM, "true".to_owned())),
        "{:?}",
        code.params
    );
    assert!(
        waiting.fix.ends_with(&copies_retry_sentence()),
        "{}",
        waiting.fix
    );
    assert_eq!(
        copies_retry_sentence(),
        "Batonly tries again by itself every 2 minutes."
    );
    let plain = line(false).await;
    assert_eq!(
        plain.code.as_ref().unwrap().code,
        OPENCLAW_GATEWAY_NOT_ANSWERING
    );
    assert_eq!(plain.code.as_ref().unwrap().params, Vec::new());
    assert!(!plain.fix.contains("tries again"), "{}", plain.fix);
}

/// #1496: a gateway that answers only after a while (it was just started).
/// The check waits for it within its bounded wait and reports it ready;
/// asked once before it answers, the line fails with a code the app words
/// as "may still be starting", never without a reason.
#[tokio::test]
async fn the_doctor_waits_for_a_gateway_that_is_still_starting() {
    use batonly_connector::daemon::doctor::{OPENCLAW_GATEWAY_NOT_ANSWERING, Status};
    use batonly_connector::runtime::openclaw::doctor::{DoctorInput, checks};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let t = setup(json!({})).await;
    // A port nothing listens on yet; the "gateway" comes up after 3 s.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("http://127.0.0.1:{port}");
    let run = |wait: Duration, config_port: u16| {
        let (url, t) = (url.clone(), &t);
        async move {
            let input = DoctorInput {
                gateway_url: &url,
                agent_id: AGENT,
                config_path: &t.cfg.config_path,
                config_port,
                allow_unreviewed: false,
                records_dir: t.dir.path(),
                gateway_wait: wait,
                lookup: None,
                copies: false,
                copies_retry: false,
                connector_running: true,
            };
            checks(&input, t.control.as_ref())
                .await
                .into_iter()
                .find(|c| c.name == "OpenClaw gateway")
                .expect("the gateway line")
        }
    };
    // Asked once: not answering, with its code.
    let line = run(Duration::ZERO, port).await;
    assert_eq!(line.status, Status::Fail, "{line:?}");
    assert_eq!(
        line.code.as_ref().map(|c| c.code),
        Some(OPENCLAW_GATEWAY_NOT_ANSWERING)
    );
    assert!(
        line.fix.starts_with("if the gateway was just started"),
        "{}",
        line.fix
    );
    // On another port than OpenClaw's own config gives: not "starting",
    // and no wait for it.
    let started = std::time::Instant::now();
    let line = run(Duration::from_secs(20), port.wrapping_add(1)).await;
    assert_eq!(line.status, Status::Fail, "{line:?}");
    assert_eq!(line.code, None);
    assert!(!line.fix.contains("just started"), "{}", line.fix);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let l = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .unwrap();
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    )
                    .await;
            });
        }
    });
    // With a wait: it answers within it, and the line passes.
    let started = std::time::Instant::now();
    let line = run(Duration::from_secs(20), port).await;
    assert_eq!(line.status, Status::Pass, "{line:?}");
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );
}

/// #1495: OpenClaw's own defaults after `openclaw onboard` (2026.11.3:
/// `plugins.entries.anthropic` and `.codex`, `wizard`, `tools.profile`).
/// The doctor (which the app's check runs) and the connector judge them by
/// one rule, before anything is written: both refuse, naming each setting,
/// and B's config is not touched. With them removed, both pass and the
/// connector starts.
#[tokio::test]
async fn openclaw_defaults_are_refused_by_the_doctor_and_the_connector_before_any_write() {
    use batonly_connector::daemon::doctor::{OPENCLAW_SETTINGS_REFUSED, Status};
    // A narrower profile than onboard's: refused, and not offered for
    // removal (#1516). The setup record and the anthropic entry are
    // accepted (#1516).
    let defaults = json!({
        "plugins": {"entries": {"anthropic": {"config": {"sessionCatalog": {"enabled": false}}}, "codex": {"config": {"sessionCatalog": {"enabled": false}}}}},
        "tools": {"profile": "coding"},
        "wizard": {"lastRunVersion": "2026.11.3", "lastRunCommand": "onboard", "lastRunMode": "local"},
    });
    let t = setup(defaults).await;
    let line = gateway_settings_line(&t).await;
    assert_eq!(line.status, Status::Fail, "{line:?}");
    let code = line.code.as_ref().expect("a code for the app");
    assert_eq!(code.code, OPENCLAW_SETTINGS_REFUSED);
    assert_eq!(
        code.params,
        [
            ("plugins", "codex".to_owned()),
            ("others", "1".to_owned()),
            ("removable", "plugins.entries.codex".to_owned()),
            ("unset", "tools.profile".to_owned()),
            ("codex_installed", "false".to_owned()),
        ]
    );
    // Mixed (a removable Codex entry and a non-removable
    // profile) names what can be removed and gives the exact command.
    assert!(
        line.fix.contains("openclaw config unset tools.profile"),
        "{}",
        line.fix
    );
    assert!(
        line.fix
            .contains("Batonly can remove the rest: plugins.entries.codex."),
        "{}",
        line.fix
    );
    for s in ["plugins.entries.codex", "tools.profile"] {
        assert!(line.detail.contains(s), "{s}: {}", line.detail);
    }
    for s in ["plugins.entries.anthropic", "wizard"] {
        assert!(!line.detail.contains(s), "{s}: {}", line.detail);
    }
    // The connector: refused the same way, and nothing written.
    let before = std::fs::read(&t.cfg.config_path).unwrap();
    let err = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .unwrap_err();
    assert!(matches!(err, TemplateError::Lockdown(_)), "{err}");
    let text = err.to_string();
    for s in ["plugins.entries.codex", "tools.profile"] {
        assert!(text.contains(s), "{s}: {text}");
    }
    assert!(
        text.contains("nothing in OpenClaw's config was changed"),
        "{text}"
    );
    assert_eq!(t.control.patch_count(), 0, "no write before the refusal");
    assert_eq!(std::fs::read(&t.cfg.config_path).unwrap(), before);
    // Removed as the refusal says: the doctor passes and the connector starts.
    let mut cfg = t.config();
    cfg["plugins"]["entries"]
        .as_object_mut()
        .unwrap()
        .remove("codex");
    cfg.as_object_mut().unwrap().remove("tools");
    std::fs::write(
        &t.cfg.config_path,
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
    let line = gateway_settings_line(&t).await;
    assert_eq!(line.status, Status::Pass, "{line:?}");
    let a = t.adapter().await;
    // The connector's switches beside onboard's anthropic entry (#1516).
    let mut want = batonly_connector::lockdown::openclaw_plugins_template();
    want["entries"]["anthropic"] = json!({"config": {"sessionCatalog": {"enabled": false}}});
    assert_eq!(t.config()["plugins"], want);
    drop(a);
}

/// The connector's own refusal before any write (`connector run`, the exit
/// gate's path) names `batonly connector remove-openclaw-settings`, in the
/// doctor's fix words (one source), when what it refuses is what that step
/// removes: here a non-interactive onboard's Codex entry and
/// `skills.install` on a reviewed release (Tess, 16 Dec). When OpenClaw
/// does not answer whether Codex is installed, it says OpenClaw isn't
/// answering (item 937, Dee's words). With anything else refused too, it
/// says `openclaw config unset`, as before. Nothing is written either way.
#[tokio::test]
async fn the_connectors_refusal_names_the_removal_step_when_it_applies() {
    use batonly_connector::runtime::openclaw::onboard_defaults::{
        REMOVE_COMMAND, terminal_words::doctor_fix,
    };
    let onboard = json!({
        "plugins": {"entries": {"anthropic": {"config": {"sessionCatalog": {"enabled": false}}}, "codex": {"config": {"sessionCatalog": {"enabled": false}}}}},
        "skills": {"install": {"nodeManager": "npm"}},
        "tools": {"profile": "full"},
    });
    let refusal = |extra: Value| async move {
        let t = setup(extra).await;
        let before = std::fs::read(&t.cfg.config_path).unwrap();
        let err = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
            .await
            .unwrap_err();
        assert!(matches!(err, TemplateError::Lockdown(_)), "{err}");
        assert_eq!(t.control.patch_count(), 0, "no write before the refusal");
        assert_eq!(std::fs::read(&t.cfg.config_path).unwrap(), before);
        err.to_string()
    };
    let text = refusal(onboard.clone()).await;
    assert!(
        text.contains("plugins.entries.codex, skills.install are settings of yours"),
        "{text}"
    );
    assert!(text.contains(&doctor_fix()), "{text}");
    assert!(!text.contains("config unset"), "{text}");
    // Item 937 (Randy): OpenClaw does not answer whether Codex is installed:
    // the settings and Dee's "isn't answering" line, as the doctor says it,
    // never `openclaw config unset`; still refused, nothing written.
    {
        use batonly_connector::runtime::openclaw::onboard_defaults::terminal_words::DOCTOR_NOT_ANSWERING;
        let t = setup(onboard.clone()).await;
        *t.control.plugins_list_error.lock().unwrap() = Some(
            batonly_connector::runtime::openclaw::unreachable("INVALID_REQUEST"),
        );
        let before = std::fs::read(&t.cfg.config_path).unwrap();
        let err = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
            .await
            .unwrap_err();
        assert!(matches!(err, TemplateError::Lockdown(_)), "{err}");
        assert_eq!(t.control.patch_count(), 0, "no write before the refusal");
        assert_eq!(std::fs::read(&t.cfg.config_path).unwrap(), before);
        let text = err.to_string();
        assert!(text.contains(DOCTOR_NOT_ANSWERING), "{text}");
        assert!(!text.contains("config unset"), "{text}");
        assert!(!text.contains(REMOVE_COMMAND), "{text}");
    }
    let mut more = onboard;
    more["tools"]["allow"] = json!(["exec"]);
    let text = refusal(more).await;
    assert!(text.contains("openclaw config unset"), "{text}");
    assert!(!text.contains(REMOVE_COMMAND), "{text}");
}

/// #1516: what a fresh `openclaw onboard` leaves that the check refuses,
/// the Codex entry (Codex not installed) and, on an OpenClaw outside the
/// reviewed range (C70), `tools.profile: "full"`, is offered for removal;
/// removed after the yes (with OpenClaw's own config command, a backup
/// first, the record written), the doctor passes and the connector starts
/// (with B's opt-in for that release). With anything else refused, or Codex
/// installed, nothing is offered and nothing can be removed.
#[tokio::test]
async fn openclaw_setup_settings_are_offered_removed_and_then_pass() {
    use batonly_connector::config_backup::Store;
    use batonly_connector::daemon::doctor::Status;
    use batonly_connector::runtime::openclaw::onboard_defaults::{
        self, Offer, RemoveDefaultsError, read_record,
    };
    let onboard = json!({
        "plugins": {"entries": {"anthropic": {"config": {"sessionCatalog": {"enabled": false}}}, "codex": {"config": {"sessionCatalog": {"enabled": false}}}}},
        "tools": {"profile": "full"},
        "wizard": {"lastRunAt": "2026-12-13T01:10:00.000Z", "lastRunVersion": "2026.11.3", "lastRunCommand": "onboard", "lastRunMode": "local", "securityAcknowledgedAt": "2026-12-13T01:09:00.000Z"},
    });
    let both = vec![
        "plugins.entries.codex".to_owned(),
        "tools.profile".to_owned(),
    ];
    let param = |line: &batonly_connector::daemon::doctor::Check, k: &str| {
        line.code
            .as_ref()
            .unwrap()
            .params
            .iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| v.clone())
            .unwrap()
    };

    // Defaults plus another refused setting: mixed, no button,
    // nothing removed; the removable subset is named and the other setting
    // gets its exact `openclaw config unset` line.
    let mut more = onboard.clone();
    more["tools"]["allow"] = json!(["exec"]);
    let t = unreviewed(more).await;
    let line = gateway_settings_line(&t).await;
    assert_eq!(
        param(&line, "removable"),
        "plugins.entries.codex,tools.profile"
    );
    assert_eq!(param(&line, "unset"), "tools.allow");
    // C72: the terminal step is named only when it would make this pass.
    assert!(
        !line.fix.contains(onboard_defaults::REMOVE_COMMAND),
        "{}",
        line.fix
    );
    assert!(
        line.fix.contains("openclaw config unset tools.allow"),
        "{}",
        line.fix
    );
    assert!(
        line.fix
            .contains("Batonly can remove the rest: plugins.entries.codex, tools.profile."),
        "{}",
        line.fix
    );
    let store = Store::open(&t.dir.path().join("data")).unwrap();
    let record = t.dir.path().join(onboard_defaults::RECORD_FILE);
    let before = std::fs::read(&t.cfg.config_path).unwrap();
    let e = onboard_defaults::remove(
        t.control.as_ref(),
        &store,
        &t.cfg.config_path,
        AGENT,
        &both,
        &record,
    )
    .await
    .unwrap_err();
    assert_eq!(e, RemoveDefaultsError::Changed);
    assert_eq!(t.control.patch_count(), 0);
    assert_eq!(std::fs::read(&t.cfg.config_path).unwrap(), before);

    // Codex installed (not bundled with OpenClaw), on or off: its own
    // line, no button.
    let t = unreviewed(onboard.clone()).await;
    for codex in [
        json!({"id": "codex", "origin": "global", "enabled": true}),
        json!({"id": "codex", "origin": "global", "enabled": false, "runtime": {"state": "disabled"}}),
    ] {
        t.control.plugins.lock().unwrap().push(codex.clone());
        let line = gateway_settings_line(&t).await;
        assert_eq!(param(&line, "codex_installed"), "true", "{codex}");
        assert_eq!(param(&line, "removable"), "", "{codex}");
        t.control.plugins.lock().unwrap().clear();
    }
    // A bundled `codex` record, or OpenClaw's own record of the official
    // Codex plugin not installed, is not the program: no Codex line, the
    // button (#1516).
    for record in [
        json!({"id": "codex", "origin": "bundled", "enabled": false}),
        json!({"id": "codex", "origin": "official", "installed": false, "enabled": false, "state": "not-installed", "runtime": {"state": "unloaded"}}),
    ] {
        t.control.plugins.lock().unwrap().push(record.clone());
        let line = gateway_settings_line(&t).await;
        assert_eq!(param(&line, "codex_installed"), "false", "{record}");
        assert_eq!(
            param(&line, "removable"),
            "plugins.entries.codex,tools.profile",
            "{record}"
        );
        t.control.plugins.lock().unwrap().clear();
    }

    // Exactly what onboard leaves: offered, removed, then everything passes.
    let line = gateway_settings_line(&t).await;
    assert_eq!(line.status, Status::Fail);
    assert_eq!(
        param(&line, "removable"),
        "plugins.entries.codex,tools.profile"
    );
    assert_eq!(param(&line, "codex_installed"), "false");
    // C72: `doctor` names the terminal step, in place of `openclaw config unset`.
    assert!(
        line.fix.contains(onboard_defaults::REMOVE_COMMAND),
        "{}",
        line.fix
    );
    assert!(!line.fix.contains("openclaw config unset"), "{}", line.fix);
    let offer = onboard_defaults::offer_for(t.control.as_ref(), &t.cfg.config_path, AGENT)
        .await
        .unwrap();
    assert_eq!(offer, Offer::Remove(both.clone()));
    let store = Store::open(&t.dir.path().join("data")).unwrap();
    let record = t.dir.path().join(onboard_defaults::RECORD_FILE);
    let before = std::fs::read_to_string(&t.cfg.config_path).unwrap();
    let done = onboard_defaults::remove(
        t.control.as_ref(),
        &store,
        &t.cfg.config_path,
        AGENT,
        &both,
        &record,
    )
    .await
    .unwrap();
    // One patch, nulls at exactly the two names.
    assert_eq!(t.control.patch_count(), 1);
    assert_eq!(
        t.control.patches.lock().unwrap()[0],
        (
            json!({"plugins": {"entries": {"codex": null}}, "tools": {"profile": null}}),
            Vec::<String>::new()
        )
    );
    let cfg = t.config();
    assert_eq!(
        cfg["plugins"]["entries"],
        json!({"anthropic": {"config": {"sessionCatalog": {"enabled": false}}}})
    );
    assert_eq!(cfg["wizard"], onboard["wizard"]);
    assert!(cfg.pointer("/tools/profile").is_none());
    // The backup is the file as it was; the record names what went.
    let b = store.get(&done.backup).unwrap();
    assert_eq!(
        std::fs::read_to_string(store.copy_of(&b).unwrap()).unwrap(),
        before
    );
    assert_eq!(read_record(&record).unwrap().removals, [done]);
    let line = gateway_settings_line(&t).await;
    assert_eq!(line.status, Status::Pass, "{line:?}");
    let a = t.adapter().await;
    drop(a);
}

/// A connector on OpenClaw 2026.11.4 (outside the reviewed range, served
/// with B's opt-in): B's global `tools.profile` stays refused there (C70).
async fn unreviewed(extra: Value) -> T {
    let t = setup_unreviewed(extra).await;
    *t.control.version.lock().unwrap() = "2026.11.4".into();
    *t.control.gateway_version.lock().unwrap() = Some("2026.11.4".into());
    t
}

/// C70 (#1517): on a reviewed OpenClaw (program and gateway), onboard's
/// `tools.profile: "full"` stays. The button offers only the Codex entry;
/// after it the doctor passes, the connector starts and serves with B's
/// profile in place and the shared agent's own one pinned. When the gateway
/// then runs a release outside the reviewed range, or names none, the
/// profile is refused again, as before C70, and offered for removal.
#[tokio::test]
async fn openclaw_global_tool_profile_stays_on_a_reviewed_release() {
    use batonly_connector::config_backup::Store;
    use batonly_connector::daemon::doctor::Status;
    use batonly_connector::runtime::openclaw::onboard_defaults::{self, Offer};
    let onboard = json!({
        "plugins": {"entries": {"anthropic": {"config": {"sessionCatalog": {"enabled": false}}}, "codex": {"config": {"sessionCatalog": {"enabled": false}}}}},
        "tools": {"profile": "full"},
    });
    let codex = vec!["plugins.entries.codex".to_owned()];
    let removable = |line: &batonly_connector::daemon::doctor::Check| {
        line.code
            .as_ref()
            .unwrap()
            .params
            .iter()
            .find(|(n, _)| *n == "removable")
            .map(|(_, v)| v.clone())
            .unwrap()
    };
    let t = setup(onboard.clone()).await;
    let line = gateway_settings_line(&t).await;
    assert_eq!(line.status, Status::Fail);
    assert_eq!(removable(&line), "plugins.entries.codex");
    let offer = onboard_defaults::offer_for(t.control.as_ref(), &t.cfg.config_path, AGENT)
        .await
        .unwrap();
    assert_eq!(offer, Offer::Remove(codex.clone()));
    let store = Store::open(&t.dir.path().join("data")).unwrap();
    let record = t.dir.path().join(onboard_defaults::RECORD_FILE);
    // What B said yes to before C70 is no longer what is offered.
    let both = vec![codex[0].clone(), "tools.profile".to_owned()];
    let e = onboard_defaults::remove(
        t.control.as_ref(),
        &store,
        &t.cfg.config_path,
        AGENT,
        &both,
        &record,
    )
    .await
    .unwrap_err();
    assert_eq!(e, onboard_defaults::RemoveDefaultsError::Changed);
    assert_eq!(t.control.patch_count(), 0);
    let done = onboard_defaults::remove(
        t.control.as_ref(),
        &store,
        &t.cfg.config_path,
        AGENT,
        &codex,
        &record,
    )
    .await
    .unwrap();
    assert_eq!(
        t.control.patches.lock().unwrap()[0],
        (
            json!({"plugins": {"entries": {"codex": null}}}),
            Vec::<String>::new()
        )
    );
    let names: Vec<&str> = done.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["plugins.entries.codex"]);
    assert_eq!(t.config()["tools"]["profile"], "full");
    let line = gateway_settings_line(&t).await;
    assert_eq!(line.status, Status::Pass, "{line:?}");
    // The connector starts and serves: B's profile is kept, the shared
    // agent has its own.
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    let cfg = t.config();
    assert_eq!(cfg["tools"]["profile"], "full");
    assert_eq!(
        cfg["agents"]["entries"][AGENT]["tools"]["profile"],
        batonly_connector::lockdown::OPENCLAW_SHARED_TOOLS_PROFILE
    );
    // The gateway restarts on a release outside the reviewed range (B's
    // opt-in would serve it): B's profile is refused again.
    *t.control.gateway_version.lock().unwrap() = Some("2026.11.4".into());
    let line = gateway_settings_line(&t).await;
    assert_eq!(removable(&line), "tools.profile");
    // Or names no version: refused, no shortcut.
    *t.control.gateway_version.lock().unwrap() = None;
    let offer = onboard_defaults::offer_for(t.control.as_ref(), &t.cfg.config_path, AGENT)
        .await
        .unwrap();
    assert_eq!(offer, Offer::Remove(vec!["tools.profile".to_owned()]));
    drop(a);
    // A connector already serving with B's opt-in: once the gateway runs a
    // release outside the reviewed range, it stops on B's profile.
    let mut t = setup(json!({"tools": {"profile": "full"}})).await;
    t.cfg.allow_unreviewed_version = true;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    *t.control.gateway_version.lock().unwrap() = Some("2026.11.4".into());
    match a.readiness().await {
        Readiness::Unavailable(why) => assert!(why.contains("tools.profile"), "{why}"),
        other => panic!("served on B's profile outside the reviewed range: {other:?}"),
    }
    drop(a);
    // A connector on a release outside the reviewed range refuses to start
    // on it, as before C70.
    let t = unreviewed(json!({"tools": {"profile": "full"}})).await;
    let e = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .expect_err("refused");
    assert!(e.to_string().contains("tools.profile"), "{e}");
    assert_eq!(t.control.patch_count(), 0, "nothing written");
}

/// The doctor's `OpenClaw gateway settings` line for `t`'s config.
async fn gateway_settings_line(t: &T) -> batonly_connector::daemon::doctor::Check {
    use batonly_connector::runtime::openclaw::doctor::{DoctorInput, checks};
    let input = DoctorInput {
        gateway_url: &t.cfg.gateway_url,
        agent_id: AGENT,
        config_path: &t.cfg.config_path,
        config_port: t.oc.port(),
        allow_unreviewed: false,
        records_dir: t.dir.path(),
        gateway_wait: Duration::ZERO,
        lookup: None,
        copies: false,
        copies_retry: false,
        connector_running: true,
    };
    checks(&input, t.control.as_ref())
        .await
        .into_iter()
        .find(|c| c.name == "OpenClaw gateway settings")
        .expect("the gateway settings line")
}

/// C61: a start notes what the four switches were, and when sharing stops
/// they are put back to exactly that (the owner's dreaming schedule and
/// deep-research config included), and only that.
#[tokio::test]
async fn the_switches_are_put_back_as_they_were_when_sharing_stops() {
    use batonly_connector::runtime::openclaw::put_back;
    let t = setup(json!({
        "plugins": {"entries": {
            "memory-core": {"config": {"dreaming": {"enabled": true, "frequency": "0 3 * * *"}}},
            "deep-research": {"enabled": true, "config": {"x": 1}}}},
        "hooks": {"internal": {"entries": {"session-memory": {"enabled": true}}}}
    }))
    .await;
    let before = t.config();
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    let shared = t.config();
    assert_eq!(
        shared["plugins"]["entries"]["memory-core"]["config"]["dreaming"],
        json!({"enabled": false})
    );
    assert!(t.dir.path().join(put_back::SWITCHES_FILE).exists());
    drop(a);
    let out = put_back::put_back(t.control.as_ref(), &t.cfg.config_path, t.dir.path())
        .await
        .unwrap();
    assert!(out.left.is_empty(), "{:?}", out.left);
    let after = t.config();
    assert_eq!(after["plugins"], before["plugins"]);
    assert_eq!(after["hooks"], before["hooks"]);
    // B had no agent-to-agent list: the connector's is taken out again.
    assert!(after.pointer("/tools/agentToAgent/allow").is_none());
    assert!(!t.dir.path().join(put_back::SWITCHES_FILE).exists());
}

/// The doctor's `Lockdown` line for `t`'s config, with a connector running
/// on the data folder or not.
async fn lockdown_line(t: &T, connector_running: bool) -> batonly_connector::daemon::doctor::Check {
    use batonly_connector::runtime::openclaw::doctor::{DoctorInput, checks};
    let input = DoctorInput {
        gateway_url: &t.cfg.gateway_url,
        agent_id: AGENT,
        config_path: &t.cfg.config_path,
        config_port: t.oc.port(),
        allow_unreviewed: false,
        records_dir: t.dir.path(),
        gateway_wait: Duration::ZERO,
        lookup: None,
        copies: false,
        copies_retry: false,
        connector_running,
    };
    checks(&input, t.control.as_ref())
        .await
        .into_iter()
        .find(|c| c.name == "Lockdown")
        .expect("the Lockdown line")
}

/// The `part` param of a Lockdown line's code.
fn lockdown_part(line: &batonly_connector::daemon::doctor::Check) -> String {
    let code = line.code.as_ref().expect("a code");
    assert_eq!(
        code.code,
        batonly_connector::daemon::doctor::OPENCLAW_SHARED_AGENT_REFUSED
    );
    code.params
        .iter()
        .find(|(k, _)| *k == "part")
        .map(|(_, v)| v.clone())
        .expect("a part")
}

/// C105 (#1851): on a fresh OpenClaw home, sharing that started and
/// stopped puts the switches back (absent: dreaming and deep-research on)
/// and leaves the shared agent's entry. The check before the next Turn
/// sharing on, with no connector running, judges what the start writes on
/// the shared agent as the start writes it and passes, and the start goes
/// through without the owner setting anything by hand. While a connector
/// runs, the file as it is is still refused (a switch turned back on by
/// hand), with its part.
#[tokio::test]
async fn a_fresh_home_after_a_stop_passes_the_check_and_starts() {
    use batonly_connector::daemon::doctor::Status;
    use batonly_connector::runtime::openclaw::put_back;
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    drop(a);
    put_back::put_back(t.control.as_ref(), &t.cfg.config_path, t.dir.path())
        .await
        .unwrap();
    let stopped = t.config();
    assert!(
        stopped
            .pointer(&format!("/agents/entries/{AGENT}"))
            .is_some(),
        "the entry stays"
    );
    assert!(
        stopped.pointer("/plugins/entries/memory-core").is_none(),
        "{stopped}"
    );
    assert!(
        stopped.pointer("/plugins/entries/deep-research").is_none(),
        "{stopped}"
    );
    // No connector running: as the start leaves it, so it passes.
    let line = lockdown_line(&t, false).await;
    assert_eq!(line.status, Status::Pass, "{}", line.detail);
    assert!(line.code.is_none());
    assert_eq!(gateway_settings_line(&t).await.status, Status::Pass);
    // A connector running: the file as it is, refused, named by its part.
    let line = lockdown_line(&t, true).await;
    assert_eq!(line.status, Status::Fail);
    assert!(line.detail.contains("dreaming"), "{}", line.detail);
    assert_eq!(lockdown_part(&line), "switch");
    // The first Turn sharing on goes through, nothing set by hand.
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    let shared = t.config();
    assert_eq!(
        shared["plugins"]["entries"]["memory-core"]["config"]["dreaming"],
        json!({"enabled": false})
    );
    assert_eq!(
        shared["plugins"]["entries"]["deep-research"],
        json!({"enabled": false})
    );
}

/// C105: what the check still refuses with no connector running is named
/// by its part (one of the owner's own agents on the shared agent's
/// folder), and the start, which can't fix it, refuses it too.
#[tokio::test]
async fn a_refusal_left_after_a_stop_is_named_by_its_part() {
    use batonly_connector::daemon::doctor::Status;
    use batonly_connector::runtime::openclaw::put_back;
    let t = setup(json!({})).await;
    let a = t.adapter().await;
    assert!(matches!(a.readiness().await, Readiness::Ready { .. }));
    drop(a);
    put_back::put_back(t.control.as_ref(), &t.cfg.config_path, t.dir.path())
        .await
        .unwrap();
    let mut cfg = t.config();
    let ws = cfg["agents"]["entries"][AGENT]["workspace"].clone();
    cfg["agents"]["entries"]["main"]["workspace"] = ws;
    std::fs::write(
        &t.cfg.config_path,
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
    let line = lockdown_line(&t, false).await;
    assert_eq!(line.status, Status::Fail);
    assert!(
        line.detail.contains("workspace overlaps"),
        "{}",
        line.detail
    );
    assert_eq!(lockdown_part(&line), "folder");
    let e = OpenClawAdapter::start(t.cfg.clone(), t.control.clone())
        .await
        .expect_err("the start refuses what it can't fix");
    assert!(e.to_string().contains("overlaps"), "{e}");
}
