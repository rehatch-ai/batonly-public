#![allow(clippy::assert_is_empty)]

use super::*;
use std::sync::{Arc, Mutex};

const CODEX: &str = "plugins.entries.codex";
const PROFILE: &str = "tools.profile";

fn both() -> Vec<String> {
    vec![CODEX.to_owned(), PROFILE.to_owned()]
}

fn run<T>(f: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

type Outcome = std::future::Ready<Result<Removal, RemoveDefaultsError>>;
type Seen = Arc<Mutex<Vec<Vec<String>>>>;

/// A removal that records what it was asked to remove.
fn remover(
    out: Result<Removal, RemoveDefaultsError>,
) -> (Seen, impl FnOnce(Vec<String>) -> Outcome) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = Arc::clone(&seen);
    (seen, move |l: Vec<String>| {
        s.lock().unwrap().push(l);
        std::future::ready(out)
    })
}

fn removal() -> Removal {
    Removal {
        removed_at_ms: 1,
        config_path: "/x/openclaw.json".into(),
        entries: Vec::new(),
        backup: "b1".into(),
    }
}

/// The terminal says what the app's question says, in its words, with the
/// settings named; the question is the app's title, answered y/N.
#[test]
fn the_question_is_the_apps() {
    let q = onboard_defaults::question(&both());
    let text = before_question(&both());
    assert!(
        text.contains("  plugins.entries.codex\n  tools.profile\n"),
        "{text}"
    );
    assert!(text.ends_with(&q.message), "{text}");
    assert!(
        text.contains(
            "While you share, your own OpenClaw agents lose the optional tools that plugins add"
        ),
        "{text}"
    );
    assert_eq!(prompt(&both()), "Remove these OpenClaw settings? [y/N] ");
    assert_eq!(
        prompt(&[CODEX.to_owned()]),
        "Remove this OpenClaw setting? [y/N] "
    );
    assert!(
        before_question(&[CODEX.to_owned()])
            .contains("It is left over from OpenClaw's setup, and nothing you use changes.")
    );
}

/// Dee's words for the terminal step and `doctor`'s fix line (C72), exactly.
#[test]
fn the_terminal_words_are_dees() {
    use onboard_defaults::terminal_words::doctor_fix;
    assert_eq!(
        onboard_defaults::REMOVE_COMMAND,
        "batonly connector remove-openclaw-settings"
    );
    assert_eq!(
        NOTHING,
        "No OpenClaw settings here need removing. Batonly hasn't changed anything. To see what stops sharing, run batonly connector doctor."
    );
    assert_eq!(
        NOT_ANSWERING,
        "Batonly couldn't check OpenClaw's settings, because OpenClaw isn't answering. Batonly hasn't changed anything. If you just started OpenClaw, wait a moment; if it stays like this, start it again. Then run this again."
    );
    assert_eq!(
        onboard_defaults::terminal_words::DOCTOR_NOT_ANSWERING,
        "OpenClaw isn't answering, so Batonly couldn't check its settings. If you just started it, wait a moment. If it stays like this, start OpenClaw again. Then check again."
    );
    assert_eq!(DECLINED, "Batonly hasn't changed anything.");
    assert_eq!(
        NO_TERMINAL,
        "Batonly hasn't changed anything. This step asks you first, so run it in a terminal."
    );
    assert_eq!(
        doctor_fix(),
        "Run batonly connector remove-openclaw-settings. It asks you first, keeps a copy of your OpenClaw settings, and removes only these. Or share from a separate OpenClaw. Then check again."
    );
    assert_eq!(
        before_question(&both()),
        "  plugins.entries.codex\n  tools.profile\nWhile you share, your own OpenClaw agents lose the optional tools that plugins add. Batonly puts them back when you stop. Batonly keeps a copy of your OpenClaw settings first."
    );
    // The mixed words, exactly: every remaining setting on its own
    // `openclaw config unset` line, and the removable rest named.
    let ours = vec!["skills.install".to_owned()];
    let theirs = vec![
        "plugins.entries.codex".to_owned(),
        "agents.defaults.models.openrouter/anthropic/claude-haiku-5.5".to_owned(),
    ];
    assert_eq!(
        onboard_defaults::terminal_words::mixed(&ours, &theirs),
        "Batonly can't share your agent yet. It can't remove these OpenClaw settings for you: plugins.entries.codex, agents.defaults.models.openrouter/anthropic/claude-haiku-5.5. Remove each one yourself:\n  openclaw config unset plugins.entries.codex\n  openclaw config unset agents.defaults.models.openrouter/anthropic/claude-haiku-5.5\nThis changes OpenClaw for all your agents, and Batonly keeps no copy of these, so note their values first. Then run this again, and Batonly can remove the rest: skills.install. Or share from a separate OpenClaw. Batonly hasn't changed anything."
    );
}

