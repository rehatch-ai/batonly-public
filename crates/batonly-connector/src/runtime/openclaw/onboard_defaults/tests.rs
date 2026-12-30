use super::*;
use serde_json::json;

const AGENT: &str = "shared";
const CODEX: &str = "plugins.entries.codex";
const PROFILE: &str = "tools.profile";

fn both() -> Vec<String> {
    vec![CODEX.to_owned(), PROFILE.to_owned()]
}

/// A fresh onboard's config (2026.11.3, no sign-in: anthropic and codex
/// entries each `{"config": {"sessionCatalog": {"enabled": false}}}`, the
/// setup record, profile "full"), as text OpenClaw might keep (a comment,
/// its own spacing), so "as it was" means byte for byte.
fn onboard_text() -> String {
    format!(
        "// written by openclaw onboard\n{}",
        include_str!("../../../../tests/fixtures/openclaw-onboard-defaults.json")
    )
}

fn onboard() -> Value {
    json5::from_str(&onboard_text()).unwrap()
}

/// The onboard config with `names` removed.
fn removed(names: &[String]) -> Value {
    let mut v = onboard();
    for n in names {
        let (parent, last) = n.rsplit_once('.').unwrap_or(("", n));
        let p = if parent.is_empty() {
            String::new()
        } else {
            format!("/{}", parent.replace('.', "/"))
        };
        v.pointer_mut(&p)
            .and_then(Value::as_object_mut)
            .unwrap()
            .remove(last);
    }
    v
}

/// A control whose `plugins.list` answers `plugins` (`None`: no answer).
struct Plugins(Option<Value>);

#[async_trait::async_trait]
impl OpenClawControl for Plugins {
    async fn patch_config(
        &self,
        _: &Value,
        _: &[String],
    ) -> Result<(), crate::runtime::AdapterError> {
        panic!("no write expected")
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
        self.0
            .clone()
            .ok_or_else(|| crate::runtime::openclaw::unreachable("no gateway"))
    }
}

fn none_installed() -> Plugins {
    Plugins(Some(json!({"plugins": [
        {"id": "anthropic", "origin": "bundled", "enabled": true},
    ]})))
}

fn codex_installed_list() -> Plugins {
    Plugins(Some(json!({"plugins": [
        {"id": "anthropic", "origin": "bundled", "enabled": true},
        {"id": "codex", "origin": "global", "enabled": true},
    ]})))
}

fn list(records: &[Value]) -> Plugins {
    Plugins(Some(json!({ "plugins": records })))
}

/// OpenClaw 2026.11.3's own `plugins.list` record of the official Codex
/// plugin, not installed (`listManagedPlugins`, as the gateway answers).
fn catalog() -> Value {
    json!({"id": "codex", "name": "Codex", "packageName": "@openclaw/codex",
        "clawhubPackage": "@openclaw/codex", "kind": ["plugin"],
        "origin": "official", "installed": false, "enabled": false,
        "state": "not-installed", "install": {"source": "official", "pluginId": "codex"},
        "compatibilityNotices": [], "runtime": {"state": "unloaded"}})
}

/// Records near [`catalog`] that must count as installed (#1516, Randy's
/// ruling: only the exact shape, with those types, is not installed).
fn odd_catalog_records() -> Vec<(&'static str, Value)> {
    let with = |k: &str, v: Option<Value>| {
        let mut r = catalog();
        match v {
            Some(v) => r[k] = v,
            None => {
                r.as_object_mut().unwrap().remove(k);
            }
        }
        r
    };
    vec![
        ("installed true", with("installed", Some(json!(true)))),
        ("installed missing", with("installed", None)),
        (
            "installed a string",
            with("installed", Some(json!("false"))),
        ),
        ("installed a number", with("installed", Some(json!(0)))),
        ("state installed", with("state", Some(json!("installed")))),
        ("state missing", with("state", None)),
        ("state unknown", with("state", Some(json!("needs-setup")))),
        (
            "state another case",
            with("state", Some(json!("Not-Installed"))),
        ),
        ("state not a string", with("state", Some(json!(false)))),
        ("origin missing", with("origin", None)),
        ("origin not a string", with("origin", Some(json!(1)))),
        // The readiness check's own discovery finds it running: positive
        // proof, whatever the record says.
        ("enabled", with("enabled", Some(json!(true)))),
        ("loaded", with("runtime", Some(json!({"state": "active"})))),
        ("no runtime state", with("runtime", None)),
    ]
}

fn run<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

#[test]
fn the_patch_nulls_exactly_the_named_settings() {
    assert_eq!(
        removal_patch(&both()),
        json!({"plugins": {"entries": {"codex": null}}, "tools": {"profile": null}})
    );
    assert_eq!(
        removal_patch(&[PROFILE.to_owned()]),
        json!({"tools": {"profile": null}})
    );
    // A non-interactive onboard's three: `skills.install` nulled, never
    // `skills` (B's `skills.entries` stay).
    assert_eq!(
        removal_patch(&[
            CODEX.to_owned(),
            "skills.install".to_owned(),
            PROFILE.to_owned()
        ]),
        json!({"plugins": {"entries": {"codex": null}}, "skills": {"install": null}, "tools": {"profile": null}})
    );
}

#[test]
fn only_the_named_settings_and_meta_may_differ() {
    let before = onboard();
    // As real OpenClaw 2026.11.3 left it: empty objects stay, meta stamped.
    let mut after = removed(&both());
    after["meta"] = json!({"lastTouchedVersion": "2026.11.3", "migrations": {"x": true}});
    after["tools"] = json!({});
    assert_eq!(without(&before, &both()), without(&after, &[]));
    after["gateway"]["port"] = json!(1);
    assert_ne!(without(&before, &both()), without(&after, &[]));
    // A missing parent removes nothing elsewhere.
    let v = json!({"wizard": {"x": 1}, "profile": 2});
    assert_eq!(without(&v, &[PROFILE.to_owned()]), v);
}

