//! The terminal's side of "What should your agent offer?" (C19): the same
//! functions as the app's ops, with the terminal's own yes. Switching a
//! skill on prints its whole text first and asks, as `skills approve`
//! does (the app does not print it: N19). The others are the command
//! typed, which is the owner's yes there.

use std::io::{self, BufRead, Write};
use std::path::Path;

use super::{Offer, Root};

/// What the terminal says for a row's state, in the app's words.
fn state_words(r: &super::Row) -> &'static str {
    if r.changed {
        "Changed since you switched it on. Switch it on again to offer the new version."
    } else {
        match r.offer {
            Offer::NeedsTools => "Needs tools on your computer. Can't be offered yet.",
            // Dee, 17 Dec (C102): the app's words.
            Offer::Refused => {
                "Can't be offered. Batonly lends only a skill that is one short file of plain instructions. This one isn't."
            }
            Offer::Offerable => "",
        }
    }
}

/// "Something else" never set (Dee, 17 Dec).
const NOT_SET_ON: &str =
    "on (not set yet; a friend let in with six words before this version keeps their own setting)";
/// "Ask me before each task" never set (Dee, 17 Dec).
const NOT_SET_OFF: &str =
    "off (not set yet; a friend let in with six words before this version keeps their own setting)";

/// The labels cards of `agent` are drafted from, as the connector's next
/// start lists them (N20): a skill `connector.toml` names, by its name
/// there; any other by its readable name (`cards::readable_name`, which
/// [`sentence_now`] falls back to). An unreadable config names none.
fn labels_in(cdir: &Path, agent: &str) -> std::collections::BTreeMap<String, crate::cards::Label> {
    crate::daemon::ConnectorConfig::load(&cdir.join("connector.toml"))
        .map(|c| {
            c.agents
                .iter()
                .filter(|a| a.id == agent)
                .flat_map(|a| a.skills.iter().map(|s| (s.id.clone(), s.label())))
                .collect()
        })
        .unwrap_or_default()
}

/// The sentence `skill`'s card has now, as the terminal writes it (gaps in
/// square brackets): the owner's, else the drafted one, as the app's card
/// shows it (`cards::sentence_of`).
fn sentence_now(
    rec: Option<&super::OwnerSwitches>,
    labels: &std::collections::BTreeMap<String, crate::cards::Label>,
    skill: &str,
) -> String {
    let label = labels
        .get(skill)
        .cloned()
        .unwrap_or_else(|| crate::cards::Label {
            name: crate::cards::readable_name(skill),
        });
    let setting = rec.and_then(|r| r.cards.get(skill));
    let (s, _) = crate::cards::sentence_of(setting, skill, &label);
    crate::cards::owner_sentence::shown(&s)
}

/// "on" or "off": a card's "Friends can add a file" in the record.
fn rec_files(rec: Option<&super::OwnerSwitches>, skill: &str) -> &'static str {
    if rec
        .and_then(|r| r.cards.get(skill))
        .is_some_and(|c| c.files)
    {
        "on"
    } else {
        "off"
    }
}

