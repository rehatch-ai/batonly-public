//! `batonly connector remove-openclaw-settings` (C72): the terminal step
//! that removes what OpenClaw's own setup left and the check refuses, for
//! an owner who shares from a terminal (Linux in this phase).
//!
//! It is the app's "Remove them…" (#1516) without the window: the same
//! code ([`batonly_connector::daemon::openclaw_defaults::Shared`]), the
//! same offer (the removable subset: the Codex entry with Codex not
//! installed, `skills.install` exactly `{"nodeManager":"npm"}`, and
//! `tools.profile` exactly "full", even when other settings are left
//! untouched), the same question
//! ([`onboard_defaults::question`]), asked once, and the same owner-only
//! backup (`batonly connector config list`) and record of what was removed,
//! which C61 reads to put the settings back. Nothing is changed before the
//! yes, and the removal judges the file again: unless it would still remove
//! exactly the settings shown, nothing is written.

use std::future::Future;
use std::io::{self, BufRead as _, Write as _};
use std::path::Path;

use batonly_connector::daemon::openclaw_defaults;
use batonly_connector::runtime::openclaw::onboard_defaults::{
    self, Offer, Removal, RemoveDefaultsError,
};
use serde_json::json;

use crate::commands::{clean, print_json};
use crate::exit;

/// #1516's line when Codex is installed, as the app says it
/// (`CODEX_INSTALLED_LINE` in `apps/desktop/src/lib/checkWords.ts`; a test
/// on each side keeps the two the same).
pub(crate) const CODEX_INSTALLED: &str = "This OpenClaw has Codex installed, and Batonly can't keep Codex away from a shared agent. Uninstall Codex in OpenClaw, or share from a separate OpenClaw, then check again. Batonly hasn't changed anything.";

use onboard_defaults::terminal_words::{DECLINED, NO_TERMINAL, NOT_ANSWERING, NOTHING};

/// What the owner reads before the question: what will be removed, one
/// setting a line, then what changes for them (the app's words).
pub(crate) fn before_question(settings: &[String]) -> String {
    let q = onboard_defaults::question(settings);
    let mut text = String::new();
    for s in settings {
        text.push_str("  ");
        text.push_str(&clean(s));
        text.push('\n');
    }
    text.push_str(&q.message);
    text
}

/// The question itself, answered y/N.
pub(crate) fn prompt(settings: &[String]) -> String {
    format!("{} [y/N] ", onboard_defaults::question(settings).title)
}

/// The step: `offer` says what may be removed; with something to remove,
/// it is shown, `ask` asks once (only at a terminal), and `remove` runs
/// after a yes only, with exactly what was shown.
pub(crate) async fn step<O, R, RFut>(
    offer: O,
    remove: R,
    terminal: bool,
    ask: impl FnOnce(&str) -> bool,
    json: bool,
) -> u8
where
    O: Future<Output = Result<Offer, RemoveDefaultsError>>,
    R: FnOnce(Vec<String>) -> RFut,
    RFut: Future<Output = Result<Removal, RemoveDefaultsError>>,
{
    let (settings, others) = match offer.await {
        Ok(o) => match not_offered(&o) {
            Some((code, text)) => return refused(code, &text, json),
            None => match o {
                Offer::Remove(s) => (s, None),
                Offer::Mixed { removable, others } => (removable, Some(others)),
                _ => unreachable!("not_offered covers every other offer"),
            },
        },
        Err(e) => return failed(&e, json),
    };
    // A mixed set is asked about and its removable subset may be
    // removed; the mixed words name what stays and give each remaining
    // setting's exact `openclaw config unset <name>`.
    if let Some(others) = &others {
        eprintln!(
            "{}\n",
            onboard_defaults::terminal_words::mixed(&settings, others)
        );
    }
    eprintln!("{}", before_question(&settings));
    if !terminal {
        return refused("not_confirmed", NO_TERMINAL, json);
    }
    if !ask(&prompt(&settings)) {
        return refused("not_confirmed", DECLINED, json);
    }
    match remove(settings.clone()).await {
        // The connector's log line (on standard error) says where the
        // backup and the record are.
        Ok(r) => {
            if json {
                print_json(&json!({ "removed": settings, "backup": r.backup }));
            }
            exit::DONE
        }
        Err(e) => failed(&e, json),
    }
}

/// What the step says, and its code, when `offer` gives nothing to remove;
/// `None` when it offers settings to ask about. A mixed set
/// says what Batonly can remove and each other setting's exact
/// `openclaw config unset <name>`, changing and asking nothing.
pub(crate) fn not_offered(offer: &Offer) -> Option<(&'static str, String)> {
    match offer {
        Offer::Remove(s) | Offer::Mixed { removable: s, .. } if !s.is_empty() => None,
        Offer::CodexInstalled => Some(("codex_installed", CODEX_INSTALLED.to_owned())),
        // OpenClaw did not answer: not "nothing to remove" (item 937).
        Offer::Unchecked => Some(("not_checked", NOT_ANSWERING.to_owned())),
        Offer::Nothing | Offer::Remove(_) | Offer::Mixed { .. } => {
            Some(("nothing_to_remove", NOTHING.to_owned()))
        }
    }
}

fn refused(code: &str, text: &str, json: bool) -> u8 {
    if json {
        print_json(&json!({ "error": code, "message": text }));
    } else {
        eprintln!("{text}");
    }
    if code == "not_confirmed" {
        exit::USAGE
    } else {
        exit::NOT_DONE
    }
}

fn failed(e: &RemoveDefaultsError, json: bool) -> u8 {
    let code = match e {
        RemoveDefaultsError::Setup(_) => "setup",
        RemoveDefaultsError::Read(_) => "read_failed",
        RemoveDefaultsError::Changed => "changed",
        RemoveDefaultsError::Failed(_) => "failed",
        RemoveDefaultsError::NotRestored { .. } => "not_restored",
    };
    if json {
        let mut v = json!({ "error": code, "message": e.to_string() });
        if let RemoveDefaultsError::NotRestored { backup, .. } = e {
            v["backup"] = json!(backup);
        }
        print_json(&v);
    } else {
        eprintln!("error: {}", clean(&e.to_string()));
    }
    exit::NOT_DONE
}

/// Ask `question` at the terminal: whether the owner answered yes.
fn ask_yes(question: &str) -> bool {
    eprint!("{question}");
    let _ = io::stderr().flush();
    let mut line = String::new();
    matches!(io::stdin().lock().read_line(&mut line), Ok(n) if n > 0)
        && matches!(line.trim(), "y" | "Y" | "yes" | "Yes")
}

/// `batonly connector remove-openclaw-settings` for the connector in `dir`.
pub fn run(dir: &Path, json: bool) -> u8 {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: could not start: {}", clean(&e.to_string()));
            return exit::NOT_DONE;
        }
    };
    rt.block_on(run_in(dir, crate::relay::at_terminal(), ask_yes, json))
}

async fn run_in(dir: &Path, terminal: bool, ask: impl FnOnce(&str) -> bool, json: bool) -> u8 {
    let shared = match openclaw_defaults::shared(dir).await {
        Ok(s) => s,
        Err(e) => return failed(&e, json),
    };
    let shared = &shared;
    step(
        shared.offer(),
        |settings| async move { shared.remove(&settings).await },
        terminal,
        ask,
        json,
    )
    .await
}

#[cfg(test)]
mod tests;