/// What is offered: the Codex entry and a "full" profile, together or
/// alone; nothing when Codex is installed (a line of its own), when it
/// can't be learnt, when the profile is narrower, or when anything else is
/// refused.
#[test]
fn what_is_offered() {
    let offer_of = |root: &Value, c: &Plugins| {
        run(offer(
            c,
            root,
            AGENT,
            crate::lockdown::GlobalToolsProfile::Refused,
        ))
    };
    // A fresh onboard: the anthropic entry and the setup record are
    // accepted (#1516); the Codex entry and the profile are offered.
    assert_eq!(
        offer_of(&onboard(), &none_installed()),
        Offer::Remove(vec![CODEX.into(), PROFILE.into()])
    );
    assert_eq!(
        offer_of(&removed(&[CODEX.to_owned()]), &none_installed()),
        Offer::Remove(vec![PROFILE.into()])
    );
    assert_eq!(
        offer_of(&removed(&[PROFILE.to_owned()]), &none_installed()),
        Offer::Remove(vec![CODEX.into()])
    );
    // Codex installed: its line alone, whatever else is there.
    assert_eq!(
        offer_of(&onboard(), &codex_installed_list()),
        Offer::CodexInstalled
    );
    let mut more = onboard();
    more["discovery"] = json!({"mdns": {"mode": "full"}});
    assert_eq!(
        offer_of(&more, &codex_installed_list()),
        Offer::CodexInstalled
    );
    // Any Codex entry other than onboard's exact shape is B's own: no
    // button (Codex not installed); the profile is removable, Codex is not,
    // so it is the mixed case, not "nothing to remove".
    for codex in [
        json!({"enabled": true}),
        json!({"enabled": false}),
        json!({}),
        json!({"enabled": true, "config": {"sessionCatalog": {"enabled": false}}}),
        json!({"config": {"sessionCatalog": {"enabled": true}}}),
        json!({"config": {"sessionCatalog": {"enabled": "false"}}}),
        json!({"config": {"sessionCatalog": {"enabled": false}, "x": 1}}),
        json!({"config": {"sessionCatalog": {"enabled": false, "x": 1}}}),
    ] {
        let mut v = onboard();
        v["plugins"]["entries"]["codex"] = codex.clone();
        assert_eq!(
            offer_of(&v, &none_installed()),
            Offer::Mixed {
                removable: vec![PROFILE.into()],
                others: vec![CODEX.into()],
            },
            "{codex}"
        );
    }
    // The anthropic entry, bare or as onboard writes it, is accepted.
    let mut v = onboard();
    v["plugins"]["entries"]["anthropic"] = json!({"enabled": true});
    assert_eq!(
        offer_of(&v, &none_installed()),
        Offer::Remove(vec![CODEX.into(), PROFILE.into()])
    );
    // Not known (no gateway answer, or no list in it): no button, and not
    // "nothing to remove" (item 937).
    assert_eq!(offer_of(&onboard(), &Plugins(None)), Offer::Unchecked);
    assert_eq!(
        offer_of(&onboard(), &Plugins(Some(json!({})))),
        Offer::Unchecked
    );
    // Without the Codex entry the gateway is not asked.
    assert_eq!(
        offer_of(&removed(&[CODEX.to_owned()]), &Plugins(None)),
        Offer::Remove(vec![PROFILE.into()])
    );
    // A narrower profile: removing it would widen B's own agents' tools.
    for p in ["coding", "messaging", "minimal"] {
        let mut v = removed(&[CODEX.to_owned()]);
        v["tools"]["profile"] = json!(p);
        assert_eq!(offer_of(&v, &none_installed()), Offer::Nothing, "{p}");
    }
    // Anything else refused as well: the removable subset is named, the
    // rest is not offered.
    let mut v = onboard();
    v["plugins"]["entries"]["other"] = json!({"enabled": true});
    let Offer::Mixed { removable, others } = offer_of(&v, &none_installed()) else {
        panic!("mixed offer")
    };
    assert_eq!(removable, vec![CODEX.to_owned(), PROFILE.to_owned()]);
    assert_eq!(others, vec!["plugins.entries.other".to_owned()]);
    let mut v = onboard();
    v["tools"]["allow"] = json!(["exec"]);
    assert_eq!(
        offer_of(&v, &none_installed()),
        Offer::Mixed {
            removable: vec![CODEX.into(), PROFILE.into()],
            others: vec!["tools.allow".into()],
        }
    );
    // Nothing refused: nothing to offer.
    assert_eq!(
        offer_of(&removed(&both()), &none_installed()),
        Offer::Nothing
    );
}

const SKILLS: &str = "skills.install";

/// A fresh non-interactive `openclaw onboard` (2026.11.3, Codex not
/// installed): [`onboard`]'s settings, and `skills.install` exactly
/// `{"nodeManager": "npm"}` (`applyNonInteractiveSkillsConfig`) and the
/// `session-memory` hook on (`enableDefaultOnboardingInternalHooks`, which
/// the connector's write switches off).
fn non_interactive() -> Value {
    serde_json::from_str(include_str!(
        "../../../../tests/fixtures/openclaw-onboard-noninteractive.json"
    ))
    .unwrap()
}

/// Tess, 16 Dec: on a reviewed release the doctor refused the Codex entry
/// and `skills.install` of a non-interactive onboard, and nothing was
/// offered (the doctor said `openclaw config unset`, the terminal step
/// "nothing to remove"). What the check refuses there is now what is
/// offered, from the one list
/// ([`crate::lockdown::OPENCLAW_REMOVABLE_SETTINGS`]).
#[test]
fn a_non_interactive_onboard_is_offered_what_the_check_refuses() {
    use crate::lockdown::{GlobalToolsProfile, openclaw_kept_settings_problems};
    let root = non_interactive();
    for (profile, want) in [
        (
            GlobalToolsProfile::Accepted,
            vec![CODEX.to_owned(), SKILLS.to_owned()],
        ),
        (
            GlobalToolsProfile::Refused,
            vec![CODEX.to_owned(), SKILLS.to_owned(), PROFILE.to_owned()],
        ),
    ] {
        let kept = openclaw_kept_settings_problems(&root, AGENT, profile);
        assert_eq!(kept.settings, want, "{profile:?}");
        assert_eq!(
            run(offer(&none_installed(), &root, AGENT, profile)),
            Offer::Remove(want),
            "{profile:?}"
        );
    }
    // Codex installed: its own line, as before.
    assert_eq!(
        run(offer(
            &codex_installed_list(),
            &root,
            AGENT,
            GlobalToolsProfile::Accepted
        )),
        Offer::CodexInstalled
    );
    // skills.install alone, as onboard writes it, is offered alone.
    let mut v = non_interactive();
    v["plugins"]["entries"]
        .as_object_mut()
        .unwrap()
        .remove("codex");
    assert_eq!(
        run(offer(
            &Plugins(None),
            &v,
            AGENT,
            GlobalToolsProfile::Accepted
        )),
        Offer::Remove(vec![SKILLS.into()])
    );
    // Any other skills.install is B's own: refused, never offered.
    for other in [
        json!({"nodeManager": "pnpm"}),
        json!({"nodeManager": "npm", "preferBrew": false}),
        json!({"preferBrew": true}),
        json!({}),
        json!({"nodeManager": null}),
        json!("npm"),
    ] {
        let mut v = non_interactive();
        v["skills"]["install"] = other.clone();
        let kept = openclaw_kept_settings_problems(&v, AGENT, GlobalToolsProfile::Accepted);
        assert!(kept.settings.iter().any(|s| s == SKILLS), "{other}");
        assert_eq!(
            run(offer(
                &none_installed(),
                &v,
                AGENT,
                GlobalToolsProfile::Accepted
            )),
            Offer::Nothing,
            "{other}"
        );
    }
    // Removing it leaves nothing to refuse.
    let mut gone = non_interactive();
    gone["plugins"]["entries"]
        .as_object_mut()
        .unwrap()
        .remove("codex");
    gone.as_object_mut().unwrap().remove("skills");
    assert!(openclaw_kept_settings_problems(&gone, AGENT, GlobalToolsProfile::Accepted).is_empty());
}

