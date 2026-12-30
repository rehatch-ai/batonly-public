//! The friends a switched-on skill holds back, and the terminal's and the
//! log's words for them (C19 follow-up; Dee's words, 14 Dec).
//!
//! A switched-on skill is loaded into every card's prompt, so in Modes 1
//! and 2 a friend whose grant does not let them use it (its own policy for
//! the skill, or the grant's default, is `never` or `ask`) has every card
//! refused or waiting while it is on ([`crate::policy`]'s loaded skills).
//! "Held back" covers both, and stays true with "Ask me before each task"
//! on.
//!
//! Who counts: a peer with an active, unexpired grant for the agent that
//! allows Mode 1 or 2. A pairing the owner marked as their own device is
//! left out, of the list and of its count (one whose pairing file can't
//! be read counts as a friend with no name). Names are the pairings'
//! names, cleaned to text only ([`crate::notices::clean_text`]); a friend
//! without one is named by
//! [`nameless`] alone. Everything here is text only: names lose their
//! control and invisible characters and their line breaks.

use std::collections::BTreeMap;
use std::path::Path;

use batonly_core::grant::{Grant, GrantStatus, SkillPolicy};
use batonly_core::types::{DeviceId, Mode, Timestamp};

/// How many friends a list names before "and N more".
pub const LISTED: usize = 5;

/// What a held-back friend's cards do while the skill is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    /// The grant's policy for the skill is `never`: every card is refused.
    Refused,
    /// It is `ask`: every card waits for the owner.
    Waits,
}

/// One friend a skill holds back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Friend {
    /// The friend's device ID.
    pub peer: DeviceId,
    /// The pairing's name, cleaned (`None`: no name, or nothing visible
    /// left of it).
    pub name: Option<String>,
    /// What the friend's cards do.
    pub held: Held,
    /// What `batonly grant issue` takes for this friend, for the command
    /// line: the name when it is a plain word that names only this device,
    /// else the full device ID.
    pub arg: String,
}

/// A paired device as these lists need it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pairing {
    /// Its device ID.
    pub peer: DeviceId,
    /// Its name as stored (untrusted).
    pub name: Option<String>,
    /// The owner marked it as their own device.
    pub own_device: bool,
}

/// The friends `skill` of `agent` holds back, read from the stores under
/// `data_dir` (the grants read-only, as `grant list` reads them).
///
/// # Errors
///
/// The grants can't be read.
pub fn held_back(data_dir: &Path, agent: &str, skill: &str) -> Result<Vec<Friend>, String> {
    let grants = crate::daemon::list_grants(data_dir).map_err(|e| e.to_string())?;
    let pairings: Vec<Pairing> = batonly_relay_client::device_dir::DataDir::new(data_dir)
        .load_peers()
        .0
        .into_iter()
        .map(|p| Pairing {
            peer: p.record.device_id,
            name: p.record.name,
            own_device: p.record.own_device,
        })
        .collect();
    Ok(from_grants(
        &grants,
        &pairings,
        agent,
        skill,
        Timestamp::now(),
    ))
}

/// Whether any active, unexpired grant for `agent` that allows Mode 1 or 2
/// marks `skill` `never` or `ask` (its own policy, else its default). Used
/// where one copy serves every requester ([`load_all_shared_skills_for_start`]).
#[must_use]
pub fn holds_back(grants: &[(DeviceId, Grant)], agent: &str, skill: &str, now: Timestamp) -> bool {
    grants.iter().any(|(_, g)| {
        if g.status != GrantStatus::Active || g.is_expired_at(now) {
            return false;
        }
        let Some(a) = g.agent(agent) else {
            return false;
        };
        if !a
            .modes
            .iter()
            .any(|m| matches!(m, Mode::BHosts | Mode::APaysTokens))
        {
            return false;
        }
        matches!(
            a.skill_policy(Some(skill)),
            SkillPolicy::Never | SkillPolicy::Ask
        )
    })
}

/// [`held_back`] from what was read: named friends first (by name), then
/// those without a name (by device ID).
#[must_use]
pub fn from_grants(
    grants: &[(DeviceId, Grant)],
    pairings: &[Pairing],
    agent: &str,
    skill: &str,
    now: Timestamp,
) -> Vec<Friend> {
    let by_peer: BTreeMap<&DeviceId, &Pairing> = pairings.iter().map(|p| (&p.peer, p)).collect();
    let mut out: Vec<Friend> = grants
        .iter()
        .filter(|(_, g)| g.status == GrantStatus::Active && !g.is_expired_at(now))
        .filter(|(peer, _)| !by_peer.get(peer).is_some_and(|p| p.own_device))
        .filter_map(|(peer, g)| {
            let a = g.agent(agent)?;
            if !a
                .modes
                .iter()
                .any(|m| matches!(m, Mode::BHosts | Mode::APaysTokens))
            {
                return None;
            }
            let held = match a.skill_policy(Some(skill)) {
                SkillPolicy::Never => Held::Refused,
                SkillPolicy::Ask => Held::Waits,
                SkillPolicy::Auto => return None,
            };
            let raw = by_peer.get(peer).and_then(|p| p.name.as_deref());
            let name = raw.and_then(clean_name);
            let arg = match raw {
                Some(r) if command_word(r, peer, pairings) => r.to_owned(),
                _ => peer.to_string(),
            };
            Some(Friend {
                peer: peer.clone(),
                name,
                held,
                arg,
            })
        })
        .collect();
    out.sort_by(|a, b| match (&a.name, &b.name) {
        (Some(x), Some(y)) => x.cmp(y).then_with(|| a.peer.cmp(&b.peer)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.peer.cmp(&b.peer),
    });
    out
}

/// A pairing's name as text only: hidden characters dropped, line breaks
/// made spaces, capped at the pairing name's length; `None` when nothing
/// is left.
fn clean_name(raw: &str) -> Option<String> {
    let n = crate::notices::clean_text(raw, batonly_core::pairing::MAX_NAME_CHARS);
    (!n.is_empty()).then_some(n)
}

/// Whether `name` can stand for `peer` in `batonly grant issue`: one plain
/// word a shell passes as it is, not an option, and naming no other paired
/// device (`find_peer` takes a name or the start of a device ID).
fn command_word(name: &str, peer: &DeviceId, pairings: &[Pairing]) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && pairings.iter().all(|p| {
            p.peer == *peer
                || !(p.name.as_deref() == Some(name)
                    || p.peer.as_str() == name
                    || (name.len() >= 4 && p.peer.as_str().starts_with(name)))
        })
}

