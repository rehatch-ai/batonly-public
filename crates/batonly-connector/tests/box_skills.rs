use batonly_connector::box_skills::*;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

fn write_file(p: &Path, text: &str) {
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, text).unwrap();
}

fn skill_text(name: &str, description: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\n{body}\n")
}

fn add_skill(agent_home: &Path, name: &str, body: &str) -> PathBuf {
    let d = agent_home.join("skills").join(name);
    write_file(&d.join(SKILL_FILE), &skill_text(name, "A short line", body));
    d
}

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

fn home(kind: AgentKind, root: &Path) -> AgentHome {
    AgentHome::new(kind, root.join(format!("{}-home", kind.id())))
}

fn names(rows: &[SkillRow]) -> Vec<&str> {
    rows.iter().map(|r| r.name.as_str()).collect()
}

#[test]
fn names_and_labels_are_validated() {
    assert!(valid_name("tone"));
    assert!(valid_name("web-research_2"));
    assert!(valid_name("a"));
    for bad in [
        "",
        "-x",
        "Tone",
        "a/b",
        "../x",
        "..",
        "a\\b",
        "a b",
        "con",
        "nul",
        "com1",
        "uni\u{00e9}",
        "semi;",
        "a\u{0000}b",
    ] {
        assert!(!valid_name(bad), "{bad:?}");
    }
    assert!(valid_name(&"a".repeat(MAX_NAME_BYTES)));
    assert!(!valid_name(&"a".repeat(MAX_NAME_BYTES + 1)));

    assert!(valid_label("Calm tone"));
    assert!(valid_label("Write in a calm tone"));
    for bad in [
        "",
        " ",
        " spaced",
        "trailing ",
        "a\tb",
        "a\nb",
        "a\u{200b}b",
        "a\u{202e}b",
        "a\u{e0041}b",
    ] {
        assert!(!valid_label(bad), "{bad:?}");
    }
    assert!(!valid_label(&"a".repeat(MAX_LABEL_CHARS + 1)));
}