/// The Codex line is the app's, word for word.
#[test]
fn the_codex_line_is_the_apps() {
    let ts = include_str!("../../../../apps/desktop/src/lib/checkWords.ts");
    assert!(
        ts.contains(&format!("\"{CODEX_INSTALLED}\"")),
        "checkWords.ts changed"
    );
}

/// `doctor` names this command, and it is this command.
#[test]
fn doctor_names_this_command() {
    use clap::CommandFactory as _;
    let name = onboard_defaults::REMOVE_COMMAND
        .strip_prefix("batonly connector ")
        .unwrap();
    let cli = crate::Cli::command();
    let connector = cli.find_subcommand("connector").unwrap();
    assert!(connector.find_subcommand(name).is_some(), "{name}");
}

#[test]
fn a_yes_removes_exactly_what_was_shown() {
    let (seen, remove) = remover(Ok(removal()));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let a = Arc::clone(&asked);
    let code = run(step(
        std::future::ready(Ok(Offer::Remove(both()))),
        remove,
        true,
        move |q: &str| {
            a.lock().unwrap().push(q.to_owned());
            true
        },
        false,
    ));
    assert_eq!(code, exit::DONE);
    assert_eq!(*seen.lock().unwrap(), [both()]);
    assert_eq!(asked.lock().unwrap().len(), 1, "asked once");
}

#[test]
fn no_and_no_terminal_change_nothing() {
    for (terminal, answer) in [(true, false), (false, true)] {
        let (seen, remove) = remover(Ok(removal()));
        let mut asked = false;
        let code = run(step(
            std::future::ready(Ok(Offer::Remove(both()))),
            remove,
            terminal,
            |_: &str| {
                asked = true;
                answer
            },
            false,
        ));
        assert_eq!(code, exit::USAGE);
        assert!(seen.lock().unwrap().is_empty(), "nothing removed");
        assert_eq!(asked, terminal, "a pipe is never asked");
    }
}

#[test]
fn nothing_offered_codex_installed_or_unreadable_asks_nothing() {
    for offer in [
        Ok(Offer::Nothing),
        Ok(Offer::Unchecked),
        Ok(Offer::CodexInstalled),
        Ok(Offer::Remove(Vec::new())),
        Err(RemoveDefaultsError::Read("gone".into())),
    ] {
        let (seen, remove) = remover(Ok(removal()));
        let code = run(step(
            std::future::ready(offer),
            remove,
            true,
            |_: &str| panic!("asked"),
            false,
        ));
        assert_eq!(code, exit::NOT_DONE);
        assert!(seen.lock().unwrap().is_empty());
    }
}

#[test]
fn a_failed_removal_is_not_done() {
    for e in [
        RemoveDefaultsError::Changed,
        RemoveDefaultsError::Failed("x".into()),
        RemoveDefaultsError::NotRestored {
            why: "x".into(),
            backup: "b".into(),
        },
    ] {
        let (_, remove) = remover(Err(e));
        let code = run(step(
            std::future::ready(Ok(Offer::Remove(both()))),
            remove,
            true,
            |_: &str| true,
            false,
        ));
        assert_eq!(code, exit::NOT_DONE);
    }
}

/// The whole step on a connector folder, with a fake `openclaw` (Codex not
/// installed; `config patch` writes the config without the two settings).
#[cfg(unix)]
mod whole_step {
    use super::*;
    use batonly_connector::config_backup::Store;
    use onboard_defaults::{RECORD_FILE, read_record};
    use serde_json::Value;

    const ONBOARD: &str =
        include_str!("../../../batonly-connector/tests/fixtures/openclaw-onboard-defaults.json");

    struct Rig {
        _tmp: tempfile::TempDir,
        data: std::path::PathBuf,
        file: std::path::PathBuf,
    }