/// Tess, 16 Dec (build of merge-train/158): her real `openclaw onboard
/// --auth-choice openrouter-api-key` (C84's fixture). Its OpenRouter
/// settings are accepted, so what is refused is what a plain onboard
/// leaves, and one press removes it all: the Codex entry and
/// `skills.install`, and `tools.profile` too when the global profile is
/// refused (a gateway whose version is not known, C70). When the gateway's
/// `plugins.list` does not answer, whether Codex is installed is unknown
/// and nothing is offered (#1516: no list, no button), as
/// [`Offer::Unchecked`]. That is the state her doctor showed (`openclaw
/// gateway call status` failed with `INVALID_REQUEST`), not a setting the
/// remover misses.
#[test]
fn an_openrouter_onboard_is_offered_what_the_check_refuses() {
    use crate::lockdown::{GlobalToolsProfile, openclaw_kept_settings_problems};
    let root: Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/openclaw-onboard-openrouter.json"
    ))
    .unwrap();
    assert_eq!(
        root["auth"]["profiles"]["openrouter:default"]["mode"],
        "api_key"
    );
    for (profile, want) in [
        (
            GlobalToolsProfile::Accepted,
            vec![CODEX.to_owned(), SKILLS.to_owned()],
        ),
        (
            GlobalToolsProfile::Refused,
            vec![CODEX.to_owned(), SKILLS.to_owned(), PROFILE.to_owned()],
        ),
    ] {
        let kept = openclaw_kept_settings_problems(&root, AGENT, profile);
        assert_eq!(kept.settings, want, "{profile:?}");
        assert_eq!(
            run(offer(&none_installed(), &root, AGENT, profile)),
            Offer::Remove(want),
            "{profile:?}"
        );
        // No answer from the gateway: Codex can't be ruled out, no button,
        // and the owner is told OpenClaw isn't answering (item 937).
        assert_eq!(
            run(offer(&Plugins(None), &root, AGENT, profile)),
            Offer::Unchecked,
            "{profile:?}"
        );
    }
    // What the patch removes is exactly those three; the OpenRouter login,
    // its plugin entry and the model aliases stay as they were.
    let patch = removal_patch(&[CODEX.to_owned(), SKILLS.to_owned(), PROFILE.to_owned()]);
    for kept in ["auth", "agents"] {
        assert!(patch.get(kept).is_none(), "{kept}: {patch}");
    }
    assert!(
        patch["plugins"]["entries"].get("openrouter").is_none(),
        "{patch}"
    );
}

/// Every setting on the one list is refused by the check alone in its
/// setup shape and then offered alone: nothing the remover may remove
/// passes the check, and nothing the list names lacks a way out.
#[test]
fn every_removable_setting_is_refused_and_offered_alone() {
    use crate::lockdown::{
        GlobalToolsProfile, OPENCLAW_REMOVABLE_SETTINGS, openclaw_kept_settings_problems,
    };
    // Nothing refused once all of them are gone.
    let mut base = non_interactive();
    base["plugins"]["entries"]
        .as_object_mut()
        .unwrap()
        .remove("codex");
    for k in ["skills", "tools"] {
        base.as_object_mut().unwrap().remove(k);
    }
    assert!(openclaw_kept_settings_problems(&base, AGENT, GlobalToolsProfile::Refused).is_empty());
    let mut names: Vec<&str> = Vec::new();
    for r in &OPENCLAW_REMOVABLE_SETTINGS {
        names.push(r.name);
        let mut v = base.clone();
        let (parent, last) = r.name.rsplit_once('.').unwrap();
        let mut at = &mut v;
        for p in parent.split('.') {
            at = at
                .as_object_mut()
                .unwrap()
                .entry(p)
                .or_insert_with(|| json!({}));
        }
        at[last] = (r.setup_value)();
        let kept = openclaw_kept_settings_problems(&v, AGENT, GlobalToolsProfile::Refused);
        assert_eq!(kept.settings, [r.name], "{}", r.name);
        assert_eq!(
            run(offer(
                &none_installed(),
                &v,
                AGENT,
                GlobalToolsProfile::Refused
            )),
            Offer::Remove(vec![r.name.to_owned()]),
            "{}",
            r.name
        );
    }
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "the list is sorted by name");
}

