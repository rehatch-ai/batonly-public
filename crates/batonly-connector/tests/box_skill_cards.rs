//! Phase 3 box setup's switched-on skill -> connector owner-skills store ->
//! Offer screen rows / view -> Agent Card (the friend's card payload) with
//! its card sentence and file switch on.
//!
//! The canonical box data folder is seeded the way box setup writes it:
//! `box-setup.json`, `skills-switches/claude-code.json` with the switched-on
//! name, and `switched-on/claude-code/<skill>/SKILL.md` (no card.md file; a
//! card is drafted from the skill name). The connector is configured with
//! only the template's `general` skill; startup must sync the box skill and
//! add it to the agent's skills without losing `general`.

#![allow(
    clippy::missing_panics_doc,
    clippy::too_many_lines,
    clippy::assert_is_empty
)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use batonly_connector::box_paths::box_data_dir_in;
use batonly_connector::cards::CARD_FILE_BYTES;
use batonly_connector::daemon::card::{CardInput, build_unsigned};
use batonly_connector::daemon::config::{load_all_shared_skills, skill_runs_in};
use batonly_connector::daemon::{ConnectorConfig, owner_skills_at_start_with_box, pair_invite};
use batonly_connector::owner_skills::{self, Offer, RootKind};
use batonly_connector::runtime::{FileLimits, fake::openclaw_like};
use batonly_connector::shared_skills;
use batonly_core::grant::Grant;
use batonly_core::types::{Mode, Timestamp};
use serde_json::{Value, json};

const SKILL: &str = "x15-note-report";
const DESCRIPTION: &str = "Read an attached note and write a one-line report";
const SKILL_MD: &str = "---\nname: x15-note-report\ndescription: Read an attached note and write a one-line report\n---\nRead the attached note and write report.txt with a one-line summary of it. Then say in your answer what you wrote.\n";