    fn write_exe(path: &Path, text: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = path.with_extension("tmp");
        {
            let mut f = std::fs::File::create(&tmp).unwrap();
            f.write_all(text.as_bytes()).unwrap();
            f.set_permissions(std::fs::Permissions::from_mode(0o755))
                .unwrap();
            f.sync_all().unwrap();
        }
        std::fs::rename(&tmp, path).unwrap();
        // Linux: a child another test thread forked while the file above
        // was open for writing holds that descriptor until it execs, and
        // running the fake meanwhile fails with ETXTBSY, which OpenClaw's
        // control reads as no answer (so nothing would be offered). Wait
        // until it runs (`probe` does nothing).
        for _ in 0..500 {
            match std::process::Command::new(path).arg("probe").output() {
                Err(e) if e.raw_os_error() == Some(26) => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => panic!("the fake openclaw can't run: {e}"),
                Ok(o) => {
                    assert!(o.status.success(), "probe: {o:?}");
                    return;
                }
            }
        }
        panic!("the fake openclaw stayed busy (ETXTBSY)");
    }

    fn without_both() -> Value {
        let mut v: Value = serde_json::from_str(ONBOARD).unwrap();
        v["plugins"]["entries"]
            .as_object_mut()
            .unwrap()
            .remove("codex");
        v.as_object_mut().unwrap().remove("tools");
        v
    }

    fn rig() -> Rig {
        rig_with(ONBOARD, &without_both(), &both())
    }

    /// The rig for the config `onboard`, whose `config patch` writes
    /// `after`, where exactly `offered` is offered.
    fn rig_with(onboard: &str, after: &Value, offered: &[String]) -> Rig {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let data = root.join("data");
        let file = root.join("openclaw.json");
        std::fs::write(&file, format!("// openclaw onboard\n{onboard}")).unwrap();
        let staged = root.join("staged.json");
        std::fs::write(&staged, serde_json::to_string_pretty(after).unwrap()).unwrap();
        // The fake: `probe` for `write_exe`; `--version` names none, so B's
        // global `tools.profile` stays refused (C70: accepted only on a
        // known, reviewed release) and both settings are offered; `gateway`
        // lists only the bundled anthropic plugin (Codex not installed);
        // anything else is `config patch`, which writes the staged file.
        let bin = root.join("openclaw");
        write_exe(
            &bin,
            &format!(
                "#!/bin/sh\nif [ \"$1\" = probe ]; then exit 0; fi\nif [ \"$1\" = --version ]; then exit 1; fi\nif [ \"$1\" = gateway ]; then echo '{{\"plugins\":[{{\"id\":\"anthropic\",\"origin\":\"bundled\",\"enabled\":true}}]}}'; exit 0; fi\ncat >/dev/null\ncp '{}' '{}' || exit 3\necho '{{}}'\n",
                staged.display(),
                file.display()
            ),
        );
        std::fs::create_dir_all(data.join("connector")).unwrap();
        std::fs::write(
            data.join("connector/connector.toml"),
            format!(
                "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"\nconfig_path = \"{}\"\nopenclaw_bin = \"{}\"\n\n[[agents]]\nid = \"shared\"\nname = \"Shared\"\ndescription = \"d\"\n",
                file.display(),
                bin.display()
            ),
        )
        .unwrap();
        // The rig's own conditions, whatever the runner has: exactly the
        // two settings are offered, so each test reaches the path it names.
        let offer = run(async {
            openclaw_defaults::shared(&data)
                .await
                .unwrap()
                .offer()
                .await
                .unwrap()
        });
        assert_eq!(
            offer,
            Offer::Remove(offered.to_vec()),
            "the rig offers {offered:?}"
        );
        Rig {
            _tmp: tmp,
            data,
            file,
        }
    }

    impl Rig {
        fn go(&self, ask: impl FnOnce(&str) -> bool) -> u8 {
            run(run_in(&self.data, true, ask, false))
        }
        fn record(&self) -> std::path::PathBuf {
            self.data.join("connector").join(RECORD_FILE)
        }
        fn backups(&self) -> Vec<batonly_connector::config_backup::Backup> {
            Store::open_existing(&self.data)
                .unwrap()
                .map(|s| s.list().unwrap())
                .unwrap_or_default()
        }
        fn now(&self) -> Value {
            serde_json::from_str(&std::fs::read_to_string(&self.file).unwrap()).unwrap()
        }
    }