#[test]
fn every_skill_starts_off_and_toggles_are_persisted_per_agent() {
    let t = tempfile::tempdir().unwrap();
    let claude = home(AgentKind::ClaudeCode, t.path());
    let codex = home(AgentKind::Codex, t.path());
    add_skill(claude.home(), "tone", "Be calm.");
    add_skill(claude.home(), "trip", "Plan trips.");
    add_skill(codex.home(), "code", "Write code.");
    let store = BoxSkills::new(t.path().join("state"));

    // Default: everything listed, deterministic order, all off, no
    // switch record written by reading.
    let rows = store.list(&claude).unwrap();
    assert_eq!(names(&rows), ["tone", "trip"]);
    assert!(rows.iter().all(|r| !r.enabled && r.available));
    assert!(!store.state_path(AgentKind::ClaudeCode).exists());
    assert!(!store.managed_folder(AgentKind::ClaudeCode).exists());

    // The same list comes out in the same order every time.
    assert_eq!(store.list(&claude).unwrap(), rows);
    let json = serde_json::to_value(&rows).unwrap();
    assert_eq!(json[0]["name"], "tone");
    assert_eq!(json[0]["enabled"], false);

    // Switch one on: only that one, and only for Claude Code.
    assert!(store.set_enabled(&claude, "tone", true).unwrap());
    assert!(!store.set_enabled(&claude, "tone", true).unwrap());
    let rows = store.list(&claude).unwrap();
    assert_eq!(names(&rows), ["tone", "trip"]);
    assert!(rows[0].enabled && !rows[1].enabled);
    assert!(!store.list(&codex).unwrap()[0].enabled);
    let raw = std::fs::read_to_string(store.state_path(AgentKind::ClaudeCode)).unwrap();
    let rec: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(rec["version"], 1);
    assert_eq!(rec["agent"], "claude-code");
    assert_eq!(rec["enabled"], serde_json::json!(["tone"]));

    // Toggle and switch off.
    assert!(!store.toggle(&claude, "tone").unwrap());
    assert!(!store.list(&claude).unwrap()[0].enabled);
    assert!(store.toggle(&claude, "trip").unwrap());
    assert_eq!(
        store
            .enabled(AgentKind::ClaudeCode)
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        ["trip"]
    );
    // Per agent kind.
    assert!(store.set_enabled(&codex, "code", true).unwrap());
    assert!(store.list(&codex).unwrap()[0].enabled);
    assert_eq!(store.clear(&codex).unwrap(), 1);
    assert!(store.enabled(AgentKind::Codex).unwrap().is_empty());
    // Turn the last one off before checking an agent with no folder.
    assert!(store.set_enabled(&claude, "trip", false).unwrap());
    // No record for an agent with no folder and none switched on.
    let none = AgentHome::new(AgentKind::ClaudeCode, t.path().join("missing"));
    assert_eq!(store.list(&none).unwrap(), Vec::<SkillRow>::new());
    store.switched_on_folder(&none).unwrap();
    assert_eq!(
        std::fs::read_dir(store.managed_folder(AgentKind::ClaudeCode))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn only_switched_on_skills_are_copied_and_stale_ones_are_removed() {
    let t = tempfile::tempdir().unwrap();
    let claude = home(AgentKind::ClaudeCode, t.path());
    add_skill(claude.home(), "tone", "Be calm.");
    let trip = add_skill(claude.home(), "trip", "Plan trips.");
    write_file(&trip.join("references/guide.txt"), "guide");
    write_file(&trip.join("scripts/run.sh"), "#!/bin/sh\necho hi\n");
    let owner_settings = claude.home().join("settings.json");
    write_file(&owner_settings, "{\"real\":true}");
    let before = tree(claude.home());
    let store = BoxSkills::new(t.path().join("state"));

    // Nothing on: the isolated setup gets an empty skills folder.
    let friend = t.path().join("friends/alice");
    let dest = store.install_into(&claude, &friend).unwrap();
    assert_eq!(dest, friend.join("skills"));
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0);

    // One on: exactly that folder and its whole tree.
    store.set_enabled(&claude, "trip", true).unwrap();
    let dest = store.install_into(&claude, &friend).unwrap();
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 1);
    assert_eq!(
        std::fs::read_to_string(dest.join("trip/SKILL.md")).unwrap(),
        skill_text("trip", "A short line", "Plan trips.")
    );
    assert_eq!(
        std::fs::read_to_string(dest.join("trip/references/guide.txt")).unwrap(),
        "guide"
    );
    assert!(dest.join("trip/scripts/run.sh").is_file());
    assert!(!dest.join("tone").exists());

    // Stale files in the target are replaced; unknown content removed.
    write_file(&dest.join("stale/SKILL.md"), "old");
    write_file(&dest.join("trip/extra.txt"), "extra");
    let _ = store.install_into(&claude, &friend).unwrap();
    assert!(!dest.join("stale").exists());
    assert!(!dest.join("trip/extra.txt").exists());
    assert!(
        std::fs::read_dir(&friend)
            .unwrap()
            .flatten()
            .all(|entry| !entry.file_name().to_string_lossy().contains(".old-")),
        "a replaced skills backup must be removed"
    );

    // The box's managed switched-on folder has the same exact set.
    let folder = store.switched_on_folder(&claude).unwrap();
    assert_eq!(
        folder,
        t.path()
            .join("state")
            .join(SWITCHED_ON_DIR)
            .join("claude-code")
    );
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    assert!(folder.join("trip/SKILL.md").is_file());
    let managed_parent = folder.parent().expect("managed parent");
    assert!(
        std::fs::read_dir(managed_parent)
            .unwrap()
            .flatten()
            .all(|entry| !entry.file_name().to_string_lossy().contains(".old-")),
        "a replaced managed backup must be removed"
    );

    // Off: removed from both the managed folder and the friend's setup.
    store.set_enabled(&claude, "trip", false).unwrap();
    store.switched_on_folder(&claude).unwrap();
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    let dest = store.install_into(&claude, &friend).unwrap();
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0);
    // The owner's agent home and settings were never written.
    assert_eq!(tree(claude.home()), before);
    assert_eq!(
        std::fs::read_to_string(&owner_settings).unwrap(),
        "{\"real\":true}"
    );
}