/// `batonly connector skills list <agent>`.
///
/// # Errors
///
/// The skills or the record can't be read, or output fails.
pub fn list(cdir: &Path, roots: &[Root], agent: &str, out: &mut dyn Write) -> Result<(), String> {
    let io = |e: io::Error| e.to_string();
    let (rows, gone) = super::rows_and_withdrawn(cdir, roots, agent)?;
    let cdir_rec = super::load(cdir, agent)?;
    let labels = labels_in(cdir, agent);
    // A skill withdrawn just now: whose cards it no longer holds back.
    for l in super::withdrawn_lines(cdir, agent, &gone) {
        writeln!(out, "{l}").map_err(io)?;
    }
    if roots.is_empty() {
        // Dee, 17 Dec (C102).
        writeln!(out, "This agent has no skills to offer.").map_err(io)?;
    }
    for r in &rows {
        let on = if r.on { "on " } else { "off" };
        let line = match (state_words(r), &r.why) {
            ("", _) => r.description.clone().unwrap_or_default(),
            // The check's own words next to the refusal, so the owner can
            // fix the skill.
            // A file name in it may hold control characters: never sent
            // to the terminal as they are.
            (w, Some(why)) if !r.changed => {
                let why: String = why
                    .chars()
                    .map(|c| if c.is_control() { '?' } else { c })
                    .collect();
                format!("{w} Why: {why}.")
            }
            (w, _) => w.to_owned(),
        };
        writeln!(out, "{on}  {}  {line}", r.name).map_err(io)?;
        // C102: the card's sentence (Dee, 17 Dec) and its file switch, for
        // a skill that is on.
        if r.on {
            let sentence = sentence_now(cdir_rec.as_ref(), &labels, &r.name);
            writeln!(out, "     Sentence: \u{201c}{sentence}\u{201d}").map_err(io)?;
            let files = rec_files(cdir_rec.as_ref(), &r.name);
            writeln!(out, "     Friends can add a file: {files}").map_err(io)?;
        }
    }
    if rows.is_empty() && !roots.is_empty() {
        writeln!(out, "No skills found in:").map_err(io)?;
        for r in roots {
            writeln!(out, "  {}", r.dir.display()).map_err(io)?;
        }
    }
    let rec = super::load(cdir, agent)?;
    // Not set yet: what the app shows ("Something else" on, "Ask me
    // before each task" off), and who keeps their own (Dee, 17 Dec).
    let word = |v: Option<bool>, unset: &'static str| match v {
        Some(true) => "on",
        Some(false) => "off",
        None => unset,
    };
    writeln!(
        out,
        "Something else: {}\nAsk me before each task: {}",
        word(rec.as_ref().and_then(|r| r.something_else), NOT_SET_ON),
        word(rec.as_ref().and_then(|r| r.ask_each_task), NOT_SET_OFF),
    )
    .map_err(io)
}

