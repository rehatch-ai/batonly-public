#![cfg(unix)]

use std::fs;
use std::path::PathBuf;

use batonly_box::{Agent, ProfileError, ProfileSpec, render_profile};

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    friend: PathBuf,
    settings: PathBuf,
    signin: PathBuf,
    bin: PathBuf,
    skills: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let home = root.join("home");
    let friend = root.join("data/friends/friend-a");
    let settings = root.join("data/settings/friend-a");
    let signin = root.join("data/signin");
    let bin = root.join("bin");
    let skills = root.join("data/skills/on");
    for path in [&home, &friend, &settings, &signin, &bin, &skills] {
        fs::create_dir_all(path).unwrap();
    }
    Fixture {
        _dir: dir,
        root,
        home,
        friend,
        settings,
        signin,
        bin,
        skills,
    }
}

fn make_spec(fixture: &Fixture, agent: Agent) -> ProfileSpec {
    let program = fixture.bin.join(match agent {
        Agent::ClaudeCode => "claude",
        Agent::Codex => "codex",
    });
    ProfileSpec::new(
        agent,
        fixture.friend.clone(),
        fixture.settings.clone(),
        fixture.signin.clone(),
        19999,
        program,
        fixture.home.clone(),
    )
}

fn between<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
    let lower = text.find(start).expect("start marker");
    let rest = &text[lower + start.len()..];
    let upper = rest.find(end).expect("end marker");
    &rest[..upper]
}

#[test]
fn both_agents_render_deny_default_and_one_gate_port() {
    let fixture = fixture();
    for agent in [Agent::ClaudeCode, Agent::Codex] {
        let mut spec = make_spec(&fixture, agent);
        spec.switched_on_skills = vec![fixture.skills.clone()];
        let profile = render_profile(&spec).unwrap();

        assert!(!profile.contains("__"), "{agent:?}: placeholder left");
        assert!(profile.starts_with(";; Batonly box:"));
        assert!(profile.contains("(version 1)\n(deny default)"));
        assert!(
            profile.contains("(allow network-outbound\n    (remote ip \"localhost:19999\")\n)")
        );
        assert!(profile.contains("(deny network*)"));
        assert_eq!(profile.matches("localhost:").count(), 1);
        assert!(!profile.contains("network-inbound"));
        assert!(!profile.contains("(local unix-socket"));
    }
}

#[test]
fn writes_and_reads_are_limited_to_the_three_box_folders() {
    let fixture = fixture();
    for agent in [Agent::ClaudeCode, Agent::Codex] {
        let mut spec = make_spec(&fixture, agent);
        spec.switched_on_skills = vec![fixture.skills.clone()];
        let profile = render_profile(&spec).unwrap();

        let write_rules = between(&profile, "(allow file-write*", "(allow file-ioctl");
        let read_rules = between(&profile, "(allow file-read*", ";; Only ancestors");
        for dir in [&fixture.friend, &fixture.settings, &fixture.signin] {
            let rule = format!("(subpath \"{}\")", dir.display());
            assert!(write_rules.contains(&rule), "write missing {rule}");
            assert!(read_rules.contains(&rule), "read missing {rule}");
        }
        let skill_rule = format!("(subpath \"{}\")", fixture.skills.display());
        assert!(read_rules.contains(&skill_rule), "skill read missing");
        assert!(
            !write_rules.contains(&skill_rule),
            "skill must be read-only"
        );
        assert!(!profile.contains("friend-b"));
        assert!(!profile.contains("switched-off-skill"));
    }
}

#[test]
fn skills_are_an_explicit_allow_list_and_absent_when_off() {
    let fixture = fixture();
    let mut spec = make_spec(&fixture, Agent::ClaudeCode);
    let no_skill = render_profile(&spec).unwrap();
    assert!(no_skill.contains("/nonexistent-batonly-box-skill-placeholder"));

    let off_skill = fixture.root.join("data/skills/off");
    assert!(!no_skill.contains(&off_skill.display().to_string()));
    spec.switched_on_skills = vec![fixture.skills.clone()];
    let with_skill = render_profile(&spec).unwrap();
    assert!(with_skill.contains(&format!("(subpath \"{}\")", fixture.skills.display())));
    assert!(!with_skill.contains("/nonexistent-batonly-box-skill-placeholder"));
}

#[test]
fn app_launch_ssh_launchctl_clipboard_dns_and_keychain_are_denied() {
    let fixture = fixture();
    let profile = render_profile(&make_spec(&fixture, Agent::ClaudeCode)).unwrap();

    let exec_deny = between(&profile, "(deny process-exec", ";; File reads");
    for binary in [
        "/usr/bin/open",
        "/usr/bin/osascript",
        "/bin/launchctl",
        "/usr/bin/launchctl",
        "/usr/bin/ssh",
        "/usr/bin/scp",
        "/usr/bin/sftp",
        "/usr/bin/pbcopy",
        "/usr/bin/pbpaste",
        "/Applications",
        "/System/Applications",
    ] {
        assert!(
            exec_deny.contains(&format!("(literal \"{binary}\")"))
                || exec_deny.contains(&format!("(subpath \"{binary}\")")),
            "missing deny for {binary}"
        );
    }

    let keychain = between(&profile, "(deny mach-lookup", "(deny mach-lookup");
    for service in [
        "com.apple.securityd",
        "com.apple.SecurityServer",
        "com.apple.trustd",
        "com.apple.trustd.agent",
    ] {
        assert!(
            keychain.contains(service),
            "keychain deny missing {service}"
        );
    }
    assert!(!profile.contains("(allow mach-lookup\n    (global-name \"com.apple.securityd\")"));
    assert!(!profile.contains("__KEYCHAIN"));

    for denied in [
        "com.apple.mDNSResponder",
        "com.apple.mDNSResponder.reloaded",
        "com.apple.dnssd.service",
        "com.apple.launchservicesd",
        "com.apple.xpc.launchd",
        "com.apple.dock.server",
        "com.apple.WindowServer.active",
        "com.apple.pasteboard.1",
        "com.apple.pbs",
        "com.apple.Pasteboard",
    ] {
        assert!(profile.contains(denied), "mach deny missing {denied}");
    }
}