/// A mixed set (removable, a non-removable Codex entry and a
/// model setting) is `Offer::Mixed`, names what can be removed and gives
/// one exact `openclaw config unset <name>` line per remaining setting in
/// the agreed words. Single-no-removable and all-removable keep their behavior.
#[test]
fn a_mixed_set_is_offered_as_mixed_and_named_in_the_agreed_words() {
    use crate::lockdown::{GlobalToolsProfile, openclaw_kept_settings_problems};
    const MODEL: &str = "agents.defaults.models.openrouter/anthropic/claude-haiku-5.5";
    let mut v = non_interactive();
    // Codex refused in a shape that is not onboard's: not removable.
    v["plugins"]["entries"]["codex"] = json!({"enabled": true});
    // The model alias map is refused per entry once OpenClaw migrated it.
    v["meta"] = json!({"migrations": {"modelPolicyAllowlist": true}});
    v["agents"] =
        json!({"defaults": {"models": {"openrouter/anthropic/claude-haiku-5.5": {"alias": 1}}}});
    let kept = openclaw_kept_settings_problems(&v, AGENT, GlobalToolsProfile::Accepted);
    assert_eq!(kept.settings.len(), 3, "{:?}", kept.settings);
    assert!(kept.settings.iter().any(|s| s == CODEX));
    assert!(kept.settings.iter().any(|s| s == SKILLS));
    assert!(kept.settings.iter().any(|s| s == MODEL));
    let mixed_offer = run(offer(
        &none_installed(),
        &v,
        AGENT,
        GlobalToolsProfile::Accepted,
    ));
    let Offer::Mixed { removable, others } = mixed_offer else {
        panic!("expected mixed, got {mixed_offer:?}")
    };
    assert_eq!(removable, vec![SKILLS.to_owned()]);
    assert_eq!(others.len(), 2);
    assert!(others.iter().any(|s| s == CODEX), "{others:?}");
    assert!(others.iter().any(|s| s == MODEL), "{others:?}");

    // The terminal words, exactly: the header names the others, one
    // command line each, then the removable rest.
    let words = terminal_words::mixed(&removable, &others);
    let commands: String = others
        .iter()
        .map(|n| format!("\n  openclaw config unset {n}"))
        .collect();
    let expected = format!(
        "Batonly can't share your agent yet. It can't remove these OpenClaw settings for you: {}. Remove each one yourself:{commands}\nThis changes OpenClaw for all your agents, and Batonly keeps no copy of these, so note their values first. Then run this again, and Batonly can remove the rest: {}. Or share from a separate OpenClaw. Batonly hasn't changed anything.",
        others.join(", "),
        removable.join(", ")
    );
    assert_eq!(words, expected);
    assert!(words.contains(&format!("\n  openclaw config unset {CODEX}")));
    assert!(words.contains(&format!("\n  openclaw config unset {MODEL}")));
    assert!(words.contains("Batonly can remove the rest: skills.install."));

    // Real onboarding-like file (the OpenRouter onboard fixture): before
    // OpenClaw's allow-list migration the model map is refused whole, while
    // the Codex entry and skills.install are still offered.
    let root: Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/openclaw-onboard-openrouter.json"
    ))
    .unwrap();
    let mut root = root;
    root["meta"]["migrations"]["modelPolicyAllowlist"] = json!(false);
    let got = run(offer(
        &none_installed(),
        &root,
        AGENT,
        GlobalToolsProfile::Accepted,
    ));
    assert_eq!(
        got,
        Offer::Mixed {
            removable: vec![CODEX.into(), SKILLS.into()],
            others: vec!["agents.defaults.models".into()],
        }
    );

    // Single-no-removable: only non-removable settings, still `Nothing`.
    let mut only_other = non_interactive();
    only_other["plugins"]["entries"]["codex"] = json!({"enabled": true});
    only_other.as_object_mut().unwrap().remove("skills");
    let kept = openclaw_kept_settings_problems(&only_other, AGENT, GlobalToolsProfile::Accepted);
    assert_eq!(kept.settings, [CODEX]);
    assert_eq!(
        run(offer(
            &none_installed(),
            &only_other,
            AGENT,
            GlobalToolsProfile::Accepted
        )),
        Offer::Nothing
    );
}

#[test]
fn mixed_terminal_words_leave_out_unsafe_setting_names() {
    let words = terminal_words::mixed(
        &["skills.install".to_owned()],
        &[
            "tools.allow".to_owned(),
            "evil\u{1b}[31mname".to_owned(),
            "bad\nname".to_owned(),
        ],
    );
    assert!(words.contains("tools.allow"), "{words}");
    assert!(
        words.contains("\n  openclaw config unset tools.allow"),
        "{words}"
    );
    assert!(
        words.contains("Batonly can remove the rest: skills.install."),
        "{words}"
    );
    assert!(!words.contains("evil"), "{words}");
    assert!(!words.contains("bad\nname"), "{words}");
    assert!(!words.contains('\u{1b}'), "{words}");
}