/// `batonly connector skills on <agent> <skill>`: print the skill whole,
/// ask (unless `yes`), then switch it on, pinned to the text shown.
/// Returns whether it was switched on.
///
/// # Errors
///
/// A message for the owner.
pub fn on(
    cdir: &Path,
    roots: &[Root],
    agent: &str,
    name: &str,
    yes: bool,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<bool, String> {
    let io = |e: io::Error| e.to_string();
    let s = super::preview(roots, name).map_err(|e| e.message)?;
    writeln!(
        out,
        "=== Skill {} ({}) ===\n{}\n=== end of {} ===",
        s.name,
        s.sha256,
        s.text.trim_end(),
        s.name
    )
    .map_err(io)?;
    writeln!(
        out,
        "\nThe FULL TEXT above reaches the shared agent's model on every task. Friends can\nget your agent to repeat what a skill says. Keep anything secret out of the\nskills you switch on."
    )
    .map_err(io)?;
    // The friends whose access leaves it out, before the owner's yes (Dee:
    // no second question; doing nothing leaves them as they are).
    let left_out = match super::held_back_by(cdir, agent, name) {
        Ok(f) => super::held_back::left_out_lines(name, &f),
        Err(e) => vec![format!("error: the grants could not be read: {e}")],
    };
    if !left_out.is_empty() {
        writeln!(out).map_err(io)?;
        for l in left_out {
            writeln!(out, "{l}").map_err(io)?;
        }
    }
    if !yes {
        write!(out, "\nSwitch {name} on for {agent}? [y/N] ").map_err(io)?;
        out.flush().map_err(io)?;
        let mut line = String::new();
        input.read_line(&mut line).map_err(io)?;
        if !matches!(line.trim(), "y" | "Y" | "yes" | "YES" | "Yes") {
            writeln!(out, "Not switched on.").map_err(io)?;
            return Ok(false);
        }
    }
    super::switch_on(cdir, roots, agent, name, Some(&s.sha256)).map_err(|e| e.message)?;
    writeln!(out, "{name} is on. {}", applies(cdir)).map_err(io)?;
    Ok(true)
}

/// `batonly connector skills off <agent> <skill>`.
///
/// # Errors
///
/// A message for the owner.
pub fn off(cdir: &Path, agent: &str, name: &str, out: &mut dyn Write) -> Result<(), String> {
    let io = |e: io::Error| e.to_string();
    let was = super::switch_off(cdir, agent, name).map_err(|e| e.message)?;
    if !was {
        return writeln!(out, "{name} was not on.").map_err(io);
    }
    // Whose cards it no longer holds back, in Dee's words, then the rest
    // of the answer; with nobody held back the answer alone.
    let (held, failed) = match super::held_back_by(cdir, agent, name) {
        Ok(f) => (super::held_back::switched_off_lines(name, &f), None),
        Err(e) => (Vec::new(), Some(e)),
    };
    if held.is_empty() {
        writeln!(
            out,
            "{name} is off. Friends' cards for it are refused from now on; {}",
            applies(cdir)
        )
        .map_err(io)?;
        if let Some(e) = failed {
            writeln!(out, "error: the grants could not be read: {e}").map_err(io)?;
        }
        return Ok(());
    }
    for l in held {
        writeln!(out, "{l}").map_err(io)?;
    }
    writeln!(
        out,
        "Friends' cards for it are refused from now on; {}",
        applies(cdir)
    )
    .map_err(io)
}

/// `batonly connector skills something-else|ask <agent> on|off`.
///
/// # Errors
///
/// A message for the owner.
pub fn set(
    cdir: &Path,
    agent: &str,
    which: Switch,
    on: bool,
    out: &mut dyn Write,
) -> Result<(), String> {
    let label = match which {
        Switch::SomethingElse => {
            super::set_something_else(cdir, agent, on)?;
            "Something else"
        }
        Switch::AskEachTask => {
            super::set_ask_each_task(cdir, agent, on)?;
            "Ask me before each task"
        }
    };
    let word = if on { "on" } else { "off" };
    writeln!(
        out,
        "{label} is {word}. It applies from each friend's next card."
    )
    .map_err(|e| e.to_string())
}

/// `batonly connector skills files <agent> <skill> on|off`: "Friends can add
/// a file" on one card of a skill that is switched on, through the same
/// check and the same function as the app's `card.files_on` and
/// `card.files_off` (C102, #1822). The typed command is the owner's yes
/// (as the other switches here): on widens what a friend may send, off only
/// narrows (a card already waiting with a file then ends at its start,
/// card.md rule 8).
///
/// # Errors
///
/// A message for the owner.
pub fn set_files(
    cdir: &Path,
    agent: &str,
    skill: &str,
    on: bool,
    out: &mut dyn Write,
) -> Result<(), String> {
    // The agent first: it is echoed below, and only a plain ID is.
    crate::mode3::template::check_agent_id(agent)?;
    if !crate::shared_skills::valid_name(skill) {
        // Dee's quotation marks for a plain name; anything else is shown
        // escaped and cut, never sent to the terminal as it is.
        let shown = if skill.len() <= 64 && skill.chars().all(|c| c.is_ascii_graphic()) {
            format!("\u{201c}{skill}\u{201d}")
        } else {
            batonly_core::log::untrusted(skill)
        };
        return Err(format!(
            "{shown} is not one of this agent's skills. To see them: batonly connector skills list {agent}"
        ));
    }
    if !super::is_switched_on(cdir, agent, skill)? {
        return Err(format!(
            "{skill} is not switched on for {agent}, so there is nothing to add a file to. Switch it on first: batonly connector skills on {agent} {skill}"
        ));
    }
    super::set_card_files(cdir, agent, skill, on)?;
    // Dee's words (16 Dec 2026): the switch's name in quotation marks; off
    // also names the one card the owner would be surprised by.
    let line = if on {
        format!(
            "\u{201c}Friends can add a file\u{201d} is on for {skill}. It applies from each friend's next card."
        )
    } else {
        format!(
            "\u{201c}Friends can add a file\u{201d} is off for {skill}. It applies from each friend's next card. A card that is already waiting with a file on it is refused when it starts."
        )
    };
    writeln!(out, "{line}").map_err(|e| e.to_string())
}

/// Why `batonly connector skills sentence` saved nothing: the line for
/// the owner, and the code for the details line, or `None` for a sentence
/// the app has a line of its own for (the line is then the whole answer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotSaved {
    /// What the owner reads.
    pub line: &'static str,
    /// The code the details line names (`Batonly stopped at: <code>`).
    pub code: Option<&'static str>,
}