#[test]
fn missing_and_duplicate_skills_fail_closed() {
    let t = tempfile::tempdir().unwrap();
    let claude = home(AgentKind::ClaudeCode, t.path());
    let trip = add_skill(claude.home(), "trip", "Plan trips.");
    let store = BoxSkills::new(t.path().join("state"));

    // Missing skill cannot be switched on.
    let e = store.set_enabled(&claude, "gone", true).unwrap_err();
    assert!(matches!(e, SkillError::NotFound(_)), "{e:?}");
    assert!(!store.state_path(AgentKind::ClaudeCode).exists());
    // Switching off a missing, never-on name is a no-op.
    assert!(!store.set_enabled(&claude, "gone", false).unwrap());

    // Enabled then removed: list shows it unavailable and copying fails
    // closed, leaving the previous target untouched.
    store.set_enabled(&claude, "trip", true).unwrap();
    let friend = t.path().join("friends/bob");
    let dest = store.install_into(&claude, &friend).unwrap();
    assert!(dest.join("trip/SKILL.md").is_file());
    std::fs::remove_dir_all(&trip).unwrap();
    let rows = store.list(&claude).unwrap();
    assert_eq!(names(&rows), ["trip"]);
    assert!(rows[0].enabled && !rows[0].available);
    assert!(rows[0].why.as_ref().unwrap().contains("missing"));
    let e = store.install_into(&claude, &friend).unwrap_err();
    assert!(matches!(e, SkillError::Missing(_)), "{e:?}");
    assert!(
        dest.join("trip/SKILL.md").is_file(),
        "old target must be untouched"
    );
    let e = store.switched_on_folder(&claude).unwrap_err();
    assert!(matches!(e, SkillError::Missing(_)), "{e:?}");
    // Can be switched off again.
    assert!(store.set_enabled(&claude, "trip", false).unwrap());
    assert_eq!(store.list(&claude).unwrap(), Vec::<SkillRow>::new());

    // Duplicate names in the switches record are refused.
    let p = store.state_path(AgentKind::ClaudeCode);
    write_file(
        &p,
        r#"{"version":1,"agent":"claude-code","enabled":["tone","tone"]}"#,
    );
    let e = store.list(&claude).unwrap_err();
    assert!(matches!(e, SkillError::Duplicate(_)), "{e:?}");
    // A bad name in the record is refused too.
    write_file(
        &p,
        r#"{"version":1,"agent":"claude-code","enabled":["../etc"]}"#,
    );
    assert!(matches!(
        store.list(&claude).unwrap_err(),
        SkillError::InvalidName(_)
    ));

    // Duplicate skill names across roots: the first root wins
    // deterministically, one row only.
    let first = t.path().join("first");
    let second = t.path().join("second");
    add_skill(&first, "same", "First body.");
    add_skill(&second, "same", "Second body.");
    write_file(
        &first.join("skills/same/SKILL.md"),
        &skill_text("same", "First line", "First body."),
    );
    write_file(
        &second.join("skills/same/SKILL.md"),
        &skill_text("same", "Second line", "Second body."),
    );
    let multi = AgentHome::with_skills_dirs(
        AgentKind::Codex,
        t.path().join("multi-home"),
        vec![first.join("skills"), second.join("skills")],
    );
    let rows = store.list(&multi).unwrap();
    assert_eq!(names(&rows), ["same"]);
    assert_eq!(rows[0].description, "First line");
    let managed = store.switched_on_folder(&multi).unwrap();
    assert_eq!(std::fs::read_dir(&managed).unwrap().count(), 0);
    store.set_enabled(&multi, "same", true).unwrap();
    let managed = store.switched_on_folder(&multi).unwrap();
    assert!(
        std::fs::read_to_string(managed.join("same/SKILL.md"))
            .unwrap()
            .contains("First body.")
    );
}