fn tighten(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let Ok(meta) = fs::symlink_metadata(path) else {
            return;
        };
        if meta.file_type().is_symlink() {
            return;
        }
        let mode = if meta.is_dir() || meta.permissions().mode() & 0o111 != 0 {
            0o755
        } else {
            0o600
        };
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
        if meta.is_dir()
            && let Ok(entries) = fs::read_dir(path)
        {
            for entry in entries.flatten() {
                tighten(&entry.path());
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    provider: PathBuf,
    cdir: PathBuf,
    box_root: PathBuf,
}

fn fixture(enabled: bool) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let box_root = home.join(".config/batonly");
    let provider = home.join(".config/batonly-provider");
    let cdir = provider.join("connector");
    fs::create_dir_all(&cdir).unwrap();
    fs::create_dir_all(box_root.join("sharing/claude-code/owner")).unwrap();
    fs::create_dir_all(box_root.join("switched-on/claude-code")).unwrap();
    fs::create_dir_all(box_root.join("skills-switches")).unwrap();
    let skill_dir = box_root.join("switched-on/claude-code").join(SKILL);
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(skill_dir.join("SKILL.md"), SKILL_MD).unwrap();
    fs::write(
        box_root.join("skills-switches/claude-code.json"),
        serde_json::to_vec_pretty(&json!({
            "version": 1,
            "agent": "claude-code",
            "enabled": if enabled { vec![SKILL] } else { vec![] }
        }))
        .unwrap(),
    )
    .unwrap();
    let program = home.join("bin/claude");
    fs::create_dir_all(program.parent().unwrap()).unwrap();
    fs::write(&program, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::write(
        box_root.join("box-setup.json"),
        serde_json::to_vec_pretty(&json!({
            "version": 1,
            "completed": true,
            "agent": "claude-code",
            "agent_version": "2.1.358",
            "program": program.to_string_lossy(),
        }))
        .unwrap(),
    )
    .unwrap();
    tighten(&home);
    Fixture {
        _dir: dir,
        home,
        provider,
        cdir,
        box_root,
    }
}

fn config(f: &Fixture) -> ConnectorConfig {
    let text = "[runtime]\nkind = \"boxed\"\n\n[[agents]]\nid = \"research\"\nname = \"Research\"\ndescription = \"\"\nskills = [{ id = \"general\", name = \"General\", description = \"Any task: the agent may use every tool it has\" }]\n";
    fs::write(f.cdir.join("connector.toml"), text).unwrap();
    ConnectorConfig::parse(text).unwrap()
}

fn grant() -> Grant {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/protocol/examples/grant.valid.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    v["agents"][0]["skills"][SKILL] = json!("auto");
    serde_json::from_value(v).unwrap()
}

#[test]
fn a_box_switched_on_skill_is_an_offered_card_in_offer_and_friend_payload() {
    let f = fixture(true);
    let resolved = box_data_dir_in(&f.provider, None, Some(&f.home)).unwrap();
    assert_eq!(resolved, std::fs::canonicalize(&f.box_root).unwrap());
    let mut cfg = config(&f);
    let setup = owner_skills_at_start_with_box(&mut cfg, &f.cdir, Some(&resolved))
        .expect("boxed runtime has owner skills");
    let agent = &cfg.agents[0];

    // The template's general skill stays, and the box skill is added with
    // its readable name and its SKILL.md description.
    let ids: Vec<&str> = agent.skills.iter().map(|s| s.id.as_str()).collect();
    assert!(ids.contains(&"general"), "general remains: {ids:?}");
    assert!(ids.contains(&SKILL), "box skill listed: {ids:?}");
    let spec = agent.skills.iter().find(|s| s.id == SKILL).unwrap();
    assert_eq!(spec.label().name, "X15 note report");
    assert_eq!(spec.description.as_deref(), Some(DESCRIPTION));

    // Offer screen data: the root lists the box switched-on folder and the
    // row is switched on.
    assert!(
        setup
            .roots
            .iter()
            .any(|r| r.kind == RootKind::BoxSwitchedOn)
    );
    let rows = owner_skills::rows(&f.cdir, &setup.roots, "research").unwrap();
    let row = rows.iter().find(|r| r.name == SKILL).expect("skill row");
    assert_eq!(row.offer, Offer::Offerable);
    assert!(row.on);
    assert_eq!(row.description.as_deref(), Some(DESCRIPTION));

    // Owner view: approved, and the card's file switch is on to start.
    let view = owner_skills::view(&f.cdir, "research").unwrap();
    assert!(view.on.contains(SKILL));
    let setting = view
        .cards
        .as_ref()
        .and_then(|c| c.get(SKILL))
        .expect("card setting");
    assert!(setting.files, "card accepts a file");

    // Admission: approved_skills offers it automatically for a new link,
    // and shared_skills loads it.
    let approved = shared_skills::approved(&f.cdir, "research").unwrap();
    assert_eq!(approved.names(), vec![SKILL.to_owned()]);
    assert!(approved.withdrawn.is_empty());
    let (auto, unreadable) = pair_invite::approved_skills(&f.provider, &cfg.agents, &[]);
    assert!(unreadable.is_empty(), "{unreadable:?}");
    assert!(auto.contains(SKILL));
    let loaded = load_all_shared_skills(&cfg, &f.cdir).unwrap();
    assert!(loaded["research"].iter().any(|s| s.name == SKILL));
    let full_runs = skill_runs_in(&cfg, &f.cdir, &loaded).unwrap();
    let runs = full_runs.get("research").unwrap();
    assert_eq!(runs.get(SKILL), Some(&vec!["chat".to_owned()]));

    // Friend payload: the Agent Card carries the skill with its card text
    // and file cap; the card path uses this skill id.
    let g = grant();
    let caps = openclaw_like();
    let files = FileLimits {
        max_file_bytes: 1024 * 1024,
        max_total_bytes: None,
        media_types: Vec::new(),
        turn_bytes: None,
    };
    let card = build_unsigned(&CardInput {
        agent,
        grant: &g,
        card_revision: 1,
        issued_at: Timestamp::now(),
        offered_modes: &[Mode::BHosts],
        runtime_kind: "boxed",
        capabilities: &caps,
        files: Some(&files),
        skill_runs_in: Some(runs),
        own_device: false,
        copy: None,
        mode3: None,
        starter_used: None,
        lookups: false,
        cards: view.cards.as_ref(),
    })
    .unwrap();
    let skills = card["skills"].as_array().unwrap();
    assert!(
        skills.iter().any(|s| s["id"] == SKILL
            && s["name"] == "X15 note report"
            && s["description"] == DESCRIPTION),
        "card skills: {skills:?}"
    );
    let params = &card["capabilities"]["extensions"][0]["params"];
    assert_eq!(params["cards"], json!({"lookups": false}));
    assert_eq!(
        params["skills"][SKILL]["card"],
        json!({
            "sentence": [{"text": "X15 note report: "}, {"gap": "what you need"}],
            "files": true,
        })
    );
    assert_eq!(params["skills"][SKILL]["runs_in"], json!(["chat"]));
    assert_eq!(params["limits"]["accepts_files"], json!(true));
    assert_eq!(params["limits"]["max_file_bytes"], json!(CARD_FILE_BYTES));
    assert_eq!(
        params["limits"]["max_total_file_bytes"],
        json!(CARD_FILE_BYTES)
    );
}

#[test]
fn a_switched_off_box_skill_is_removed_from_the_owner_store() {
    let f = fixture(true);
    let mut cfg = config(&f);
    owner_skills_at_start_with_box(&mut cfg, &f.cdir, Some(&f.box_root)).unwrap();
    assert!(
        owner_skills::view(&f.cdir, "research")
            .unwrap()
            .on
            .contains(SKILL)
    );

    // Box setup switches it off and rebuilds driven/empty switched-on folder.
    fs::remove_dir_all(f.box_root.join("switched-on/claude-code").join(SKILL)).unwrap();
    fs::write(
        f.box_root.join("skills-switches/claude-code.json"),
        serde_json::to_vec_pretty(&json!({
            "version": 1,
            "agent": "claude-code",
            "enabled": []
        }))
        .unwrap(),
    )
    .unwrap();
    tighten(&f.box_root);
    let mut cfg = config(&f);
    owner_skills_at_start_with_box(&mut cfg, &f.cdir, Some(&f.box_root)).unwrap();
    let view = owner_skills::view(&f.cdir, "research").unwrap();
    assert!(view.on.is_empty());
    assert!(
        owner_skills::rows(&f.cdir, &[], "research")
            .unwrap()
            .is_empty()
    );
    assert!(
        shared_skills::approved(&f.cdir, "research")
            .unwrap()
            .names()
            .is_empty()
    );
    assert!(cfg.agents[0].skills.iter().any(|s| s.id == "general"));
    assert!(!cfg.agents[0].skills.iter().any(|s| s.id == SKILL));
}