/// The app's line for a sentence it refuses, by code (Dee, C45;
/// `apps/desktop/src/lib/offer.ts`, `sentenceLine`), else "wasn't saved".
fn sentence_line(code: &'static str) -> NotSaved {
    use crate::cards::owner_sentence as os;
    let line = match code {
        os::GAP_EMPTY => {
            "Every gap needs a few words that say what goes there, such as \"what you need\"."
        }
        os::TOO_LONG => "This sentence is too long. Shorten it.",
        os::HINT_TOO_LONG => "This hint is too long. Keep it to a few words.",
        os::HIDDEN => {
            "Something in this sentence can't be used. Delete it and type it again by hand."
        }
        os::REFUSED => {
            "Batonly can't use the sentence as typed. Keep it short, and give every gap a few words."
        }
        other => {
            return NotSaved {
                line: SENTENCE_NOT_SAVED,
                code: Some(other),
            };
        }
    };
    NotSaved { line, code: None }
}

/// The sentence could not be saved for another reason (Dee).
pub const SENTENCE_NOT_SAVED: &str = "The sentence wasn't saved. Friends still see it as it was.";

/// `batonly connector skills sentence <agent> <skill> '<sentence>'`: the
/// owner's own sentence for one card of a skill that is switched on, gaps
/// in square brackets (`Plan a trip to [where]`), through the same checks
/// as the app's card (`cards::owner_sentence::to_save`, then the check and
/// the function of `card.sentence_set`: `is_switched_on`,
/// `set_card_sentence`). The app asks nothing before saving, so neither
/// does this (Dee, 17 Dec: the typed command saves on one run).
///
/// # Errors
///
/// [`NotSaved`]: nothing was written.
pub fn set_sentence(
    cdir: &Path,
    agent: &str,
    skill: &str,
    typed: &str,
    out: &mut dyn Write,
) -> Result<(), NotSaved> {
    let s = crate::cards::owner_sentence::parse(typed)
        .and_then(crate::cards::owner_sentence::to_save)
        .map_err(sentence_line)?;
    let failed = |code: &'static str| NotSaved {
        line: SENTENCE_NOT_SAVED,
        code: Some(code),
    };
    // A name that is not a skill, or a skill not switched on, is the app's
    // `skill_not_found` (its card has no line of its own for it).
    if !crate::shared_skills::valid_name(skill) {
        return Err(failed("skill_not_found"));
    }
    match super::is_switched_on(cdir, agent, skill) {
        Ok(true) => {}
        Ok(false) => return Err(failed("skill_not_found")),
        Err(_) => return Err(failed("store_error")),
    }
    let shown = crate::cards::owner_sentence::shown(&s);
    super::set_card_sentence(cdir, agent, skill, Some(s)).map_err(|_| failed("store_error"))?;
    // Dee, 17 Dec.
    writeln!(out, "Saved. Friends see: \u{201c}{shown}\u{201d}").map_err(|_| failed("output"))
}

/// The two switches for the whole agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    /// "Something else".
    SomethingElse,
    /// "Ask me before each task".
    AskEachTask,
}