    /// Removed after the yes; the backup is the file as it was, listed by
    /// `config list`; the record holds each setting with its value; `config
    /// undo` puts the file back byte for byte; a second run finds nothing
    /// and changes nothing.
    #[test]
    fn removal_backup_record_undo_and_a_second_run() {
        let r = rig();
        let before = std::fs::read(&r.file).unwrap();
        assert_eq!(r.go(|_| true), exit::DONE);
        assert_eq!(r.now(), without_both());
        // The backup, as `batonly connector config list` lists it.
        let list = r.backups();
        assert_eq!(list.len(), 1, "{list:?}");
        let b = &list[0];
        assert!(
            b.reason.starts_with(onboard_defaults::REASON),
            "{}",
            b.reason
        );
        let store = Store::open(&r.data).unwrap();
        assert_eq!(std::fs::read(store.copy_of(b).unwrap()).unwrap(), before);
        assert_eq!(
            crate::connector_config::run(
                &r.data,
                &crate::connector_config::ConnectorConfigCommand::List,
                true
            ),
            exit::DONE
        );
        // The record, owner-only, with the values.
        let rec = read_record(&r.record()).unwrap();
        assert_eq!(rec.removals.len(), 1);
        let got = &rec.removals[0];
        assert_eq!(got.backup, b.id);
        assert_eq!(got.config_path, r.file);
        let entries: Vec<(&str, &Value)> = got
            .entries
            .iter()
            .map(|e| (e.name.as_str(), &e.value))
            .collect();
        let onboard: Value = serde_json::from_str(ONBOARD).unwrap();
        assert_eq!(
            entries,
            [
                (CODEX, &onboard["plugins"]["entries"]["codex"]),
                (PROFILE, &Value::from("full")),
            ]
        );
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &std::fs::metadata(r.record()).unwrap().permissions(),
        );
        assert_eq!(mode & 0o777, 0o600);
        // A second run: nothing to remove, nothing asked, nothing changed.
        let after = std::fs::read(&r.file).unwrap();
        assert_eq!(r.go(|_| panic!("asked")), exit::NOT_DONE);
        assert_eq!(std::fs::read(&r.file).unwrap(), after);
        assert_eq!(r.backups().len(), 1);
        assert_eq!(read_record(&r.record()).unwrap().removals.len(), 1);
        // Undo puts the file back exactly as it was.
        assert_eq!(
            crate::connector_config::run(
                &r.data,
                &crate::connector_config::ConnectorConfigCommand::Undo {
                    id: b.id.clone(),
                    force: false
                },
                false
            ),
            exit::DONE
        );
        assert_eq!(std::fs::read(&r.file).unwrap(), before);
    }

    /// Tess, 16 Dec (Linux list L3 to L5): after a fresh non-interactive
    /// `openclaw onboard` (2026.11.3, Codex not installed), the doctor
    /// refused `skills.install` with the Codex entry, and this step said
    /// there was nothing to remove. Now what the doctor refuses is what it
    /// removes: the Codex entry, `skills.install` and, where it is still
    /// refused, `tools.profile`, after one backup and one question.
    #[test]
    fn a_non_interactive_onboard_is_removed_whole() {
        const NON_INTERACTIVE: &str = include_str!(
            "../../../batonly-connector/tests/fixtures/openclaw-onboard-noninteractive.json"
        );
        const SKILLS: &str = "skills.install";
        let mut after: Value = serde_json::from_str(NON_INTERACTIVE).unwrap();
        after["plugins"]["entries"]
            .as_object_mut()
            .unwrap()
            .remove("codex");
        for k in ["skills", "tools"] {
            after.as_object_mut().unwrap().remove(k);
        }
        let all = [CODEX.to_owned(), SKILLS.to_owned(), PROFILE.to_owned()];
        let r = rig_with(NON_INTERACTIVE, &after, &all);
        let before = std::fs::read(&r.file).unwrap();
        let asked = Arc::new(Mutex::new(0));
        let a = Arc::clone(&asked);
        let code = r.go(move |_| {
            *a.lock().unwrap() += 1;
            true
        });
        assert_eq!(code, exit::DONE);
        assert_eq!(*asked.lock().unwrap(), 1, "asked once");
        assert_eq!(r.now(), after);
        let list = r.backups();
        assert_eq!(list.len(), 1, "{list:?}");
        let store = Store::open(&r.data).unwrap();
        assert_eq!(
            std::fs::read(store.copy_of(&list[0]).unwrap()).unwrap(),
            before
        );
        let rec = read_record(&r.record()).unwrap();
        let names: Vec<&str> = rec.removals[0]
            .entries
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(names, [CODEX, SKILLS, PROFILE]);
        assert_eq!(
            rec.removals[0].entries[1].value,
            serde_json::json!({"nodeManager": "npm"})
        );
    }

    /// The owner changes the file by hand while the question is open:
    /// nothing is written, no record is kept, and their change stays.
    #[test]
    fn a_file_changed_after_the_question_is_refused() {
        let r = rig();
        let changed = format!(
            "{}\n",
            ONBOARD.replacen(
                "\"profile\": \"full\"",
                "\"profile\": \"full\", \"allow\": [\"exec\"]",
                1
            )
        );
        assert_ne!(changed, format!("{ONBOARD}\n"));
        let code = r.go(|_| {
            std::fs::write(&r.file, &changed).unwrap();
            true
        });
        assert_eq!(code, exit::NOT_DONE);
        assert_eq!(std::fs::read_to_string(&r.file).unwrap(), changed);
        assert!(!r.record().exists(), "no record");
    }

    /// OpenClaw's command fails (here: the fake can't write a read-only
    /// file; the real one writes through a rename and may not fail): the
    /// file is as it was, and no record is kept.
    #[test]
    fn a_read_only_file_is_left_as_it_was() {
        use std::os::unix::fs::PermissionsExt as _;
        let r = rig();
        std::fs::set_permissions(&r.file, std::fs::Permissions::from_mode(0o444)).unwrap();
        if std::fs::OpenOptions::new()
            .write(true)
            .open(&r.file)
            .is_ok()
        {
            return; // root writes anyway
        }
        let before = std::fs::read(&r.file).unwrap();
        assert_eq!(r.go(|_| true), exit::NOT_DONE);
        assert_eq!(std::fs::read(&r.file).unwrap(), before);
        assert!(!r.record().exists(), "no record");
    }

    /// No config file: nothing is asked, nothing is made.
    #[test]
    fn a_missing_file_asks_nothing() {
        let r = rig();
        std::fs::remove_file(&r.file).unwrap();
        assert_eq!(r.go(|_| panic!("asked")), exit::NOT_DONE);
        assert!(!r.file.exists());
        assert!(r.backups().is_empty());
        assert!(!r.record().exists());
    }

    /// No terminal: shown, not asked, nothing changed.
    #[test]
    fn no_terminal_changes_nothing() {
        let r = rig();
        let before = std::fs::read(&r.file).unwrap();
        let code = run(run_in(&r.data, false, |_| panic!("asked"), false));
        assert_eq!(code, exit::USAGE);
        assert_eq!(std::fs::read(&r.file).unwrap(), before);
        assert!(r.backups().is_empty());
    }
}

