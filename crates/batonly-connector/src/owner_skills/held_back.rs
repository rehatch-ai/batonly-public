//! The friends a switched-on skill holds back, and the terminal's and the
//! log's words for them (C19 follow-up).
//!
//! The list names friends whose active grant leaves a switched-on skill
//! out: on a per-requester agent the friend's old copy keeps working and
//! does not get the later skill; on a shared agent the skill stays off
//! until no live grant holds it, or loads and waits for an explicit `ask`.
//!
//! Who counts: a peer with an active, unexpired grant for the agent that
//! allows Mode 1 or 2. A pairing the owner marked as their own device is
//! left out, of the list and of its count (one whose pairing file can't
//! be read counts as a friend with no name). Names are the pairings'
//! names, cleaned to text only ([`crate::notices::clean_text`]); a friend
//! without one is named by [`nameless`] alone. Everything here is text
//! only: names lose their control and invisible characters and their
//! line breaks.

use std::collections::BTreeMap;
use std::path::Path;

use batonly_core::grant::{Grant, GrantStatus, SkillPolicy};
use batonly_core::types::{DeviceId, Mode, Timestamp};

/// How many friends a list names before "and N more".
pub const LISTED: usize = 5;

/// What a held-back friend's cards do while the skill is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    /// The friend does not get the skill: the grant marks it `never`, or
    /// leaves it out with a silent default of `never` or `ask`.
    Refused,
    /// The grant names the skill `ask`: when the skill is loaded, every
    /// card waits for the owner as before (on a per-requester copy the
    /// carried `ask` applies to every task; on a shared agent the skill
    /// stays loaded unless another friend leaves it out).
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
    /// The agent is served with a copy per requester: the friend keeps
    /// what they had and does not get the later skill. `false` on a shared
    /// agent, where the skill stays off until no live grant holds it.
    pub own_copy: bool,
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
    let mut friends = from_grants(&grants, &pairings, agent, skill, Timestamp::now());
    let own_copy = crate::daemon::ConnectorConfig::load(
        &crate::daemon::connector_dir(data_dir).join("connector.toml"),
    )
    .is_ok_and(|c| c.isolation_of(agent) == crate::daemon::config::Isolation::PerRequester);
    for f in &mut friends {
        f.own_copy = own_copy;
    }
    Ok(friends)
}

/// How a grant's policy for `skill` treats a friend: an explicit `ask`
/// waits for the owner as before; an explicit `never` or a skill the grant
/// leaves out with default `never` or `ask` is left out; explicit `auto`
/// or an unlisted skill with default `auto` is allowed.
fn held_of(a: &batonly_core::grant::AgentGrant, skill: &str) -> Option<Held> {
    match a.skills.get(skill).copied() {
        Some(SkillPolicy::Auto) => None,
        Some(SkillPolicy::Ask) => Some(Held::Waits),
        Some(SkillPolicy::Never) => Some(Held::Refused),
        None => match a.default_skill_policy {
            SkillPolicy::Auto => None,
            SkillPolicy::Never | SkillPolicy::Ask => Some(Held::Refused),
        },
    }
}

/// Whether a skill must be held back from a shared agent (one workspace or
/// `SOUL.md` serves every friend): any active, unexpired Mode 1/2 grant
/// leaves it out (`never`, or an unlisted skill with default `never` or
/// `ask`). An explicit `ask` the grant names is not held back: the skill
/// loads and that friend's cards wait for the owner as today (an explicit
/// ask is honoured). Used by [`load_all_shared_skills_for_start`].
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
        matches!(held_of(a, skill), Some(Held::Refused))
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
            let held = held_of(a, skill)?;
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
                own_copy: false,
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

/// The `grant issue` line for `f`: widen that friend's access for `skill`.
fn let_line(skill: &str, f: &Friend) -> String {
    match who(f) {
        Who::Named(n) => format!(
            "To let {n} use it: batonly grant issue {} --skill {skill}=auto",
            f.arg
        ),
        Who::Nameless(_, _) => format!(
            "To let that friend use it: batonly grant issue {} --skill {skill}=auto",
            f.arg
        ),
    }
}