/// When a skill change reaches the shared agent.
fn applies(cdir: &Path) -> &'static str {
    let data_dir = cdir.parent().unwrap_or(cdir);
    if crate::daemon::is_running(data_dir) {
        "The running connector applies it when no card is with the agent."
    } else {
        "It applies when the connector starts."
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owner_skills::RootKind;

    #[test]
    fn on_prints_the_text_and_asks() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        let d = src.join("tone");
        std::fs::create_dir_all(&d).unwrap();
        let text = "---\nname: tone\ndescription: Calm\n---\nAlways answer calmly.\n";
        std::fs::write(d.join("SKILL.md"), text).unwrap();
        let roots = [Root {
            kind: RootKind::OpenclawManaged,
            dir: src,
        }];
        let cdir = t.path().join("connector");
        std::fs::create_dir_all(&cdir).unwrap();
        let mut out = Vec::new();
        assert!(
            !on(
                &cdir,
                &roots,
                "research",
                "tone",
                false,
                &mut &b"n\n"[..],
                &mut out
            )
            .unwrap()
        );
        let shown = String::from_utf8(out).unwrap();
        assert!(
            shown.contains("Always answer calmly.") && shown.contains("FULL TEXT"),
            "{shown}"
        );
        assert!(super::super::view(&cdir, "research").unwrap().on.is_empty());
        let mut out = Vec::new();
        assert!(
            on(
                &cdir,
                &roots,
                "research",
                "tone",
                false,
                &mut &b"y\n"[..],
                &mut out
            )
            .unwrap()
        );
        assert!(
            super::super::view(&cdir, "research")
                .unwrap()
                .on
                .contains("tone")
        );
        let mut out = Vec::new();
        list(&cdir, &roots, "research", &mut out).unwrap();
        let shown = String::from_utf8(out).unwrap();
        assert!(shown.contains("on   tone  Calm"), "{shown}");
        let mut out = Vec::new();
        set(&cdir, "research", Switch::SomethingElse, true, &mut out).unwrap();
        off(&cdir, "research", "tone", &mut out).unwrap();
        let v = super::super::view(&cdir, "research").unwrap();
        assert!(v.on.is_empty());
        assert_eq!(v.something_else, Some(true));
    }

    /// The terminal names the friends a skill holds back: before the yes
    /// when switching on, after "is off", and in the list when a changed
    /// source withdrew it (Dee's words; a friend without a name here).
    #[test]
    fn the_terminal_names_the_friends_a_skill_holds_back() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        let d = src.join("tone");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("SKILL.md"),
            "---\nname: tone\ndescription: Calm\n---\nAlways answer calmly.\n",
        )
        .unwrap();
        let roots = [Root {
            kind: RootKind::OpenclawManaged,
            dir: src,
        }];
        let cdir = t.path().join("connector");
        std::fs::create_dir_all(&cdir).unwrap();
        // One friend whose grant does not name `tone`: its default, never.
        let peer = crate::sharing::tests::dev(1);
        let mut g = crate::sharing::tests::grant(
            &peer,
            &["research"],
            batonly_core::grant::GrantStatus::Active,
        );
        g.expires_at = None;
        let store = crate::store::TaskStore::open(&cdir.join("tasks.sqlite")).unwrap();
        assert!(store.put_grant(&g).unwrap());
        crate::daemon::wire::WireStore::open(&cdir.join("wire.sqlite"))
            .unwrap()
            .set_meta(&format!("grant/{peer}"), g.grant_id.as_str())
            .unwrap();
        let short: String = peer.as_str().chars().take(8).collect();
        let who = format!("friend with no name (device {short}\u{2026})");

        let mut out = Vec::new();
        assert!(
            !on(
                &cdir,
                &roots,
                "research",
                "tone",
                false,
                &mut &b"n\n"[..],
                &mut out
            )
            .unwrap()
        );
        let shown = String::from_utf8(out).unwrap();
        let left = format!(
            "tone stays off for now, so that friend's cards work as before. It starts once that friend's access ends or you let that friend use it.\nTo let that friend use it: batonly grant issue {peer} --skill tone=auto\n"
        );
        let at = shown.find(&left).unwrap_or_else(|| panic!("{shown}"));
        assert!(at < shown.find("Switch tone on").unwrap(), "{shown}");

        let mut out = Vec::new();
        off(&cdir, "research", "tone", &mut out).unwrap();
        // Not on: nobody to name.
        assert_eq!(String::from_utf8(out).unwrap(), "tone was not on.\n");
        on(
            &cdir,
            &roots,
            "research",
            "tone",
            true,
            &mut &b""[..],
            &mut Vec::new(),
        )
        .unwrap();
        let mut out = Vec::new();
        off(&cdir, "research", "tone", &mut out).unwrap();
        let shown = String::from_utf8(out).unwrap();
        assert!(
            shown.starts_with(&format!(
                "tone is off. Cards from a {who} are no longer held back by it.\nFriends' cards for it are refused from now on; "
            )),
            "{shown}"
        );

        // Switched on again, then its file changes: the list says it.
        on(
            &cdir,
            &roots,
            "research",
            "tone",
            true,
            &mut &b""[..],
            &mut Vec::new(),
        )
        .unwrap();
        std::fs::write(
            d.join("SKILL.md"),
            "---\nname: tone\ndescription: Calm\n---\nAnswer loudly.\n",
        )
        .unwrap();
        let mut out = Vec::new();
        list(&cdir, &roots, "research", &mut out).unwrap();
        let shown = String::from_utf8(out).unwrap();
        assert!(
            shown.starts_with(&format!(
                "tone changed since you switched it on, so friends don't get it until you switch it on again. Cards from a {who} are no longer held back by it.\n"
            )),
            "{shown}"
        );
        // Said once: the next list has only the row.
        let mut out = Vec::new();
        list(&cdir, &roots, "research", &mut out).unwrap();
        assert!(!String::from_utf8(out).unwrap().contains("held back"));
    }
}