#[test]
fn tricky_names_and_bad_metadata_are_never_offered_or_copied() {
    let t = tempfile::tempdir().unwrap();
    let claude = home(AgentKind::ClaudeCode, t.path());
    // A normal skill plus a name outside the alphabet.
    add_skill(claude.home(), "tone", "Be calm.");
    write_file(
        &claude.home().join("skills/Bad Name/SKILL.md"),
        &skill_text("bad", "x", "y"),
    );
    // Frontmatter that does not match the folder, or hidden text.
    let mismatch = claude.home().join("skills/mismatch");
    write_file(
        &mismatch.join(SKILL_FILE),
        &skill_text("other", "A line", "Body."),
    );
    let hidden = claude.home().join("skills/hidden");
    write_file(
        &hidden.join(SKILL_FILE),
        "---\nname: hidden\ndescription: A\u{202e}line\n---\nBody.\n",
    );
    let no_body = claude.home().join("skills/nobody");
    write_file(
        &no_body.join(SKILL_FILE),
        "---\nname: nobody\ndescription: A line\n---\n\n",
    );
    let unsafe_entry = claude.home().join("skills/unsafe-entry");
    write_file(
        &unsafe_entry.join(SKILL_FILE),
        &skill_text("unsafe-entry", "A line", "Body."),
    );
    #[cfg(unix)]
    write_file(&unsafe_entry.join("bad\\name.txt"), "x");
    let big = claude.home().join("skills/big");
    write_file(
        &big.join(SKILL_FILE),
        &format!(
            "---\nname: big\ndescription: A line\n---\n{}\n",
            "x".repeat(usize::try_from(MAX_SKILL_MD_BYTES).unwrap())
        ),
    );
    let store = BoxSkills::new(t.path().join("state"));
    let rows = store.list(&claude).unwrap();
    assert_eq!(
        names(&rows),
        [
            "big",
            "hidden",
            "mismatch",
            "nobody",
            "tone",
            "unsafe-entry"
        ]
    );
    for row in &rows {
        if row.name == "tone" || (row.name == "unsafe-entry" && !cfg!(unix)) {
            assert!(row.available);
        } else {
            assert!(!row.available, "{}", row.name);
            assert!(row.why.is_some(), "{}", row.name);
            // It cannot be switched on, and its message stays safe.
            let e = store.set_enabled(&claude, &row.name, true).unwrap_err();
            assert!(matches!(e, SkillError::NotOfferable(_)), "{e:?}");
        }
    }
    // Malicious names are refused before touching anything.
    for bad in ["../escape", "a/b", "..", "CON", "Tone", "a\u{0000}b"] {
        let e = store.set_enabled(&claude, bad, true).unwrap_err();
        assert!(matches!(e, SkillError::InvalidName(_)), "{bad:?}: {e:?}");
        let e = store.set_enabled(&claude, bad, false).unwrap_err();
        assert!(matches!(e, SkillError::InvalidName(_)), "{bad:?}: {e:?}");
    }
}

#[cfg(unix)]
#[test]
fn links_are_never_followed_or_copied() {
    use std::os::unix::fs::symlink;

    let t = tempfile::tempdir().unwrap();
    let claude = home(AgentKind::ClaudeCode, t.path());
    add_skill(claude.home(), "tone", "Be calm.");
    let secret = t.path().join("outside/secret.txt");
    write_file(&secret, "SECRET");
    // A linked skill folder.
    std::fs::create_dir_all(claude.home().join("skills")).unwrap();
    symlink(
        t.path().join("outside"),
        claude.home().join("skills/linked"),
    )
    .unwrap();
    // A skill with a linked SKILL.md.
    let linked_md = claude.home().join("skills/linked-md");
    std::fs::create_dir_all(&linked_md).unwrap();
    symlink(t.path().join("outside/real.md"), linked_md.join(SKILL_FILE)).unwrap();
    write_file(
        &t.path().join("outside/real.md"),
        &skill_text("linked-md", "A line", "Body."),
    );
    // A skill holding a nested link.
    let nested = add_skill(claude.home(), "nested", "Body.");
    symlink(&secret, nested.join("leak.txt")).unwrap();
    // A skill holding a hidden file.
    let hidden = add_skill(claude.home(), "hidden", "Body.");
    write_file(&hidden.join(".env"), "TOKEN=1");

    let store = BoxSkills::new(t.path().join("state"));
    let rows = store.list(&claude).unwrap();
    // Linked skill folders are not listed at all; bad ones are listed
    // unavailable.
    assert_eq!(names(&rows), ["hidden", "linked-md", "nested", "tone"]);
    assert!(!rows[0].available);
    assert!(!rows[1].available);
    assert!(!rows[2].available);
    assert!(rows[3].available);
    for n in ["hidden", "linked-md", "nested"] {
        assert!(matches!(
            store.set_enabled(&claude, n, true).unwrap_err(),
            SkillError::NotOfferable(_)
        ));
    }
    // Turning tone on copies only tone, never the link or the secret.
    store.set_enabled(&claude, "tone", true).unwrap();
    let dest = store
        .install_into(&claude, &t.path().join("friend"))
        .unwrap();
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 1);
    assert!(!dest.join("linked").exists());
    assert!(!dest.join("nested").exists());
    assert!(!dest.join("tone/leak.txt").exists());
    assert!(
        !std::fs::read_to_string(dest.join("tone/SKILL.md"))
            .unwrap()
            .contains("SECRET")
    );

    // A linked settings home or skills target is refused, never
    // followed or emptied.
    let real = t.path().join("real-friend");
    std::fs::create_dir_all(&real).unwrap();
    write_file(&real.join("keep.txt"), "keep");
    let linked_home = t.path().join("linked-home");
    symlink(&real, &linked_home).unwrap();
    let e = store.install_into(&claude, &linked_home).unwrap_err();
    assert!(matches!(e, SkillError::Unsafe(_)), "{e:?}");
    assert!(real.join("keep.txt").is_file());
    let friend2 = t.path().join("friend2");
    std::fs::create_dir_all(&friend2).unwrap();
    symlink(&real, friend2.join("skills")).unwrap();
    let e = store.install_into(&claude, &friend2).unwrap_err();
    assert!(matches!(e, SkillError::Unsafe(_)), "{e:?}");
    assert_eq!(
        std::fs::read_to_string(real.join("keep.txt")).unwrap(),
        "keep"
    );
}