/// An explicit `ask` on a loaded skill: that friend's cards wait as today.
fn wait_line(skill: &str, f: &Friend) -> String {
    match who(f) {
        Who::Named(n) => format!(
            "{n}'s access leaves out {skill}. While it's on, every card from {n} waits for you."
        ),
        Who::Nameless(start, _) => format!(
            "{start} has access that leaves out {skill}. While it's on, every card from that friend waits for you."
        ),
    }
}

/// A friend whose grant leaves `skill` out: on a per-requester copy they
/// keep what they had; on a shared agent the skill stays off for now.
fn refused_line(skill: &str, f: &Friend) -> String {
    if f.own_copy {
        match who(f) {
            Who::Named(n) => format!(
                "{n} keeps what they had and does not get {skill}. Their cards work as before. People you invite from now on get it."
            ),
            Who::Nameless(_, _) => format!(
                "That friend keeps what they had and does not get {skill}. Their cards work as before. People you invite from now on get it."
            ),
        }
    } else {
        match who(f) {
            Who::Named(n) => format!(
                "{skill} stays off for now, so {n}'s cards work as before. It starts once {n}'s access ends or you let {n} use it."
            ),
            Who::Nameless(_, _) => format!(
                "{skill} stays off for now, so that friend's cards work as before. It starts once that friend's access ends or you let that friend use it."
            ),
        }
    }
}

/// What the terminal prints before "Switch it on?": the friends whose
/// access leaves `skill` out. Empty when there are none. A per-requester
/// friend keeps what they had (the later skill never reaches that copy);
/// a shared agent holds the skill off until no live grant leaves it out;
/// an explicit `ask` keeps its existing wait line.
#[must_use]
pub fn left_out_lines(skill: &str, friends: &[Friend]) -> Vec<String> {
    match friends {
        [] => Vec::new(),
        [f] => {
            let first = match f.held {
                Held::Waits => wait_line(skill, f),
                Held::Refused => refused_line(skill, f),
            };
            vec![first, let_line(skill, f)]
        }
        many => many_left_out_lines(skill, many),
    }
}

/// [`left_out_lines`] for several friends: Dee's exact shared stay-off
/// wording when any friend on a shared agent leaves it out, each own-copy
/// friend's own outcome, and the wait list when everyone is on explicit ask.
fn many_left_out_lines(skill: &str, many: &[Friend]) -> Vec<String> {
    let all_refused = many.iter().all(|f| f.held == Held::Refused);
    let all_own = many.iter().all(|f| f.own_copy);
    let on_shared = many.iter().any(|f| !f.own_copy);
    let any_refused = many.iter().any(|f| f.held == Held::Refused);
    if all_refused && all_own {
        return vec![
            format!(
                "{} friends keep what they had and do not get {skill}. Their cards work as before. People you invite from now on get it.",
                many.len()
            ),
            format!("To let one use it: batonly grant issue <friend> --skill {skill}=auto"),
        ];
    }
    if on_shared && any_refused {
        // A shared agent holds the skill off for everyone while any friend
        // leaves it out, so cards work as before; an explicit ask does not
        // make them wait while the skill is off.
        return vec![
            format!(
                "{skill} stays off for now, so your friends' cards work as before. It starts once none of them leaves it out: end their access or let each use it."
            ),
            format!("To let one use it: batonly grant issue <friend> --skill {skill}=auto"),
        ];
    }
    if all_own && any_refused {
        // A copy per requester: each friend keeps exactly what their own
        // grant had; mixed friends get their own line.
        let mut out = Vec::new();
        for f in many.iter().take(LISTED) {
            out.push(match f.held {
                Held::Refused => refused_line(skill, f),
                Held::Waits => wait_line(skill, f),
            });
        }
        if many.len() > LISTED {
            out.push(format!(
                "and {} more (batonly grant list)",
                many.len() - LISTED
            ));
        }
        out.push(format!(
            "To let one use it: batonly grant issue <friend> --skill {skill}=auto"
        ));
        return out;
    }
    let mut out = vec![format!(
        "{} friends' access leaves out {skill}. While it's on:",
        many.len()
    )];
    for f in many.iter().take(LISTED) {
        out.push(format!("  {}: every card waits for you", label(f)));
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