/// A friend without a name, at the start of a sentence and inside one.
/// The one place these words are made: when the device's kind is kept
/// (C13, C49), "An iPhone (device `ORzrGjr8…`)" replaces them, and the
/// sentences that use [`Who::Nameless`] go back to the named form.
fn nameless(peer: &DeviceId) -> (String, String) {
    let short: String = peer.as_str().chars().take(8).collect();
    (
        format!("A friend with no name (device {short}\u{2026})"),
        format!("a friend with no name (device {short}\u{2026})"),
    )
}

/// How a friend is named in a sentence.
enum Who {
    Named(String),
    /// At the start of a sentence, and inside one.
    Nameless(String, String),
}

fn who(f: &Friend) -> Who {
    if let Some(n) = &f.name {
        Who::Named(n.clone())
    } else {
        let (start, inside) = nameless(&f.peer);
        Who::Nameless(start, inside)
    }
}

/// The friend's label at the start of a list line.
fn label(f: &Friend) -> String {
    match who(f) {
        Who::Named(n) => n,
        Who::Nameless(start, _) => start,
    }
}

/// What the terminal prints before "Switch it on?": the friends whose
/// access leaves `skill` out. Empty when there are none.
#[must_use]
pub fn left_out_lines(skill: &str, friends: &[Friend]) -> Vec<String> {
    match friends {
        [] => Vec::new(),
        [f] => {
            let ends = match f.held {
                Held::Refused => "is refused",
                Held::Waits => "waits for you",
            };
            match who(f) {
                Who::Named(n) => vec![
                    format!(
                        "{n}'s access leaves out {skill}. While it's on, every card from {n} {ends}."
                    ),
                    format!(
                        "To let {n} use it: batonly grant issue {} --skill {skill}=auto",
                        f.arg
                    ),
                ],
                Who::Nameless(start, _) => vec![
                    format!(
                        "{start} has access that leaves out {skill}. While it's on, every card from that friend {ends}."
                    ),
                    format!(
                        "To let that friend use it: batonly grant issue {} --skill {skill}=auto",
                        f.arg
                    ),
                ],
            }
        }
        many => {
            let mut out = vec![format!(
                "{} friends' access leaves out {skill}. While it's on:",
                many.len()
            )];
            for f in many.iter().take(LISTED) {
                let does = match f.held {
                    Held::Refused => "every card is refused",
                    Held::Waits => "every card waits for you",
                };
                out.push(format!("  {}: {does}", label(f)));
            }
            if many.len() > LISTED {
                out.push(format!(
                    "  and {} more (batonly grant list)",
                    many.len() - LISTED
                ));
            }
            out.push(format!(
                "To let one use it: batonly grant issue <friend> --skill {skill}=auto"
            ));
            out
        }
    }
}

/// The sentence (and list) that says these friends' cards are no longer
/// held back by a skill. Empty when there are none.
fn no_longer_held(friends: &[Friend]) -> Vec<String> {
    match friends {
        [] => Vec::new(),
        [f] => vec![match who(f) {
            Who::Named(n) => format!("{n}'s cards are no longer held back by it."),
            Who::Nameless(_, inside) => {
                format!("Cards from {inside} are no longer held back by it.")
            }
        }],
        many => {
            let mut out = vec!["These friends' cards are no longer held back by it:".to_owned()];
            for f in many.iter().take(LISTED) {
                out.push(format!("  {}", label(f)));
            }
            if many.len() > LISTED {
                out.push(format!("  and {} more", many.len() - LISTED));
            }
            out
        }
    }
}

/// What the log and the terminal say when `skill` was withdrawn because
/// its source changed. Empty when it held no friend back: the log's own
/// line and the list's row say the rest.
#[must_use]
pub fn withdrawn_lines(skill: &str, friends: &[Friend]) -> Vec<String> {
    let mut held = no_longer_held(friends);
    if held.is_empty() {
        return held;
    }
    let first = format!(
        "{skill} changed since you switched it on, so friends don't get it until you switch it on again. {}",
        held.remove(0)
    );
    std::iter::once(first).chain(held).collect()
}

/// What follows the terminal's answer to `skills off`. Empty when the
/// skill held no friend back.
#[must_use]
pub fn switched_off_lines(skill: &str, friends: &[Friend]) -> Vec<String> {
    let mut held = no_longer_held(friends);
    if held.is_empty() {
        return held;
    }
    let first = format!("{skill} is off. {}", held.remove(0));
    std::iter::once(first).chain(held).collect()
}

#[cfg(test)]
mod tests;