#[test]
fn the_x0_interface_and_agent_home_resolution_work() {
    use batonly_sandbox::boxed::{Skill, Skills};
    let t = tempfile::tempdir().unwrap();
    let claude = AgentHome::new(AgentKind::ClaudeCode, t.path().join("claude"));
    add_skill(claude.home(), "tone", "Be calm.");
    let store = BoxSkills::new(t.path().join("state"));
    let handle = AgentSkills::new(store.clone(), claude.clone());
    let skills: &dyn Skills = &handle;
    let rows = skills.list().unwrap();
    assert_eq!(
        rows,
        [Skill {
            id: "tone".to_owned(),
            name: "tone".to_owned(),
            switched_on: false,
        }]
    );
    store.set_enabled(&claude, "tone", true).unwrap();
    let rows = skills.list().unwrap();
    assert!(rows[0].switched_on);
    let folder = skills
        .switched_on_folder()
        .unwrap()
        .expect("switched-on folder");
    assert!(folder.join("tone/SKILL.md").is_file());
    store.set_enabled(&claude, "tone", false).unwrap();
    assert!(skills.switched_on_folder().unwrap().is_none());
    store.set_enabled(&claude, "tone", true).unwrap();
    // The setup UI's rows and toggle go through the same store.
    assert_eq!(names(&handle.rows().unwrap()), ["tone"]);
    assert!(handle.set_enabled("tone", false).unwrap());
    handle.set_enabled("tone", true).unwrap();
    let friend = handle.install_into(&t.path().join("friend")).unwrap();
    assert!(friend.join("tone/SKILL.md").is_file());

    // Slice-local X4 adapter: env var first, then user home, absolute
    // only.
    let env_dir = t.path().join("env-claude");
    let env = |k: &str| (k == "CLAUDE_CONFIG_DIR").then(|| OsString::from(env_dir.as_os_str()));
    let base = if cfg!(windows) {
        PathBuf::from(r"C:\Users\alex")
    } else {
        PathBuf::from("/Users/alex")
    };
    let got = AgentHome::resolve(AgentKind::ClaudeCode, &env, Some(&base)).unwrap();
    assert_eq!(got.home(), env_dir);
    assert_eq!(got.skills_dirs(), [env_dir.join("skills")]);
    let no_env = |_: &str| None;
    let got = AgentHome::resolve(AgentKind::Codex, &no_env, Some(&base)).unwrap();
    assert_eq!(got.home(), base.join(".codex"));
    assert!(AgentHome::resolve(AgentKind::Codex, &no_env, None).is_none());
    assert!(AgentHome::resolve(AgentKind::Codex, &no_env, Some(Path::new("relative"))).is_none());
    let rel = |_: &str| Some(OsString::from("relative/home"));
    assert!(AgentHome::resolve(AgentKind::ClaudeCode, &rel, None).is_none());
    // An invalid JSON record is refused.
    let p = store.state_path(AgentKind::ClaudeCode);
    write_file(&p, "not json");
    assert!(matches!(
        store.enabled(AgentKind::ClaudeCode),
        Err(SkillError::Io(_))
    ));
}