#[test]
fn real_home_settings_history_and_sensitive_folders_are_denied() {
    let fixture = fixture();
    let profile = render_profile(&make_spec(&fixture, Agent::Codex)).unwrap();
    let home = fixture.home.display().to_string();
    for rel in [
        ".claude",
        ".codex",
        ".ssh",
        "Library",
        "Library/Keychains",
        "Library/Application Support/Claude",
        "Library/Application Support/Codex",
        "Library/LaunchAgents",
        "Desktop",
        "Documents",
        "Downloads",
    ] {
        let needle = format!("(subpath \"{home}/{rel}\")");
        assert!(profile.contains(&needle), "missing deny for {needle}");
    }
    assert!(profile.contains(&format!("(literal \"{home}/.claude.json\")")));
    let metadata = between(&profile, "(allow file-read-metadata", ";; File writes");
    assert!(metadata.contains(&format!("(literal \"{home}\")")));
    assert!(metadata.contains("(literal \"/\")"));
}

#[test]
fn paths_are_escaped_and_control_characters_refused() {
    let fixture = fixture();
    let mut spec = make_spec(&fixture, Agent::ClaudeCode);
    let weird = fixture.root.join("quote\"slash\\dir");
    spec.friend_folder = weird.clone();
    let profile = render_profile(&spec).unwrap();
    let escaped = format!("{}/quote\\\"slash\\\\dir", fixture.root.display());
    assert!(
        profile.contains(&escaped),
        "escaped path missing: {escaped}"
    );

    let mut bad = make_spec(&fixture, Agent::ClaudeCode);
    bad.friend_folder = fixture.root.join("bad\npath");
    assert!(matches!(
        render_profile(&bad),
        Err(ProfileError::Invalid(_))
    ));
    let mut nul = make_spec(&fixture, Agent::ClaudeCode);
    nul.settings_home = fixture.root.join("bad\0path");
    assert!(matches!(
        render_profile(&nul),
        Err(ProfileError::Invalid(_))
    ));
}

#[test]
fn unsafe_paths_overlaps_and_bad_ports_are_refused() {
    let fixture = fixture();
    let base = make_spec(&fixture, Agent::ClaudeCode);

    let mut relative = base.clone();
    relative.friend_folder = PathBuf::from("relative/friend");
    assert!(render_profile(&relative).is_err());

    let mut root = base.clone();
    root.friend_folder = PathBuf::from("/");
    assert!(render_profile(&root).is_err());

    let mut home = base.clone();
    home.friend_folder = fixture.home.clone();
    assert!(render_profile(&home).is_err());

    for sensitive in [
        ".claude",
        ".codex",
        ".ssh",
        "Library",
        "Library/Keychains",
        "Desktop",
        "Documents",
        "Downloads",
    ] {
        let mut bad = base.clone();
        bad.friend_folder = fixture.home.join(sensitive).join("nested");
        assert!(render_profile(&bad).is_err(), "accepted {sensitive}");
    }

    let mut overlap = base.clone();
    overlap.settings_home = fixture.friend.join("settings");
    assert!(render_profile(&overlap).is_err());
    let mut same = base.clone();
    same.signin_folder = fixture.settings.clone();
    assert!(render_profile(&same).is_err());

    let mut skill_in_friend = base.clone();
    skill_in_friend.switched_on_skills = vec![fixture.friend.join("skill")];
    assert!(render_profile(&skill_in_friend).is_err());
    let mut skill_sensitive = base.clone();
    skill_sensitive.switched_on_skills = vec![fixture.home.join(".claude/skills/x")];
    assert!(render_profile(&skill_sensitive).is_err());

    for broad in [
        PathBuf::from("/"),
        PathBuf::from("/Users"),
        fixture.home.clone(),
        fixture.root.clone(),
    ] {
        let mut root = base.clone();
        root.agent_read_roots = vec![broad.clone()];
        assert!(
            render_profile(&root).is_err(),
            "accepted broad root {}",
            broad.display()
        );
    }

    let mut program_in_friend = base.clone();
    program_in_friend.agent_program = fixture.friend.join("claude");
    assert!(render_profile(&program_in_friend).is_err());

    let mut parent_dir = base.clone();
    parent_dir.friend_folder = fixture.root.join("a/../b");
    assert!(render_profile(&parent_dir).is_err());

    let mut port = base;
    port.gate_port = 0;
    assert!(render_profile(&port).is_err());
}