/// Dee's words (16 Dec): the tools sentence whenever the tool profile is
/// among the settings; otherwise the leftover sentence, one or more.
#[test]
fn the_question_says_what_changes() {
    const COPY: &str = " Batonly keeps a copy of your OpenClaw settings first.";
    const TOOLS: &str = "While you share, your own OpenClaw agents lose the optional tools that plugins add. Batonly puts them back when you stop.";
    let q = |l: &[&str]| question(&l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
    let one = format!("It is left over from OpenClaw's setup, and nothing you use changes.{COPY}");
    let more =
        format!("They are left over from OpenClaw's setup, and nothing you use changes.{COPY}");
    for (l, title, message) in [
        (&[CODEX][..], "Remove this OpenClaw setting?", one.clone()),
        (&[SKILLS][..], "Remove this OpenClaw setting?", one),
        (
            &[PROFILE][..],
            "Remove this OpenClaw setting?",
            format!("{TOOLS}{COPY}"),
        ),
        (
            &[CODEX, SKILLS][..],
            "Remove these OpenClaw settings?",
            more,
        ),
        (
            &[CODEX, PROFILE][..],
            "Remove these OpenClaw settings?",
            format!("{TOOLS}{COPY}"),
        ),
        (
            &[CODEX, SKILLS, PROFILE][..],
            "Remove these OpenClaw settings?",
            format!("{TOOLS}{COPY}"),
        ),
    ] {
        let got = q(l);
        assert_eq!(
            (got.title, got.message.as_str()),
            (title, message.as_str()),
            "{l:?}"
        );
    }
}

/// Codex installed is the program, never the entry (#1516, Randy's
/// rulings): which `plugins.list` records count.
#[test]
fn codex_installed_is_the_program() {
    let offer_of = |root: &Value, c: &Plugins| {
        run(offer(
            c,
            root,
            AGENT,
            crate::lockdown::GlobalToolsProfile::Refused,
        ))
    };
    // Codex installed but switched off: still the program, its line alone.
    let off = Plugins(Some(json!({"plugins": [
        {"id": "codex", "origin": "global", "enabled": false, "runtime": {"state": "disabled"}},
    ]})));
    assert_eq!(offer_of(&onboard(), &off), Offer::CodexInstalled);
    // No origin: not known to come with OpenClaw, counted as installed.
    let unknown = Plugins(Some(
        json!({"plugins": [{"id": "codex", "enabled": false}]}),
    ));
    assert_eq!(offer_of(&onboard(), &unknown), Offer::CodexInstalled);
    // A bundled `codex` record, on or off, is not the program installed:
    // no Codex line, the button (#1516).
    for enabled in [true, false] {
        let bundled = Plugins(Some(json!({"plugins": [
            {"id": "codex", "origin": "bundled", "enabled": enabled},
        ]})));
        assert_eq!(
            offer_of(&onboard(), &bundled),
            Offer::Remove(vec![CODEX.into(), PROFILE.into()]),
            "{enabled}"
        );
    }
    // OpenClaw's own record of the official Codex plugin, not installed
    // (as 2026.11.3's plugins.list shows it once its catalog refreshed):
    // the one exception, not the program: no Codex line, the button.
    assert_eq!(
        offer_of(&onboard(), &list(&[catalog()])),
        Offer::Remove(vec![CODEX.into(), PROFILE.into()])
    );
    // Not known (no gateway answer, no list): no button.
    assert_eq!(offer_of(&onboard(), &Plugins(None)), Offer::Unchecked);
    // A real install (on, or switched off) counts.
    for installed in [
        json!({"id": "codex", "origin": "global", "installed": true, "enabled": true, "state": "enabled"}),
        json!({"id": "codex", "origin": "global", "installed": true, "enabled": false, "state": "disabled", "runtime": {"state": "disabled"}}),
    ] {
        assert_eq!(
            offer_of(&onboard(), &list(std::slice::from_ref(&installed))),
            Offer::CodexInstalled,
            "{installed}"
        );
    }
    // Two records for codex that disagree: installed (fails closed).
    for other in [
        json!({"id": "codex", "origin": "global", "enabled": true}),
        json!({"id": "codex", "origin": "official", "installed": true, "enabled": false, "state": "disabled"}),
    ] {
        assert_eq!(
            offer_of(&onboard(), &list(&[catalog(), other.clone()])),
            Offer::CodexInstalled,
            "{other}"
        );
    }
    assert_eq!(
        codex_installed_in(&json!({"plugins": [catalog(), catalog()]})),
        Ok(false)
    );
    for (doc, r) in odd_catalog_records() {
        assert_eq!(
            offer_of(&onboard(), &list(std::slice::from_ref(&r))),
            Offer::CodexInstalled,
            "{doc}: {r}"
        );
    }
}

#[cfg(unix)]
mod cli {
    use super::*;
    use crate::config_backup::Store;
    use crate::runtime::openclaw::CliControl;

    const NO_CODEX: &str = r#"{"plugins":[{"id":"anthropic","origin":"bundled","enabled":true}]}"#;

    struct Rig {
        dir: tempfile::TempDir,
        file: std::path::PathBuf,
        record: std::path::PathBuf,
        store: Store,
    }

    fn rig() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("openclaw.json");
        std::fs::write(&file, onboard_text()).unwrap();
        let store = Store::open(&dir.path().join("data")).unwrap();
        let record = dir.path().join(RECORD_FILE);
        Rig {
            dir,
            file,
            record,
            store,
        }
    }

    impl Rig {
        /// A fake `openclaw`: `--version` names the reviewed release,
        /// `gateway call` answers `plugins` (so the gateway names no
        /// version, and B's global `tools.profile` stays refused, C70);
        /// anything else (the config patch) runs `body` (`$FILE` is the
        /// config).
        fn control(&self, plugins: &str, body: &str) -> CliControl {
            let p = self.dir.path().join(format!("openclaw-{}", self.n()));
            crate::runtime::hermes::write_test_executable(
                &p,
                &format!(
                    "#!/bin/sh\nFILE='{}'\nBACKUPS='{}'\nif [ \"$1\" = --version ]; then echo 'OpenClaw 2026.11.3'; exit 0; fi\nif [ \"$1\" = gateway ]; then echo '{plugins}'; exit 0; fi\ncat >/dev/null\n{body}\n",
                    self.file.display(),
                    self.dir
                        .path()
                        .join("data/connector/config-backups/files")
                        .display()
                ),
            );
            let mut c = CliControl::new(p, Vec::new());
            c.patch_timeout = std::time::Duration::from_secs(30);
            c.call_timeout = std::time::Duration::from_secs(30);
            // As `daemon::openclaw_defaults` builds it: the removal takes
            // its own backup.
            c.unbacked_writes = true;
            c
        }
        fn n(&self) -> usize {
            std::fs::read_dir(self.dir.path()).unwrap().count()
        }
        /// A file holding `v`, for the fake to copy over the config.
        fn staged(&self, v: &Value) -> std::path::PathBuf {
            let p = self.dir.path().join(format!("staged-{}.json", self.n()));
            std::fs::write(&p, serde_json::to_string_pretty(v).unwrap()).unwrap();
            p
        }
        async fn remove(
            &self,
            c: &CliControl,
            expected: &[String],
        ) -> Result<Removal, RemoveDefaultsError> {
            remove(c, &self.store, &self.file, AGENT, expected, &self.record).await
        }
        fn copy(&self, id: &str) -> String {
            let b = self.store.get(id).unwrap();
            std::fs::read_to_string(self.store.copy_of(&b).unwrap()).unwrap()
        }
    }

    /// Exactly what is offered: removed in one patch, after a backup of the
    /// file as it was, and the record holds each with its value.
    #[tokio::test]
    async fn the_settings_are_removed_after_a_backup_and_recorded() {
        let r = rig();
        let after = r.staged(&removed(&both()));
        // The fake refuses to write unless the backup is already there.
        let c = r.control(
            NO_CODEX,
            &format!(
                "ls \"$BACKUPS\"/*.json >/dev/null 2>&1 || exit 7\ncp '{}' \"$FILE\"\necho '{{}}'",
                after.display()
            ),
        );
        let done = r.remove(&c, &both()).await.unwrap();
        let now: Value = json5::from_str(&std::fs::read_to_string(&r.file).unwrap()).unwrap();
        assert_eq!(now, removed(&both()));
        assert!(
            crate::lockdown::openclaw_kept_settings_problems(
                &now,
                AGENT,
                crate::lockdown::GlobalToolsProfile::Refused
            )
            .is_empty(),
            "nothing left to refuse"
        );
        // The backup is the file as it was, byte for byte, owner-only.
        assert_eq!(r.copy(&done.backup), onboard_text());
        assert!(
            r.store
                .get(&done.backup)
                .unwrap()
                .reason
                .starts_with(REASON)
        );
        // The record: exactly what was removed, with its values.
        let rec = read_record(&r.record).unwrap();
        assert_eq!(rec.version, 1);
        assert_eq!(rec.removals, std::slice::from_ref(&done));
        assert_eq!(done.config_path, r.file);
        let names: Vec<&str> = done.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, [CODEX, PROFILE]);
        for e in &done.entries {
            assert_eq!(Some(&e.value), at(&onboard(), &e.name), "{}", e.name);
        }
        assert_eq!(done.entries[1].value, json!("full"));
        assert!(done.removed_at_ms > 0);
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &std::fs::metadata(&r.record).unwrap().permissions(),
        );
        assert_eq!(mode & 0o777, 0o600, "the record is owner-only");
        // A second removal (after OpenClaw put the profile back) is added.
        std::fs::write(
            &r.file,
            serde_json::to_string(&removed(&[CODEX.to_owned()])).unwrap(),
        )
        .unwrap();
        let after = r.staged(&removed(&both()));
        let c = r.control(
            NO_CODEX,
            &format!("cp '{}' \"$FILE\"\necho '{{}}'", after.display()),
        );
        r.remove(&c, &[PROFILE.to_owned()]).await.unwrap();
        assert_eq!(read_record(&r.record).unwrap().removals.len(), 2);
    }

    /// A mixed config (removable Codex entry and profile, plus a
    /// non-removable model setting) removes only the removable subset, leaves
    /// the model setting untouched, and records exactly what it removed.
    #[tokio::test]
    async fn a_mixed_set_removes_only_the_removable_subset() {
        const MODEL: &str = "agents.defaults.models.openrouter/anthropic/claude-haiku-5.5";
        let r = rig();
        let mut mixed = onboard();
        mixed["meta"] = json!({"migrations": {"modelPolicyAllowlist": true}});
        mixed["agents"] = json!({"defaults": {"models": {
            "openrouter/anthropic/claude-haiku-5.5": {"alias": 1}
        }}});
        std::fs::write(&r.file, serde_json::to_string_pretty(&mixed).unwrap()).unwrap();
        let kept = crate::lockdown::openclaw_kept_settings_problems(
            &mixed,
            AGENT,
            crate::lockdown::GlobalToolsProfile::Refused,
        );
        assert_eq!(
            kept.settings,
            [CODEX, MODEL, PROFILE],
            "{:?}",
            kept.settings
        );
        let offer = offer(
            &Plugins(Some(
                json!({"plugins":[{"id":"anthropic","origin":"bundled","enabled":true}]}),
            )),
            &mixed,
            AGENT,
            crate::lockdown::GlobalToolsProfile::Refused,
        )
        .await;
        assert_eq!(
            offer,
            Offer::Mixed {
                removable: vec![CODEX.into(), PROFILE.into()],
                others: vec![MODEL.into()],
            }
        );
        let mut after = mixed.clone();
        after["plugins"]["entries"]
            .as_object_mut()
            .unwrap()
            .remove("codex");
        after["tools"].as_object_mut().unwrap().remove("profile");
        let staged = r.staged(&after);
        let c = r.control(
            NO_CODEX,
            &format!("cp '{}' \"$FILE\"\necho '{{}}'", staged.display()),
        );
        // Asking for only one of the two removable settings is a change.
        assert_eq!(
            r.remove(&c, &[PROFILE.to_owned()]).await.unwrap_err(),
            RemoveDefaultsError::Changed
        );
        let done = r
            .remove(&c, &[CODEX.to_owned(), PROFILE.to_owned()])
            .await
            .unwrap();
        let now: Value = serde_json::from_str(&std::fs::read_to_string(&r.file).unwrap()).unwrap();
        assert_eq!(now, after, "the model setting stays untouched");
        let names: Vec<&str> = done.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, [CODEX, PROFILE]);
        assert_eq!(
            r.copy(&done.backup),
            serde_json::to_string_pretty(&mixed).unwrap()
        );
    }

    /// The command fails after writing something: the file is put back byte
    /// for byte and no record is written.
    #[tokio::test]
    async fn a_failed_command_leaves_the_file_as_it_was_and_no_record() {
        let r = rig();
        let c = r.control(NO_CODEX, "printf '{\"half\": ' > \"$FILE\"\nexit 1");
        let e = r.remove(&c, &both()).await.unwrap_err();
        assert!(matches!(e, RemoveDefaultsError::Failed(_)), "{e}");
        assert_eq!(std::fs::read_to_string(&r.file).unwrap(), onboard_text());
        assert!(!r.record.exists());
    }

    /// A command that changes more than the named settings is undone.
    #[tokio::test]
    async fn a_command_that_changes_more_is_undone() {
        let r = rig();
        let mut more = removed(&both());
        more["gateway"]["bind"] = json!("lan");
        let after = r.staged(&more);
        let c = r.control(
            NO_CODEX,
            &format!("cp '{}' \"$FILE\"\necho '{{}}'", after.display()),
        );
        let e = r.remove(&c, &both()).await.unwrap_err();
        assert!(
            matches!(&e, RemoveDefaultsError::Failed(m) if m.contains("more than")),
            "{e}"
        );
        assert_eq!(std::fs::read_to_string(&r.file).unwrap(), onboard_text());
        assert!(!r.record.exists());
    }

    /// A command that leaves a setting: undone, no record.
    #[tokio::test]
    async fn a_setting_left_behind_undoes_the_removal() {
        let r = rig();
        let after = r.staged(&removed(&[PROFILE.to_owned()]));
        let c = r.control(
            NO_CODEX,
            &format!("cp '{}' \"$FILE\"\necho '{{}}'", after.display()),
        );
        let e = r.remove(&c, &both()).await.unwrap_err();
        assert!(
            matches!(&e, RemoveDefaultsError::Failed(m) if m.contains("still has")),
            "{e}"
        );
        assert_eq!(std::fs::read_to_string(&r.file).unwrap(), onboard_text());
        assert!(!r.record.exists());
    }

    /// The record can't be written: the removal is undone (one step).
    #[tokio::test]
    async fn a_record_that_cannot_be_written_undoes_the_removal() {
        let r = rig();
        std::fs::create_dir(&r.record).unwrap();
        let after = r.staged(&removed(&both()));
        let c = r.control(
            NO_CODEX,
            &format!("cp '{}' \"$FILE\"\necho '{{}}'", after.display()),
        );
        let e = r.remove(&c, &both()).await.unwrap_err();
        assert!(matches!(e, RemoveDefaultsError::Failed(_)), "{e}");
        assert_eq!(std::fs::read_to_string(&r.file).unwrap(), onboard_text());
        assert!(r.record.is_dir(), "no record file was made");
    }

    /// Not what the question named (another setting refused too, a
    /// different list, Codex installed meanwhile): nothing runs, nothing
    /// changes.
    #[tokio::test]
    async fn a_list_that_is_not_the_one_asked_about_runs_nothing() {
        let r = rig();
        let ran = r.dir.path().join("ran");
        let body = format!("touch '{}'\necho '{{}}'", ran.display());
        let c = r.control(NO_CODEX, &body);
        let e = r.remove(&c, &[PROFILE.to_owned()]).await.unwrap_err();
        assert_eq!(e, RemoveDefaultsError::Changed);
        let codex = r.control(
            r#"{"plugins":[{"id":"codex","origin":"global","enabled":true}]}"#,
            &body,
        );
        let e = r.remove(&codex, &both()).await.unwrap_err();
        assert_eq!(e, RemoveDefaultsError::Changed);
        let mut more = onboard();
        more["plugins"]["entries"]["other"] = json!({"enabled": true});
        let text = serde_json::to_string(&more).unwrap();
        std::fs::write(&r.file, &text).unwrap();
        let e = r.remove(&c, &both()).await.unwrap_err();
        assert_eq!(e, RemoveDefaultsError::Changed);
        assert!(!ran.exists());
        assert_eq!(std::fs::read_to_string(&r.file).unwrap(), text);
        assert!(!r.record.exists());
    }

    /// Putting the file back from the removal's backup: byte for byte; only
    /// a removal's backup of this file is taken.
    #[tokio::test]
    async fn the_restore_puts_back_the_removals_copy() {
        let r = rig();
        let after = r.staged(&removed(&both()));
        let c = r.control(
            NO_CODEX,
            &format!("cp '{}' \"$FILE\"\necho '{{}}'", after.display()),
        );
        let done = r.remove(&c, &both()).await.unwrap();
        // A removal that worked: its copy is never put back (every write
        // since would be lost).
        std::fs::write(&r.file, "{\"broken\": ").unwrap();
        assert_eq!(
            restore(&r.store, &r.file, &done.backup),
            Err(RestoreError::NotOurs)
        );
        assert_eq!(std::fs::read_to_string(&r.file).unwrap(), "{\"broken\": ");
        // Another file, an unknown ID, a backup taken for another reason.
        let other = r.dir.path().join("other.json");
        std::fs::write(&other, "{}").unwrap();
        assert_eq!(
            restore(&r.store, &other, &done.backup),
            Err(RestoreError::NotOurs)
        );
        assert_eq!(
            restore(&r.store, &r.file, "nope"),
            Err(RestoreError::NotOurs)
        );
        let b = r.store.take_always(&r.file, "config patch: x").unwrap();
        assert_eq!(
            restore(&r.store, &r.file, &b.id),
            Err(RestoreError::NotOurs)
        );
    }

    /// The command breaks the file and leaves its folder unwritable: the
    /// file can't be put back, and the error names the backup taken first,
    /// which the restore then puts back byte for byte (twice is the same),
    /// and only while it is the file's newest backup.
    #[tokio::test]
    async fn a_file_that_cannot_be_put_back_names_its_backup() {
        use std::os::unix::fs::PermissionsExt as _;
        let mut r = rig();
        let sub = r.dir.path().join("oc");
        std::fs::create_dir(&sub).unwrap();
        r.file = sub.join("openclaw.json");
        std::fs::write(&r.file, onboard_text()).unwrap();
        let c = r.control(
            NO_CODEX,
            &format!(
                "printf '{{\"half\": ' > \"$FILE\"\nchmod 500 '{}'\nexit 1",
                sub.display()
            ),
        );
        let e = r.remove(&c, &both()).await.unwrap_err();
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
        let RemoveDefaultsError::NotRestored { backup, .. } = e else {
            panic!("{e}")
        };
        assert!(!r.record.exists());
        assert_ne!(std::fs::read_to_string(&r.file).unwrap(), onboard_text());
        assert_eq!(r.copy(&backup), onboard_text());
        restore(&r.store, &r.file, &backup).unwrap();
        assert_eq!(std::fs::read_to_string(&r.file).unwrap(), onboard_text());
        restore(&r.store, &r.file, &backup).unwrap();
        r.store.take_always(&r.file, "config patch: x").unwrap();
        assert_eq!(
            restore(&r.store, &r.file, &backup),
            Err(RestoreError::NotOurs)
        );
    }

    /// While a connector runs on the data folder, nothing is written.
    #[tokio::test]
    async fn nothing_is_removed_while_a_connector_runs() {
        let r = rig();
        let c = r.control(NO_CODEX, "exit 7");
        let _running = r.store.connector_lock().unwrap();
        let e = r.remove(&c, &both()).await.unwrap_err();
        assert!(
            matches!(&e, RemoveDefaultsError::Failed(m) if m.contains("running")),
            "{e}"
        );
        assert_eq!(std::fs::read_to_string(&r.file).unwrap(), onboard_text());
        assert!(r.store.list().unwrap().is_empty(), "no backup either");
    }

    /// A config reached through a symbolic link (a dotfile manager's) is
    /// put back in the file it points to; the link stays a link.
    #[tokio::test]
    async fn a_linked_config_is_put_back_through_its_link() {
        let mut r = rig();
        let real = r.dir.path().join("real-openclaw.json");
        std::fs::write(&real, onboard_text()).unwrap();
        let link = r.dir.path().join("linked.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        r.file = link;
        let mut more = removed(&both());
        more["gateway"]["bind"] = json!("lan");
        let after = r.staged(&more);
        let c = r.control(
            NO_CODEX,
            &format!("cp '{}' \"$FILE\"\necho '{{}}'", after.display()),
        );
        let e = r.remove(&c, &both()).await.unwrap_err();
        assert!(matches!(&e, RemoveDefaultsError::Failed(_)), "{e}");
        assert!(
            std::fs::symlink_metadata(&r.file)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_to_string(&real).unwrap(), onboard_text());
    }

    /// Batonly may not write beside the file: the restore says so, with
    /// where the copy is.
    #[tokio::test]
    async fn a_restore_that_may_not_write_says_so() {
        use std::os::unix::fs::PermissionsExt as _;
        let r = rig();
        let after = r.staged(&removed(&both()));
        let c = r.control(
            NO_CODEX,
            &format!("cp '{}' \"$FILE\"\necho '{{}}'", after.display()),
        );
        let done = r.remove(&c, &both()).await.unwrap();
        let sub = r.dir.path().join("locked");
        std::fs::create_dir(&sub).unwrap();
        let file = sub.join("openclaw.json");
        std::fs::write(&file, "{}").unwrap();
        // The removal's backup, as if of this file.
        let b = r.store.take_always(&file, &format!("{REASON}: x")).unwrap();
        std::fs::write(&file, "{\"changed\": 1}").unwrap();
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o500)).unwrap();
        let e = restore(&r.store, &file, &b.id);
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
        let copy = r.store.copy_of(&r.store.get(&b.id).unwrap()).unwrap();
        assert_eq!(e, Err(RestoreError::NotAllowed { copy }));
        let _ = done;
    }

    /// C61: after the owner's "Remove" worked, the yes is remembered by
    /// value; at the next start the same settings go with no question. A
    /// value that differs, or no yes at all ("Cancel" is never written),
    /// removes nothing.
    #[tokio::test]
    async fn a_remembered_yes_removes_the_same_settings_by_itself() {
        let r = rig();
        let codex_only = vec![CODEX.to_owned()];
        // Only the codex entry is left to remove (the owner's profile is
        // their own business here: none in the file).
        std::fs::write(
            &r.file,
            serde_json::to_string(&removed(&[PROFILE.to_owned()])).unwrap(),
        )
        .unwrap();
        let start = std::fs::read_to_string(&r.file).unwrap();
        let after = r.staged(&removed(&both()));
        let c = r.control(
            NO_CODEX,
            &format!("cp '{}' \"$FILE\"\necho '{{}}'", after.display()),
        );
        // No yes yet ("Cancel" leaves none): nothing happens.
        assert_eq!(
            remove_remembered_held(&c, &r.store, &r.file, AGENT, &r.record)
                .await
                .unwrap(),
            None
        );
        assert_eq!(std::fs::read_to_string(&r.file).unwrap(), start);
        // The owner presses "Remove": remembered, with the value.
        r.remove(&c, &codex_only).await.unwrap();
        let yes = read_yes(&r.record);
        assert_eq!(yes.entries.len(), 1);
        assert_eq!(yes.entries[0].name, CODEX);
        assert_eq!(Some(&yes.entries[0].value), at(&onboard(), CODEX));
        // Sharing stopped and it came back: removed with no question.
        std::fs::write(&r.file, &start).unwrap();
        let done = remove_remembered_held(&c, &r.store, &r.file, AGENT, &r.record)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(done.entries[0].name, CODEX);
        assert!(
            at(
                &json5::from_str::<Value>(&std::fs::read_to_string(&r.file).unwrap()).unwrap(),
                CODEX
            )
            .is_none()
        );
        // A value that differs: the button and its question show again.
        let mut other = removed(&[PROFILE.to_owned()]);
        other["plugins"]["entries"]["codex"] =
            json!({"config": {"sessionCatalog": {"enabled": true}}});
        assert!(!yes_covers(&yes, &other, &codex_only));
        let mut odd = removed(&[PROFILE.to_owned()]);
        // Onboard's shape with a different value is no longer removable at
        // all; the yes still never covers it.
        odd["plugins"]["entries"]["codex"]["config"]["sessionCatalog"]["enabled"] = json!(true);
        assert!(!yes_covers(&yes, &odd, &codex_only));
    }

    /// C70: the tool profile is never removed by itself while a version is
    /// unknown (here the gateway names none), even with a remembered yes.
    #[tokio::test]
    async fn a_remembered_yes_never_removes_the_profile_on_an_unknown_version() {
        let r = rig();
        let yes = RememberedYes {
            version: 1,
            entries: vec![
                RemovedEntry {
                    name: CODEX.into(),
                    value: at(&onboard(), CODEX).unwrap().clone(),
                },
                RemovedEntry {
                    name: PROFILE.into(),
                    value: json!("full"),
                },
            ],
        };
        std::fs::write(yes_path(&r.record), serde_json::to_vec(&yes).unwrap()).unwrap();
        assert!(yes_covers(&yes, &onboard(), &both()));
        let ran = r.dir.path().join("ran");
        let c = r.control(NO_CODEX, &format!("touch '{}'\necho '{{}}'", ran.display()));
        assert_eq!(
            remove_remembered_held(&c, &r.store, &r.file, AGENT, &r.record)
                .await
                .unwrap(),
            None
        );
        assert!(!ran.exists());
        assert_eq!(std::fs::read_to_string(&r.file).unwrap(), onboard_text());
    }

    /// C61's seam for the sharing screen (C13 passes it to
    /// `sharingChangesLine`): true only while a removal of the tool profile
    /// from this config is recorded and not put back.
    #[tokio::test]
    async fn the_screen_learns_whether_the_tool_profile_was_really_removed() {
        let r = rig();
        assert!(!tool_profile_removed(&r.record, &r.file));
        let after = r.staged(&removed(&both()));
        let c = r.control(
            NO_CODEX,
            &format!("cp '{}' \"$FILE\"\necho '{{}}'", after.display()),
        );
        r.remove(&c, &both()).await.unwrap();
        assert!(tool_profile_removed(&r.record, &r.file));
        assert!(!tool_profile_removed(
            &r.record,
            &r.dir.path().join("other.json")
        ));
        // Codex alone: the tool profile was not removed.
        let mut rec = read_record(&r.record).unwrap();
        rec.removals[0].entries.retain(|e| e.name == CODEX);
        std::fs::write(&r.record, serde_json::to_vec(&rec).unwrap()).unwrap();
        assert!(!tool_profile_removed(&r.record, &r.file));
        // Put back (the record emptied): false again.
        std::fs::remove_file(&r.record).unwrap();
        assert!(!tool_profile_removed(&r.record, &r.file));
    }
}