#[test]
fn credential_like_files_folders_and_extensions_are_refused() {
    let t = tempfile::tempdir().unwrap();
    let claude = home(AgentKind::ClaudeCode, t.path());
    let store = BoxSkills::new(t.path().join("state"));
    let mut names_to_check = Vec::new();
    for (skill, rel) in [
        ("auth-json", "auth.json"),
        ("cred-dir", "credentials/prod.json"),
        ("pem-file", "server.pem"),
        ("key-file", "private.key"),
        ("rsa-file", "id_rsa"),
        ("env-file", "prod.env"),
        ("secret-file", "secrets"),
    ] {
        let dir = add_skill(claude.home(), skill, "Body.");
        write_file(&dir.join(rel), "TOP SECRET");
        names_to_check.push(skill);
    }
    add_skill(claude.home(), "safe", "Body.");
    write_file(&claude.home().join("skills/safe/notes.md"), "plain notes");
    let rows = store.list(&claude).unwrap();
    for row in &rows {
        if row.name == "safe" {
            assert!(row.available, "{:?}", row.why);
        } else {
            assert!(!row.available, "{}", row.name);
            let why = row.why.as_deref().unwrap();
            assert!(why.contains("credential"), "{}: {why}", row.name);
            assert!(matches!(
                store.set_enabled(&claude, &row.name, true).unwrap_err(),
                SkillError::NotOfferable(_)
            ));
        }
    }
    for skill in &names_to_check {
        assert!(rows.iter().any(|r| r.name == *skill));
    }
    // Only the safe skill can be switched on and copied.
    store.set_enabled(&claude, "safe", true).unwrap();
    let dest = store
        .install_into(&claude, &t.path().join("friend"))
        .unwrap();
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 1);
    assert!(dest.join("safe/notes.md").is_file());
    assert!(!dest.join("safe/auth.json").exists());
}

#[test]
fn file_count_depth_and_total_size_caps_are_refused() {
    let t = tempfile::tempdir().unwrap();
    let claude = home(AgentKind::ClaudeCode, t.path());
    let store = BoxSkills::new(t.path().join("state"));

    let many = add_skill(claude.home(), "many", "Body.");
    for i in 0..MAX_SKILL_FILES {
        write_file(&many.join(format!("f{i}.txt")), "x");
    }
    let deep = add_skill(claude.home(), "deep", "Body.");
    let mut d = deep.clone();
    for i in 0..=MAX_TREE_DEPTH {
        d = d.join(format!("d{i}"));
    }
    write_file(&d.join("leaf.txt"), "x");
    let big = add_skill(claude.home(), "big-tree", "Body.");
    std::fs::write(
        big.join("blob.bin"),
        vec![0u8; usize::try_from(MAX_SKILL_TREE_BYTES).unwrap() + 1],
    )
    .unwrap();
    add_skill(claude.home(), "ok", "Body.");

    let rows = store.list(&claude).unwrap();
    for row in &rows {
        if row.name == "ok" {
            assert!(row.available);
        } else {
            assert!(!row.available, "{}", row.name);
            assert!(matches!(
                store.set_enabled(&claude, &row.name, true).unwrap_err(),
                SkillError::NotOfferable(_)
            ));
        }
    }
}

#[cfg(unix)]
#[test]
fn copied_skills_are_owner_only_and_keep_the_executable_bit() {
    use std::os::unix::fs::PermissionsExt as _;
    let t = tempfile::tempdir().unwrap();
    let claude = home(AgentKind::ClaudeCode, t.path());
    let dir = add_skill(claude.home(), "run", "Body.");
    let script = dir.join("run.sh");
    write_file(&script, "#!/bin/sh\necho hi\n");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    write_file(&dir.join("notes.txt"), "notes");
    let store = BoxSkills::new(t.path().join("state"));
    store.set_enabled(&claude, "run", true).unwrap();
    let mode = |p: &Path| std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&store.state_path(AgentKind::ClaudeCode)), 0o600);
    let dest = store
        .install_into(&claude, &t.path().join("friend"))
        .unwrap();
    assert_eq!(
        std::fs::symlink_metadata(&dest)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(mode(&dest.join("run")), 0o700);
    assert_eq!(mode(&dest.join("run/SKILL.md")), 0o600);
    assert_eq!(mode(&dest.join("run/notes.txt")), 0o600);
    assert_eq!(mode(&dest.join("run/run.sh")), 0o700);
}