/// Item 937 (the agreed words): the cases, told apart. OpenClaw answered and
/// nothing is removable: the old line. OpenClaw answered and settings are
/// offered (all removable, or the removable subset of a mixed set): they
/// are asked about. OpenClaw did not answer: that it isn't answering.
#[test]
fn the_three_cases_are_told_apart() {
    assert_eq!(
        not_offered(&Offer::Nothing),
        Some(("nothing_to_remove", NOTHING.to_owned()))
    );
    assert_eq!(not_offered(&Offer::Remove(both())), None);
    assert_eq!(
        not_offered(&Offer::Unchecked),
        Some(("not_checked", NOT_ANSWERING.to_owned()))
    );
    assert!(!NOT_ANSWERING.contains("need removing"));
    assert!(!NOT_ANSWERING.contains("gateway"));
    assert!(!onboard_defaults::terminal_words::DOCTOR_NOT_ANSWERING.contains("gateway"));
    assert_eq!(
        not_offered(&Offer::CodexInstalled),
        Some(("codex_installed", CODEX_INSTALLED.to_owned()))
    );
    assert_eq!(
        not_offered(&Offer::Mixed {
            removable: vec!["skills.install".into()],
            others: vec![
                "plugins.entries.codex".into(),
                "agents.defaults.models.openrouter/anthropic/claude-haiku-5.5".into(),
            ],
        }),
        None
    );
}

/// A mixed offer asks about and removes only the removable
/// subset; the others are left untouched and named in the question's
/// before-text. Nothing is asked when the removable subset is empty.
#[test]
fn a_mixed_offer_removes_only_the_removable_subset() {
    let removable = vec!["skills.install".to_owned()];
    let others = vec![
        "plugins.entries.codex".to_owned(),
        "agents.defaults.models.openrouter/anthropic/claude-haiku-5.5".to_owned(),
    ];
    let (seen, remove) = remover(Ok(removal()));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let a = Arc::clone(&asked);
    let code = run(step(
        std::future::ready(Ok(Offer::Mixed {
            removable: removable.clone(),
            others,
        })),
        remove,
        true,
        move |q: &str| {
            a.lock().unwrap().push(q.to_owned());
            true
        },
        false,
    ));
    assert_eq!(code, exit::DONE);
    assert_eq!(*seen.lock().unwrap(), [removable]);
    assert_eq!(asked.lock().unwrap().len(), 1, "asked once");
    assert!(asked.lock().unwrap()[0].contains("Remove this OpenClaw setting?"));
}
