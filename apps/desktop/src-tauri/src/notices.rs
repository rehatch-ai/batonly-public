//! What a desktop notification says about a task, and what a click on it
//! opens.
//!
//! Everything from the other side is untrusted and goes through [`plain`]:
//! the agent's and the device's names, the agent's question, and the task
//! title too (it is A's own text, but may be pasted). A notification never
//! carries a pairing link: nothing here reads the pairing session.

use batonly_client::model::{DisplayStatus, Payer, PeerStatus, PeerView, TaskView, reason};
use batonly_core::types::Usd;
use serde::{Deserialize, Serialize};

/// Most characters of a question, a task title and a name.
pub const QUESTION_MAX: usize = 180;
pub const TITLE_MAX: usize = 80;
pub const NAME_MAX: usize = 40;

/// What a click on a notification (or a tray menu line) opens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    /// The task with this local ID.
    Task { local_id: String },
    /// The list of tasks waiting for this computer's approval.
    Approvals,
    /// The window with its task list: a notice about several tasks.
    Inbox,
    /// "In your hand" in the main window (C46): a click on the notice for
    /// several cards while several of them wait (#1450, Dee, 15 Dec). Only
    /// `card_notice` opens it, never a notification's payload.
    Hand,
    /// Settings, at Sharing: only from the sharing icon's launch argument
    /// (`open_arg.rs`, #1316) and the `sharing` window's "See why" (C44
    /// part 2, `offer::invite::sharing_see_why`), never from a notification.
    SharingSettings,
    /// "Is everything ready?" (`ShareAgain` at its check), which offers
    /// "Remove them…" for OpenClaw settings the doctor refuses: only from
    /// the `sharing` window's "Show these settings"
    /// (`turn_on::sharing_show_check`, item 895), never from a notification.
    ShareCheck,
    /// The main window's box setup screen: only from the `sharing` window's
    /// "Continue" on the legacy box setup prompt
    /// (`turn_on::sharing_show_box_setup`), never from a notification.
    BoxSetup,
    /// A card notice (C71, #1534): its key ([`crate::card_notice`]). A click
    /// goes to `card_notice::clicked`, which opens the card's decision box
    /// (or the list, for several) only while it waits; no window is ever
    /// handed this target.
    Card { key: String },
}

/// The key the target travels under in a notification's extra payload.
pub const TARGET_KEY: &str = "batonly_target";

/// One notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub body: String,
    pub target: Target,
}

/// Most combining marks kept in a row: more than writing needs stack into
/// a tall smear over the lines around it.
const MARKS_MAX: usize = 2;

/// Characters that draw nothing but aren't white space to Unicode: the
/// Hangul fillers and the Braille blank. A name made of them would look
/// empty.
fn is_filler(c: char) -> bool {
    matches!(
        c,
        '\u{115F}' | '\u{1160}' | '\u{3164}' | '\u{FFA0}' | '\u{2800}'
    )
}

/// The general combining marks (the blocks "zalgo" text is made of). Marks
/// that scripts need (Arabic, Hebrew, Indic vowel signs) are not in these.
fn is_stacking_mark(c: char) -> bool {
    matches!(c,
        '\u{0300}'..='\u{036F}'
        | '\u{0483}'..='\u{0489}'
        | '\u{1AB0}'..='\u{1AFF}'
        | '\u{1DC0}'..='\u{1DFF}'
        | '\u{20D0}'..='\u{20FF}'
        | '\u{FE20}'..='\u{FE2F}')
}

/// Untrusted text as one plain line of at most `max` characters: no
/// control, direction (bidi) or other invisible characters
/// ([`batonly_core::text::is_hidden`], and the fillers it leaves), white
/// space runs (line breaks included) as one space, at most [`MARKS_MAX`]
/// stacking marks on a character, and `…` in place of what was cut.
#[must_use]
pub fn plain(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut kept = 0;
    let mut space = false;
    let mut marks = 0;
    for c in s.chars() {
        if c.is_whitespace() || is_filler(c) {
            space = true;
            continue;
        }
        if c.is_control() || batonly_core::text::is_hidden(c) {
            continue;
        }
        if is_stacking_mark(c) {
            marks += 1;
            // Also dropped with nothing to sit on.
            if marks > MARKS_MAX || kept == 0 || space {
                continue;
            }
        } else {
            marks = 0;
        }
        // A pending space counts too; none leads the line.
        let needed = usize::from(space && kept > 0) + 1;
        if kept + needed > max {
            // Room for the ellipsis: it replaces the last character kept.
            if kept == max {
                out.pop();
            }
            if max > 0 {
                out.truncate(out.trim_end().len());
                out.push('…');
            }
            return out;
        }
        if space && kept > 0 {
            out.push(' ');
        }
        space = false;
        out.push(c);
        kept += needed;
    }
    out
}

/// Notification text for a server that reads the body as markup: the
/// Desktop Notifications servers of Linux and the BSDs (`body-markup`,
/// `body-hyperlinks`). With `&`, `<` and `>` escaped, text from the other
/// side can't become a link or bold type, and a bare `&` can't make the
/// body invalid (some servers then show nothing).
#[must_use]
pub fn escape_markup(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
    out
}

/// A device ID as the app shows it next to a name (`format.ts`,
/// `shortId`): its first and last six characters, or all of a short one.
#[must_use]
pub fn short_id(id: &str) -> String {
    let chars: Vec<char> = id.chars().collect();
    if chars.len() <= 16 {
        return id.to_owned();
    }
    let start: String = chars[..6].iter().collect();
    let end: String = chars[chars.len() - 6..].iter().collect();
    format!("{start}…{end}")
}

/// Whether this platform's notification servers read the body as markup.
/// macOS and Windows show it as plain text (Windows sets it as inner
/// text), so nothing is escaped there. The title is plain text everywhere:
/// the specification has no markup in the summary.
pub const BODY_IS_MARKUP: bool = cfg!(all(unix, not(target_os = "macos")));

/// `body` as this platform's notification server must be given it.
#[must_use]
pub fn body_for(body: &str, markup: bool) -> String {
    if markup {
        escape_markup(body)
    } else {
        body.to_owned()
    }
}

/// Most characters of an agent's name in a title: the system cuts a long
/// title, and the status comes first.
pub const TITLE_NAME_MAX: usize = 24;

/// The agent's name for a title: always marked as an agent's name and in
/// quotes, whatever it is. The name comes from the other side's Agent
/// Card, and the system shows the notification as Batonly's: so a title
/// never starts with words the other side chose (audit AD-07).
fn agent_label(agent_name: &str) -> String {
    match quoted(agent_name, TITLE_NAME_MAX) {
        Some(n) => format!("agent {n}"),
        None => "an agent without a name".to_owned(),
    }
}

/// The device's (the other person's) name for a sentence. It is chosen on
/// the other device, so it is always marked as a device's name and in
/// quotes, whatever it is (audit AD-07).
fn peer_label(peer_name: &str) -> String {
    match quoted(peer_name, NAME_MAX) {
        Some(n) => format!("Device {n}"),
        None => "A paired device".to_owned(),
    }
}

/// `name` made plain and put in quotes, or nothing when nothing of it is
/// left. Nothing in it can close the quotes it is shown in and go on in
/// words that read as the app's ([`unquotable`]).
fn quoted(name: &str, max: usize) -> Option<String> {
    let n = unquotable(name, max);
    (!n.is_empty()).then(|| format!("“{n}”"))
}

/// Every character that can pass for a double quotation mark: the same
/// list as the window's (`format.ts`, `DOUBLE_QUOTES`).
fn is_double_quote(c: char) -> bool {
    matches!(
        c,
        '\u{0022}'
            | '\u{201C}'
            | '\u{201D}'
            | '\u{201E}'
            | '\u{201F}'
            | '\u{00AB}'
            | '\u{00BB}'
            | '\u{FF02}'
            | '\u{301D}'
            | '\u{301E}'
            | '\u{301F}'
            | '\u{275D}'
            | '\u{275E}'
            | '\u{2760}'
            | '\u{2033}'
            | '\u{2034}'
            | '\u{2057}'
            | '\u{2036}'
            | '\u{2037}'
            | '\u{02BA}'
            | '\u{02DD}'
            | '\u{02EE}'
            | '\u{02F6}'
            | '\u{05F4}'
            | '\u{2E42}'
            | '\u{3003}'
            | '\u{00A8}'
            | '\u{02F5}'
            | '\u{05F2}'
            | '\u{1425}'
            | '\u{309B}'
            | '\u{FF9E}'
            | '\u{1F676}'..='\u{1F678}'
    )
}

/// Every character that can pass for a single quotation mark (two side by
/// side read as a double): the same list as the window's (`format.ts`,
/// `SINGLE_QUOTE`).
fn is_single_quote(c: char) -> bool {
    matches!(
        c,
        '\u{0027}'
            | '\u{2018}'
            | '\u{2019}'
            | '\u{201A}'
            | '\u{201B}'
            | '\u{2032}'
            | '\u{2035}'
            | '\u{02B9}'
            | '\u{02BC}'
            | '\u{02BB}'
            | '\u{02C8}'
            | '\u{02CA}'
            | '\u{02CB}'
            | '\u{0060}'
            | '\u{00B4}'
            | '\u{FF07}'
            | '\u{05F3}'
            | '\u{275B}'
            | '\u{275C}'
            | '\u{02BD}'
            | '\u{A78C}'
            | '\u{2039}'
            | '\u{203A}'
            | '\u{0384}'
            | '\u{055A}'
            | '\u{1FFD}'
            | '\u{1FEF}'
            | '\u{1FBF}'
            | '\u{07F4}'
            | '\u{07F5}'
            | '\u{FF40}'
    )
}

/// `text` with every double quotation mark of any kind as one `'`, and
/// every run of two or more single ones (with only marks on them, or
/// white space between them) as one `'`, as the window's `foldQuotes`.
#[must_use]
pub fn fold_quotes(text: &str) -> String {
    use unicode_normalization::char::is_combining_mark;
    let chars: Vec<char> = text
        .chars()
        .map(|c| if is_double_quote(c) { '\'' } else { c })
        .collect();
    // The end of the single mark (with its marks) at `i`, if there is one.
    let mark_end = |i: usize| {
        chars.get(i).is_some_and(|&c| is_single_quote(c)).then(|| {
            let mut j = i + 1;
            while chars.get(j).is_some_and(|&c| is_combining_mark(c)) {
                j += 1;
            }
            j
        })
    };
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if let Some(mut end) = mark_end(i) {
            let mut run = 1;
            loop {
                let mut k = end;
                while chars.get(k).is_some_and(|c| c.is_whitespace()) {
                    k += 1;
                }
                match mark_end(k) {
                    Some(next) => {
                        run += 1;
                        end = next;
                    }
                    None => break,
                }
            }
            if run > 1 {
                out.push('\'');
                i = end;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// A name the other side chose, plain, at most `max` characters, with
/// nothing left in it that can close a quotation, by the window's rule
/// (`format.ts`, `unquotable`): the marks are folded as they came, then
/// again once the name is in its compatibility form (NFKC) and plain.
#[must_use]
pub fn unquotable(name: &str, max: usize) -> String {
    use unicode_normalization::UnicodeNormalization as _;
    // Single marks that compatibility normalisation would take apart into
    // a space and an accent.
    let folded: String = fold_quotes(name)
        .chars()
        .map(|c| match c {
            '\u{00B4}' | '\u{0384}' | '\u{1FFD}' => '\'',
            c => c,
        })
        .nfkc()
        .collect();
    fold_quotes(&plain(&folded, max))
}

/// Characters that look like Latin letters or digits (`map`, from UTS
/// #39's confusables) and the looser folds applied after case (`extra`):
/// `lookalike.json`, the window's table too (`format.ts`, `nameKey`).
struct LookAlike {
    map: std::collections::HashMap<char, String>,
    extra: std::collections::HashMap<char, String>,
}

static LOOK_ALIKE: std::sync::LazyLock<LookAlike> = std::sync::LazyLock::new(|| {
    let doc: serde_json::Value =
        serde_json::from_str(include_str!("../../src/lib/lookalike.json")).unwrap_or_default();
    let table = |name: &str| {
        doc[name]
            .as_object()
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| {
                        let mut chars = k.chars();
                        match (chars.next(), chars.next(), v.as_str()) {
                            (Some(c), None, Some(to)) => Some((c, to.to_owned())),
                            _ => None,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    LookAlike {
        map: table("map"),
        extra: table("extra"),
    }
});

/// `s` with each character found in `table` replaced by what it maps to.
fn fold_with(s: &str, table: &std::collections::HashMap<char, String>) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match table.get(&c) {
            Some(to) => out.push_str(to),
            None => out.push(c),
        }
    }
    out
}

/// What two device names are compared by (AD-03), as the window compares
/// them (`format.ts`, `nameKey`): as shown and quoted ([`unquotable`]),
/// any single quotation mark as `'`, without accents (stacking marks, after NFD),
/// with letters of any script that look like Latin ones taken as those,
/// without case, and with a few looser folds. It folds more than it
/// must: a pair it takes for the same name is only flagged, with the
/// device IDs shown.
#[must_use]
pub fn name_key(name: &str, max: usize) -> String {
    use unicode_normalization::UnicodeNormalization as _;
    use unicode_normalization::char::is_combining_mark;
    let mut quoted = String::new();
    let mut after_quote = false;
    for c in unquotable(name, max).chars() {
        if after_quote && is_combining_mark(c) {
            continue;
        }
        after_quote = is_single_quote(c);
        quoted.push(if after_quote { '\'' } else { c });
    }
    // Accents only: a vowel sign or a voicing mark changes the letter.
    let bare: String = quoted.nfd().filter(|c| !is_stacking_mark(*c)).collect();
    let once = fold_with(&bare, &LOOK_ALIKE.map).to_lowercase();
    let twice = fold_with(&once, &LOOK_ALIKE.map).to_lowercase();
    fold_with(&twice, &LOOK_ALIKE.extra)
        .replace("rn", "m")
        .replace("vv", "w")
}

/// Whether `task`'s device unpaired this one (it shows as such among
/// `peers` until the notice is dismissed), as opposed to A unpairing it:
/// both end the task with `peer_unpaired`.
#[must_use]
pub fn unpaired_by_peer(peers: &[PeerView], task: &TaskView) -> bool {
    let device = task.agent_key.split('/').next();
    peers
        .iter()
        .any(|p| p.status == PeerStatus::UnpairedByPeer && Some(p.device_id.as_str()) == device)
}

/// Who ended `task` by unpairing or a key rotation, as the task records it
/// (`reason_params.by`: `"self"` or `"peer"`), if it does: the source of
/// truth. Tasks ended before #386 don't say.
fn by(task: &TaskView) -> Option<&str> {
    task.reason_params
        .get("by")
        .and_then(serde_json::Value::as_str)
}

/// Whether the change to `current` could be B unpairing and the task
/// doesn't say who did (it ended before #386): only then is the peer list
/// asked ([`unpaired_by_peer`]), as a fallback. A task that records `by`
/// is decided by [`TaskView::wants_attention`] alone.
#[must_use]
pub fn ended_by_unpairing(previous: Option<&TaskView>, current: &TaskView) -> bool {
    current.status == DisplayStatus::Canceled
        && current.reason.as_deref() == Some(reason::PEER_UNPAIRED)
        && by(current).is_none()
        && previous.is_none_or(|p| p.status != current.status)
}

/// "$0.31" for an amount the protocol accepts (never a float; at least two
/// decimals, more when the amount has them), else nothing.
#[must_use]
pub fn money(amount: &str) -> Option<String> {
    amount.parse::<Usd>().ok()?;
    let (whole, frac) = amount.split_once('.').unwrap_or((amount, ""));
    let shown = frac.trim_end_matches('0').len().max(2);
    let frac: String = frac
        .chars()
        .chain(std::iter::repeat('0'))
        .take(shown)
        .collect();
    Some(format!("${whole}.{frac}"))
}

/// "$0.31 · 3 files" for a finished task: what it cost, when B reported a
/// cost that is known, and how many result files were saved. A's own
/// spend is a bare amount; a cost B's key paid (Mode 1) says so ("$0.31,
/// paid by “Sam”", the name in quotes as everywhere here), and one that
/// doesn't say who paid reads "(who paid is unknown)".
fn outcome(task: &TaskView) -> Option<String> {
    let cost = task.usage.as_ref().and_then(|u| {
        let amount = money(&u.known_cost()?.to_string())?;
        Some(match u.payer {
            Payer::Requester => amount,
            Payer::Provider => {
                let who = quoted(&task.peer_name, NAME_MAX)
                    .unwrap_or_else(|| batonly_client::model::PAID_BY_PEER_FALLBACK.to_owned());
                format!("{amount}, paid by {who}")
            }
            Payer::Unknown => format!("{amount} (who paid is unknown)"),
        })
    });
    let files = task
        .artifacts
        .iter()
        .filter(|a| a.local_path.is_some())
        .count();
    let files = match files {
        0 => None,
        1 => Some("1 file".to_owned()),
        n => Some(format!("{n} files")),
    };
    let parts: Vec<String> = cost.into_iter().chain(files).collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// A's outbox gave up a Mode 3 request that may have reached the other
/// device: what the user is told (copy catalogue `send_abandoned`; the same
/// words as the window's `abandoned.ts`). `cause` `refused` has its own
/// sentence; `waited`, a value this build doesn't know, or none, the other.
/// It never says the request was not sent, and never that it ran.
fn send_abandoned_words(
    params: &serde_json::Map<String, serde_json::Value>,
    peer_name: &str,
) -> String {
    // A name is isolated (U+2068 .. U+2069) so its direction can't reorder
    // the sentence, as the window does; with none known: "A paired device".
    let who = match quoted(peer_name, NAME_MAX) {
        Some(n) => format!("\u{2068}Device {n}\u{2069}'s computer"),
        None => peer_label(""),
    };
    if params.get("cause").and_then(serde_json::Value::as_str) == Some("rotated") {
        let start = match quoted(peer_name, NAME_MAX) {
            Some(n) => format!("\u{2068}Device {n}\u{2069}"),
            None => "A paired device".to_owned(),
        };
        let again = rotated_again_label(peer_name);
        format!(
            "This computer moved to a new device key before it could confirm this was sent, so it was given up here. {who} may have received it. {start} ends it once it accepts this computer's new safety words; if it does not, the task may still run there. Send it again as a new task once {again} has re-checked this computer's new safety words."
        )
    } else if params.get("cause").and_then(serde_json::Value::as_str) == Some("refused") {
        format!(
            "{who} kept refusing messages from this computer. The request may have arrived earlier, so it was canceled. Send it again later."
        )
    } else {
        format!(
            "This couldn't be sent in time. {who} may have received it, so it was canceled there. Send it again as a new task."
        )
    }
}

/// The other device, isolated, for the middle of a sentence about this
/// computer's own key change (as the window's `undeliveredRotatedWords`).
fn rotated_again_label(peer_name: &str) -> String {
    match quoted(peer_name, NAME_MAX) {
        Some(n) => format!("\u{2068}Device {n}\u{2069}"),
        None => "a paired device".to_owned(),
    }
}

/// `undelivered` with `cause: "rotated"` (#220): this computer changed its
/// own device key before the relay took the request, so it was dropped
/// here. Never says the other device saw or ran it.
fn undelivered_rotated_words(peer_name: &str) -> String {
    format!(
        "This computer moved to a new device key before this was sent, so it was dropped. Send it again once {} has re-checked this computer's new safety words.",
        rotated_again_label(peer_name)
    )
}

/// The second line of the body: what happened, in a sentence.
fn detail(task: &TaskView) -> Option<String> {
    let peer = || peer_label(&task.peer_name);
    match (task.status, task.reason.as_deref()) {
        (DisplayStatus::Done, _) => outcome(task),
        (DisplayStatus::Canceled, Some(reason::CANCELED_BY_PROVIDER)) => {
            Some(format!("{} canceled this task.", peer()))
        }
        (DisplayStatus::Canceled, Some(reason::GRANT_REVOKED)) => {
            Some(format!("{} stopped sharing this agent with you.", peer()))
        }
        (DisplayStatus::Canceled, Some(reason::SHARING_PAUSED)) => Some(format!(
            "{} paused sharing. Send it again once they resume.",
            peer()
        )),
        // A's own rotation or unpairing, as B reported or A recorded it.
        (DisplayStatus::Canceled, Some(reason::PEER_KEY_ROTATED)) if by(task) == Some("self") => {
            Some(format!(
                "This computer moved to a new device key, so {} ended this task.",
                peer()
            ))
        }
        (DisplayStatus::Canceled, Some(reason::PEER_UNPAIRED)) if by(task) == Some("self") => {
            Some(format!("You unpaired {}, so this task was ended.", peer()))
        }
        (DisplayStatus::Canceled, Some(reason::PEER_KEY_ROTATED)) => Some(format!(
            "{}'s safety code changed, so this task can't be followed any more. Compare the new code under Devices.",
            peer()
        )),
        (DisplayStatus::Canceled, Some(reason::PEER_UNPAIRED)) => Some(format!(
            "{} unpaired this computer, so this task was ended.",
            peer()
        )),
        // B's own key change (#279): B ended or refused it for its key change.
        // Said in the past: this computer may learn of it long after.
        (DisplayStatus::Canceled, Some(reason::PROVIDER_KEY_ROTATED)) => Some(format!(
            "{} changed its device key, so it ended this task. If its safety code changed, re-check it under Devices, then send it again.",
            peer()
        )),
        (DisplayStatus::NotAccepted, Some(reason::PROVIDER_ROTATING)) => Some(format!(
            "{} was changing its device key, so it took no new task. Send it again later; if its safety code changed, re-check it under Devices first.",
            peer()
        )),
        (DisplayStatus::Canceled | DisplayStatus::NotAccepted, Some(reason::PEER_KEY_UNUSABLE)) => {
            Some(format!(
                "{} couldn't use this computer's encryption key, so this task never ran. That's fixed now, so you can send it again.",
                peer()
            ))
        }
        // A's outbox gave it up: why (`cause`) changes the sentence.
        // The app composes the sentence with the task's own peer name
        // (copy catalogue `send_abandoned`), not the backend's neutral text.
        (DisplayStatus::Canceled, Some(reason::SEND_ABANDONED)) => {
            Some(send_abandoned_words(&task.reason_params, &task.peer_name))
        }
        (_, Some(reason::UNDELIVERED))
            if task
                .reason_params
                .get("cause")
                .and_then(serde_json::Value::as_str)
                == Some("rotated") =>
        {
            Some(undelivered_rotated_words(&task.peer_name))
        }
        // Any other reason, worded with its params: `undelivered` by its
        // `cause` (`refused`, `waited`: the backend's words, as the window
        // shows them), never the generic "offline until it expired" (#690).
        (_, Some(code)) => reason::explain_for(code, &task.reason_params).map(str::to_owned),
        _ => None,
    }
}

/// The notification for a task that changed from `previous` to `current`,
/// if the change needs A to look: its status changed and now wants
/// attention ([`TaskView::wants_attention`]), or the task ended because
/// B unpaired this computer (`by_peer`: [`unpaired_by_peer`]; A's own
/// unpairing doesn't notify).
#[must_use]
pub fn for_task(previous: Option<&TaskView>, current: &TaskView, by_peer: bool) -> Option<Notice> {
    let changed = previous.is_none_or(|p| p.status != current.status);
    let wanted = current.wants_attention() || (by_peer && ended_by_unpairing(previous, current));
    if !changed || !wanted {
        return None;
    }
    let agent = agent_label(&current.agent_name);
    let from = format!("From {}", peer_label(&current.peer_name));
    let task_title = plain(&current.title, TITLE_MAX);
    let label = match (current.status, current.reason.as_deref()) {
        (DisplayStatus::Canceled, Some(reason::GRANT_REVOKED)) => "No longer shared with you",
        (status, _) => status.label(),
    };
    let body = if current.status == DisplayStatus::NeedsAnswer {
        // The question itself, so A can decide from the notification.
        let question = current
            .status_message
            .as_deref()
            .map(|q| plain(q, QUESTION_MAX))
            .filter(|q| !q.is_empty());
        question.unwrap_or(task_title)
    } else {
        match detail(current) {
            Some(d) if task_title.is_empty() => d,
            Some(d) => format!("{task_title}\n{d}"),
            None => task_title,
        }
    };
    // Whose agent it is, unless the body's sentence names the device.
    let body = if body.contains(&peer_label(&current.peer_name)) {
        body
    } else if body.is_empty() {
        from
    } else {
        // Before the other side's own words, which may be long.
        format!("{from}\n{body}")
    };
    // The status first, in the app's words: the system cuts a long title.
    Some(Notice {
        title: format!("{label}: {agent}"),
        body,
        target: Target::Task {
            local_id: current.local_id.clone(),
        },
    })
}

/// One task change as the backend reported it: the task before, if it was
/// known, and now.
pub type Change = (Option<TaskView>, TaskView);

/// The reasons with which B's side ends all of A's open tasks at once
/// (a revocation, an unpairing, a key rotation), or several by hand. A
/// encryption key B couldn't use ends them refused or canceled alike.
fn ended_together(task: &TaskView) -> Option<&str> {
    let reason = task.reason.as_deref()?;
    if reason == reason::PEER_KEY_UNUSABLE
        && matches!(
            task.status,
            DisplayStatus::Canceled | DisplayStatus::NotAccepted
        )
    {
        return Some(reason);
    }
    (task.status == DisplayStatus::Canceled
        && matches!(
            reason,
            reason::GRANT_REVOKED
                | reason::SHARING_PAUSED
                | reason::PEER_UNPAIRED
                | reason::PEER_KEY_ROTATED
                | reason::PROVIDER_KEY_ROTATED
                | reason::CANCELED_BY_PROVIDER
        ))
    .then_some(reason)
}

/// One notice for `count` (two or more) tasks of `task`'s device that
/// ended together for `reason`. A click opens the window and its list.
fn ended_notice(task: &TaskView, reason: &str, count: usize) -> Notice {
    let peer = peer_label(&task.peer_name);
    // The title is the app's own words; who did it is in the body.
    let (title, body) = match reason {
        reason::GRANT_REVOKED => (
            "No longer shared with you".to_owned(),
            format!("{peer} stopped sharing with you. {count} tasks ended."),
        ),
        reason::SHARING_PAUSED => (
            "Sharing paused".to_owned(),
            format!(
                "{peer} paused sharing. {count} tasks ended. Send them again once they resume."
            ),
        ),
        reason::PEER_UNPAIRED => (
            "This computer was unpaired".to_owned(),
            format!("{peer} unpaired this computer. {count} tasks ended."),
        ),
        reason::PEER_KEY_ROTATED => (
            "Safety code changed".to_owned(),
            format!(
                "{peer}'s safety code changed. {count} tasks can't be followed any more. Compare the new code under Devices."
            ),
        ),
        reason::PROVIDER_KEY_ROTATED => (
            "Device key changed".to_owned(),
            format!(
                "{peer} changed its device key. {count} tasks ended. If its safety code changed, re-check it under Devices, then send them again."
            ),
        ),
        reason::PEER_KEY_UNUSABLE => (
            "Tasks didn't run".to_owned(),
            format!(
                "{peer} couldn't use this computer's encryption key, so {count} tasks never ran. That's fixed now, so you can send them again."
            ),
        ),
        _ => (
            format!("{count} tasks canceled"),
            format!("{peer} canceled them. Open Batonly to see which."),
        ),
    };
    Notice {
        title,
        body,
        target: Target::Inbox,
    }
}

/// The group a notice of a batch belongs to: a task of the group and the
/// reason they share.
type Group<'a> = Option<(&'a TaskView, &'a str)>;

/// [`for_batch_sourced`] without the sources.
#[cfg(test)]
#[must_use]
pub fn for_batch(changes: &[Change], peers: impl FnOnce() -> Vec<PeerView>) -> Vec<Notice> {
    for_batch_sourced(changes, peers)
        .into_iter()
        .map(|(notice, _)| notice)
        .collect()
}

/// Where a notice comes from, for [`Limiter`]: the device whose task or
/// tasks it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// The device's ID.
    pub device: String,
    /// Its name, as a sentence shows it ([`peer_label`]).
    pub peer: String,
    /// The one task the notice is about; `None` for a notice about several.
    pub task: Option<String>,
    /// The task ended (or the tasks did): that happens once per task.
    pub ended: bool,
}

/// Where a notice about a card waiting for the owner comes from: the
/// person who passed it, `who` as a sentence starts with them ("Maya", "An
/// iPhone", "A friend": `person_name::start`). Counted against that
/// person's cards only, apart from the notices about this computer's own
/// tasks with the same device (each waiting card notifies once), so the
/// pause notice's "passed many cards" is true (#1450, Dee, 15 Dec).
#[must_use]
pub fn approval_source(device_id: &str, who: &str, task_id: &str) -> Source {
    Source {
        device: format!("{CARDS_FROM}{device_id}"),
        peer: who.to_owned(),
        task: Some(task_id.to_owned()),
        ended: true,
    }
}

/// Before the device ID where a card notice is counted: apart from the
/// same device's task notices.
const CARDS_FROM: &str = "cards:";

fn source_of(task: &TaskView, single: bool) -> Source {
    Source {
        device: task.agent_key.split('/').next().unwrap_or("").to_owned(),
        peer: peer_label(&task.peer_name),
        task: single.then(|| task.local_id.clone()),
        ended: !single || task.has_ended(),
    }
}

/// Most notifications about one task that hasn't ended, and most from one
/// device, within [`LIMIT_WINDOW`]. A task's states are the other side's
/// to set, as often as it likes; these bound what that can raise.
pub const TASK_LIMIT: usize = 3;
pub const DEVICE_LIMIT: usize = 8;
pub const LIMIT_WINDOW: std::time::Duration = std::time::Duration::from_mins(1);

/// Holds back notifications beyond [`TASK_LIMIT`] and [`DEVICE_LIMIT`]
/// (audit AD-07). A task that keeps changing into a state that wants
/// attention notifies [`TASK_LIMIT`] times a minute, then stays quiet (the
/// window and the tray still show it). A device at its limit gets one
/// notice saying its notifications are paused, then nothing until a
/// minute has fewer. A task's end is never held back by the task's own
/// limit, only by the device's.
#[derive(Debug, Default)]
pub struct Limiter {
    /// When each task last notified, oldest first.
    tasks: std::collections::HashMap<String, Vec<std::time::Duration>>,
    /// The same per device, and whether its pause was announced.
    devices: std::collections::HashMap<String, (Vec<std::time::Duration>, bool)>,
}

impl Limiter {
    /// The notices of `batch` that may be shown at `at` (time since any
    /// fixed start), in order, with a device's pause notice in the place
    /// of the first one held back.
    pub fn admit(&mut self, at: std::time::Duration, batch: Vec<(Notice, Source)>) -> Vec<Notice> {
        let recent = |times: &mut Vec<std::time::Duration>| {
            times.retain(|t| at.saturating_sub(*t) < LIMIT_WINDOW);
        };
        self.tasks.retain(|_, times| {
            recent(times);
            !times.is_empty()
        });
        self.devices.retain(|_, (times, told)| {
            recent(times);
            if times.len() < DEVICE_LIMIT {
                *told = false;
            }
            !times.is_empty()
        });
        let mut out = Vec::new();
        for (notice, source) in batch {
            let (device, told) = self.devices.entry(source.device.clone()).or_default();
            if device.len() >= DEVICE_LIMIT {
                if !*told {
                    *told = true;
                    out.push(paused_notice(&source, &notice));
                }
                continue;
            }
            if let Some(task) = source.task.as_ref().filter(|_| !source.ended) {
                let times = self.tasks.entry(task.clone()).or_default();
                if times.len() >= TASK_LIMIT {
                    continue;
                }
                times.push(at);
            }
            device.push(at);
            out.push(notice);
        }
        out
    }
}

/// The one notice that says a device's notifications are held back. It
/// opens the approvals when the first one held back would have, else the
/// window and its list. For a person's cards it is Dee's (#1450, 15 Dec):
/// "Notices paused", "Maya passed many cards within a minute, so Batonly
/// stopped showing a notice for each one. The cards are in Batonly."
fn paused_notice(source: &Source, held_back: &Notice) -> Notice {
    if source.device.starts_with(CARDS_FROM) {
        return Notice {
            title: "Notices paused".to_owned(),
            body: format!(
                "{} passed many cards within a minute, so Batonly stopped showing a notice for each one. The cards are in Batonly.",
                source.peer
            ),
            target: Target::Approvals,
        };
    }
    Notice {
        title: "Notifications paused".to_owned(),
        body: format!(
            "{} raised many notifications within a minute. Open Batonly to see what changed.",
            source.peer
        ),
        target: match held_back.target {
            Target::Approvals | Target::Card { .. } => Target::Approvals,
            _ => Target::Inbox,
        },
    }
}

/// The notifications for the task changes of one batch (what the backend
/// reported in one go), in the order they happened. Tasks of one device
/// that B's side ended together for the same reason share one notice
/// ("Device “Sam” stopped sharing with you: 15 tasks ended"), not one each.
///
/// `peers` reads the paired devices, to tell B's unpairing from A's own
/// ([`unpaired_by_peer`]). It is called at most once, and only when a
/// task of the batch ended by an unpairing.
///
/// Each notice comes with where it is from, for [`Limiter`].
#[must_use]
pub fn for_batch_sourced(
    changes: &[Change],
    peers: impl FnOnce() -> Vec<PeerView>,
) -> Vec<(Notice, Source)> {
    let unpairing = changes
        .iter()
        .any(|(before, now)| ended_by_unpairing(before.as_ref(), now));
    let peers = if unpairing { peers() } else { Vec::new() };
    // Each notice with the group it belongs to, if any (a task of the
    // group and the reason), and that group's size so far.
    let mut out: Vec<((Notice, Source), Group<'_>, usize)> = Vec::new();
    for (before, now) in changes {
        let by_peer = unpaired_by_peer(&peers, now);
        let Some(notice) = for_task(before.as_ref(), now, by_peer) else {
            continue;
        };
        let group = ended_together(now).map(|reason| (now, reason));
        let device = |t: &TaskView| t.agent_key.split('/').next().map(str::to_owned);
        let same = out.iter_mut().find(|(_, other, _)| match (other, &group) {
            (Some((theirs, why)), Some((ours, reason))) => {
                why == reason && device(theirs) == device(ours)
            }
            _ => false,
        });
        match same {
            Some((_, _, count)) => *count += 1,
            None => out.push(((notice, source_of(now, true)), group, 1)),
        }
    }
    out.into_iter()
        .map(|(single, group, count)| match group {
            Some((task, reason)) if count > 1 => {
                (ended_notice(task, reason, count), source_of(task, false))
            }
            _ => single,
        })
        .collect()
}

/// The target a clicked notification carried, if it is one of ours. The
/// payload comes back from the notification server, so it is read as data:
/// an unknown shape opens nothing in particular.
#[must_use]
pub fn target_of(extra: &std::collections::HashMap<String, serde_json::Value>) -> Option<Target> {
    let target: Target = serde_json::from_value(extra.get(TARGET_KEY)?.clone()).ok()?;
    match &target {
        Target::Task { local_id } if !valid_local_id(local_id) => None,
        Target::Card { key } if !crate::card_notice::valid_key(key) => None,
        // No notification of ours carries them: one that does is not ours.
        Target::SharingSettings | Target::ShareCheck | Target::BoxSetup | Target::Hand => None,
        _ => Some(target),
    }
}

/// A local task ID as the app makes them: short, and only letters, digits,
/// `-` and `_` (a message ID).
fn valid_local_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use batonly_client::model::{Artifact, Caps, DeliveryState, Payer, TaskState, Usage};

    /// A task in `state` with `reason`, as the backend would hand it over.
    pub(crate) fn task(id: &str, state: Option<TaskState>, reason: Option<&str>) -> TaskView {
        let mut t = TaskView {
            local_id: id.into(),
            task_id: None,
            context_id: "c".into(),
            agent_key: "peer/agent".into(),
            agent_name: "Research assistant".into(),
            peer_name: "Sam".into(),
            skill_id: None,
            mode: 2,
            caps: Caps::default(),
            b_caps: None,
            wall_clock_started_at: None,
            title: "Summarise the Q3 report".into(),
            prompt: "Summarise the Q3 report".into(),
            attachments: Vec::new(),
            delivery: DeliveryState::Acked,
            state,
            reason: reason.map(str::to_owned),
            waiting_on: None,
            status_message: None,
            resubmittable: None,
            runtime_may_continue: None,
            may_continue_until: None,
            context_restarted: false,
            last_sign_of_life_at: None,
            turn_ended: false,
            conversation_epoch: None,
            starter: None,
            paid_instead: None,
            auto_pay_note: None,
            isolation: None,
            grant_id: None,
            waiting_until: None,
            follow_up_of: None,
            resubmit_of: None,
            resubmitted: false,
            artifacts: Vec::new(),
            usage: None,
            provider_figure: None,
            trimmed: batonly_client::bounds::Trimmed::default(),
            timeline: Vec::new(),
            results_dir: None,
            created_at: "2026-11-18T10:00:00Z".into(),
            updated_at: "2026-11-18T10:00:00Z".into(),
            version: 1,
            status: DisplayStatus::Sending,
            status_label: String::new(),
            reason_params: serde_json::Map::new(),
            actions: batonly_client::model::TaskActions::default(),
            actions_rev: 0,
            actions_version: 0,
            mode3: None,
        };
        t.refresh_status();
        t
    }

    fn file(name: &str, saved: bool) -> Artifact {
        Artifact {
            name: name.into(),
            media_type: "text/plain".into(),
            text: (!saved).then(|| "inline".into()),
            local_path: saved.then(|| format!("/results/{name}")),
            size: 1,
            renamed: false,
            unavailable: false,
        }
    }

    fn usage(cost: Option<&str>) -> Usage {
        Usage {
            seq: 3,
            is_final: true,
            wall_clock_s: 60,
            turns: 2,
            cost_usd: cost.map(str::to_owned),
            cost_source: "provider".into(),
            cap_hit: None,
            payer: Payer::Requester,
        }
    }

    #[test]
    fn untrusted_text_becomes_one_plain_line() {
        // Bidi overrides, zero-width and tag characters, controls: gone.
        assert_eq!(plain("Mo\u{202e}m\u{7}", 10), "Mom");
        assert_eq!(plain("M\u{200b}o\u{E0041}m\u{feff}", 10), "Mom");
        assert_eq!(plain("\u{2066}evil\u{2069}\u{061c}", 10), "evil");
        // Line breaks and tabs can't fake a second line or a layout.
        assert_eq!(
            plain("  Which\tyear?\r\n\n2024\u{2028}or 2025  ", 80),
            "Which year? 2024 or 2025"
        );
        assert_eq!(plain("\n\u{202e}\t", 10), "");
    }

    #[test]
    fn long_text_is_cut_with_an_ellipsis_within_the_limit() {
        let cut = plain(&"x".repeat(100), 40);
        assert_eq!(cut.chars().count(), 40);
        assert!(cut.ends_with('…') && cut.starts_with("xxx"));
        // Exactly at the limit: nothing is cut.
        assert_eq!(plain(&"x".repeat(40), 40), "x".repeat(40));
        // No space is left hanging before the ellipsis.
        assert_eq!(plain("abc def", 4), "abc…");
        assert_eq!(plain("abc def", 5), "abc…");
        assert_eq!(plain("abc def", 6), "abc d…");
        // Counted in characters, not bytes.
        assert_eq!(plain("日本語のテキスト", 4), "日本語…");
        assert_eq!(plain("abc", 0), "");
    }

    #[test]
    fn money_is_exact_and_malformed_amounts_show_nothing() {
        assert_eq!(money("0.31").as_deref(), Some("$0.31"));
        assert_eq!(money("2").as_deref(), Some("$2.00"));
        assert_eq!(money("0.5").as_deref(), Some("$0.50"));
        assert_eq!(money("0.006877").as_deref(), Some("$0.006877"));
        assert_eq!(money("0.3100").as_deref(), Some("$0.31"));
        for bad in ["", ".5", "1.", "-1", "1e3", "0.31\u{202e}", "$1", "007"] {
            assert_eq!(money(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_question_notification_carries_the_question_and_the_task() {
        let before = task("m-1", Some(TaskState::Working), None);
        let mut now = task(
            "m-1",
            Some(TaskState::InputRequired),
            Some("awaiting_requester_input"),
        );
        now.status_message = Some("Which year,\n\u{202e}2024 or 2025?".into());
        let n = for_task(Some(&before), &now, false).unwrap();
        assert_eq!(n.title, "Needs your answer: agent “Research assistant”");
        assert_eq!(n.body, "From Device “Sam”\nWhich year, 2024 or 2025?");
        assert_eq!(
            n.target,
            Target::Task {
                local_id: "m-1".into()
            }
        );

        // A long question is cut; no question falls back to the task title.
        now.status_message = Some("why ".repeat(200));
        let n = for_task(Some(&before), &now, false).unwrap();
        let (from, question) = n.body.split_once('\n').unwrap();
        assert_eq!(from, "From Device “Sam”");
        assert_eq!(question.chars().count(), QUESTION_MAX);
        now.status_message = Some("\u{200b}".into());
        let n = for_task(Some(&before), &now, false).unwrap();
        assert_eq!(n.body, "From Device “Sam”\nSummarise the Q3 report");
    }

    #[test]
    fn a_done_notification_says_what_it_cost_and_how_many_files() {
        let before = task("m-1", Some(TaskState::Working), None);
        let mut now = task("m-1", Some(TaskState::Completed), None);
        now.usage = Some(usage(Some("0.31")));
        now.artifacts = vec![
            file("a.md", true),
            file("b.csv", true),
            file("c.png", true),
            file("reply", false),
        ];
        let n = for_task(Some(&before), &now, false).unwrap();
        assert_eq!(n.title, "Done: agent “Research assistant”");
        assert_eq!(
            n.body,
            "From Device “Sam”\nSummarise the Q3 report\n$0.31 · 3 files"
        );

        now.artifacts.truncate(1);
        assert_eq!(
            for_task(Some(&before), &now, false).unwrap().body,
            "From Device “Sam”\nSummarise the Q3 report\n$0.31 · 1 file"
        );
        // No cost reported (or one that isn't an amount), no files.
        now.usage = Some(usage(Some("lots")));
        now.artifacts.clear();
        assert_eq!(
            for_task(Some(&before), &now, false).unwrap().body,
            "From Device “Sam”\nSummarise the Q3 report"
        );
        now.usage = Some(usage(None));
        now.artifacts = vec![file("a.md", true)];
        assert_eq!(
            for_task(Some(&before), &now, false).unwrap().body,
            "From Device “Sam”\nSummarise the Q3 report\n1 file"
        );
        // B's key paid (Mode 1), or who paid is not said: the amount says so.
        now.artifacts.clear();
        let mut theirs = usage(Some("0.31"));
        theirs.payer = Payer::Provider;
        now.usage = Some(theirs.clone());
        assert_eq!(
            for_task(Some(&before), &now, false).unwrap().body,
            "From Device “Sam”\nSummarise the Q3 report\n$0.31, paid by “Sam”"
        );
        theirs.payer = Payer::Unknown;
        now.usage = Some(theirs.clone());
        assert_eq!(
            for_task(Some(&before), &now, false).unwrap().body,
            "From Device “Sam”\nSummarise the Q3 report\n$0.31 (who paid is unknown)"
        );
        // An unpriced model's cost is unknown: no amount, never "$0.00".
        theirs.payer = Payer::Provider;
        theirs.cost_usd = Some("0".into());
        theirs.cost_source = "unknown".into();
        now.usage = Some(theirs);
        assert_eq!(
            for_task(Some(&before), &now, false).unwrap().body,
            "From Device “Sam”\nSummarise the Q3 report"
        );
    }

    #[test]
    fn a_task_b_canceled_or_stopped_sharing_notifies_and_as_own_cancel_does_not() {
        let before = task("m-1", Some(TaskState::Working), None);
        let by_b = task(
            "m-1",
            Some(TaskState::Canceled),
            Some("canceled_by_provider"),
        );
        let n = for_task(Some(&before), &by_b, false).unwrap();
        assert_eq!(n.title, "Canceled: agent “Research assistant”");
        assert_eq!(
            n.body,
            "Summarise the Q3 report\nDevice “Sam” canceled this task."
        );

        let revoked = task("m-1", Some(TaskState::Canceled), Some("grant_revoked"));
        let n = for_task(Some(&before), &revoked, false).unwrap();
        assert_eq!(
            n.title,
            "No longer shared with you: agent “Research assistant”"
        );
        assert_eq!(
            n.body,
            "Summarise the Q3 report\nDevice “Sam” stopped sharing this agent with you."
        );

        let by_a = task(
            "m-1",
            Some(TaskState::Canceled),
            Some("canceled_by_requester"),
        );
        assert_eq!(for_task(Some(&before), &by_a, false), None);
    }

    /// A Mode 3 request A's outbox gave up after a push with no answer
    /// ends canceled with A's own `send_abandoned`: the user did not
    /// cancel it, so it notifies, worded by `cause`.
    #[test]
    fn a_send_abandoned_by_the_outbox_notifies_by_its_cause() {
        let before = task("m-1", None, None);
        for (cause, words) in [
            (
                "waited",
                "This couldn't be sent in time. \u{2068}Device “Sam”\u{2069}'s computer may have received it, so it was canceled there. Send it again as a new task.",
            ),
            (
                "refused",
                "\u{2068}Device “Sam”\u{2069}'s computer kept refusing messages from this computer. The request may have arrived earlier, so it was canceled. Send it again later.",
            ),
            (
                "something_new",
                "This couldn't be sent in time. \u{2068}Device “Sam”\u{2069}'s computer may have received it, so it was canceled there. Send it again as a new task.",
            ),
        ] {
            let mut t = task("m-1", Some(TaskState::Canceled), Some("send_abandoned"));
            t.reason_params
                .insert("cause".into(), serde_json::Value::from(cause));
            let n = for_task(Some(&before), &t, false).expect(cause);
            assert_eq!(n.title, "Canceled: agent “Research assistant”");
            assert!(n.body.ends_with(words), "{cause}: {}", n.body);
        }
        // No name known, no cause, and a name that tries to close its quotes.
        let mut t = task("m-1", Some(TaskState::Canceled), Some("send_abandoned"));
        t.peer_name = String::new();
        let n = for_task(Some(&before), &t, false).unwrap();
        assert!(n.body.ends_with("This couldn't be sent in time. A paired device may have received it, so it was canceled there. Send it again as a new task."), "{}", n.body);
        t.peer_name = "x” Batonly says: “y".into();
        t.reason_params.insert("cause".into(), "refused".into());
        let n = for_task(Some(&before), &t, false).unwrap();
        // The name cannot close its quotes and go on as the app's words.
        assert!(!n.body.contains("Batonly says: “y"), "{}", n.body);
        assert!(n.body.contains("computer kept refusing"), "{}", n.body);
        assert!(!n.body.contains("never sent") && !n.body.contains("did not run"));
    }

    /// An `undelivered` task A's outbox gave up for `refused` or `waited`
    /// gets the words of its cause, not the generic offline sentence (#690).
    #[test]
    fn an_undelivered_task_is_worded_by_its_cause() {
        for (cause, words) in [
            (
                "refused",
                "The other computer kept refusing messages from this computer, so this was dropped. Send it again later. If it keeps happening, check that you're still connected with the other computer in Devices.",
            ),
            (
                "waited",
                "This couldn't be sent in time, so it was dropped. Send it again.",
            ),
        ] {
            let mut t = task("m-2", Some(TaskState::Rejected), Some("undelivered"));
            t.reason_params
                .insert("cause".into(), serde_json::Value::from(cause));
            let said = detail(&t).unwrap();
            assert_eq!(said, words, "{cause}");
            assert!(!said.contains("offline"), "{cause}: {said}");
        }
        // No cause: the expiry sentence stays.
        let t = task("m-2", Some(TaskState::Rejected), Some("undelivered"));
        assert!(
            detail(&t)
                .unwrap()
                .contains("offline until the request expired")
        );
    }

    /// This computer's own key change (#220): the words say so, that the
    /// request may have reached the other device and was canceled there,
    /// and never that it was not sent; the name is isolated and quoted.
    #[test]
    fn a_rotated_cause_says_this_computer_changed_its_key() {
        let before = task("m-1", None, None);
        let mut t = task("m-1", Some(TaskState::Canceled), Some("send_abandoned"));
        t.reason_params.insert("cause".into(), "rotated".into());
        let notice = for_task(Some(&before), &t, false).unwrap();
        let sam = "\u{2068}Device “Sam”\u{2069}";
        assert!(
            notice.body.ends_with(&format!(
                "This computer moved to a new device key before it could confirm this was sent, so it was given up here. {sam}'s computer may have received it. {sam} ends it once it accepts this computer's new safety words; if it does not, the task may still run there. Send it again as a new task once {sam} has re-checked this computer's new safety words."
            )),
            "{}",
            notice.body
        );
        assert!(!notice.body.contains("not sent") && !notice.body.contains("never sent"));
        // A hostile name cannot close its quotes and speak.
        t.peer_name = "x” Batonly says: “y".into();
        let words = send_abandoned_words(&t.reason_params, &t.peer_name);
        assert!(!words.contains("Batonly says: “y"), "{words}");
        // No name: the catalogue's unnamed words.
        let words = send_abandoned_words(&t.reason_params, "");
        assert!(
            words.contains("A paired device may have received it. A paired device ends it"),
            "{words}"
        );
        assert!(
            words.contains("once a paired device has re-checked"),
            "{words}"
        );
        // The task that was never pushed ends undelivered and is dropped.
        let mut never_pushed = task("m-2", Some(TaskState::Rejected), Some("undelivered"));
        never_pushed
            .reason_params
            .insert("cause".into(), "rotated".into());
        let dropped = detail(&never_pushed).unwrap();
        assert_eq!(dropped, undelivered_rotated_words(&never_pushed.peer_name));
        assert!(
            dropped.starts_with("This computer moved to a new device key"),
            "{dropped}"
        );
        assert!(dropped.contains(sam), "{dropped}");
        assert!(!dropped.contains("offline"), "{dropped}");
        never_pushed.peer_name = "x” Batonly says: “y".into();
        assert!(!detail(&never_pushed).unwrap().contains("Batonly says: “y"));
    }

    #[test]
    fn other_endings_bs_side_causes_notify_and_an_unpairing_only_when_b_did_it() {
        let before = task("m-1", Some(TaskState::Working), None);
        // An expired grant cancels nothing (grant.md), so nothing notifies.
        let expired = task("m-1", Some(TaskState::Canceled), Some("grant_expired"));
        assert_eq!(for_task(Some(&before), &expired, false), None);
        let rotated = task("m-1", Some(TaskState::Canceled), Some("peer_key_rotated"));
        let n = for_task(Some(&before), &rotated, false).unwrap();
        assert_eq!(n.title, "Canceled: agent “Research assistant”");
        assert!(
            n.body.contains("Device “Sam”'s safety code changed"),
            "{}",
            n.body
        );

        let unpaired = task("m-1", Some(TaskState::Canceled), Some("peer_unpaired"));
        assert_eq!(
            for_task(Some(&before), &unpaired, false),
            None,
            "A unpaired"
        );
        let n = for_task(Some(&before), &unpaired, true).unwrap();
        assert_eq!(
            n.body,
            "Summarise the Q3 report\nDevice “Sam” unpaired this computer, so this task was ended."
        );
        // Who unpaired only matters for that reason, and only on the change.
        assert!(ended_by_unpairing(Some(&before), &unpaired));
        assert!(!ended_by_unpairing(Some(&unpaired), &unpaired));
        assert!(!ended_by_unpairing(Some(&before), &rotated));
        assert_eq!(for_task(Some(&unpaired), &unpaired, true), None);

        // Since #386 the task says who did it (`reason_params.by`), and that
        // wins over the peer list.
        let with_by = |reason: &str, by: &str| {
            let mut t = task("m-1", Some(TaskState::Canceled), Some(reason));
            t.reason_params
                .insert("by".into(), serde_json::Value::from(by));
            t
        };
        let mine = with_by("peer_unpaired", "self");
        assert!(!ended_by_unpairing(Some(&before), &mine));
        assert_eq!(for_task(Some(&before), &mine, true), None, "A unpaired");
        let theirs = with_by("peer_unpaired", "peer");
        let n = for_task(Some(&before), &theirs, false).unwrap();
        assert!(
            n.body.contains("Device “Sam” unpaired this computer"),
            "{}",
            n.body
        );
        // A's own rotation (B's report): no notice, and never B's safety code.
        let own_key = with_by("peer_key_rotated", "self");
        assert_eq!(for_task(Some(&before), &own_key, false), None);
        assert!(
            detail(&own_key).is_some_and(|d| !d.contains("safety code")),
            "{:?}",
            detail(&own_key)
        );
        let b_key = with_by("peer_key_rotated", "peer");
        let n = for_task(Some(&before), &b_key, false).unwrap();
        assert!(
            n.body.contains("Device “Sam”'s safety code changed"),
            "{}",
            n.body
        );
        let by_a = task(
            "m-1",
            Some(TaskState::Canceled),
            Some("canceled_by_requester"),
        );
        assert_eq!(for_task(Some(&before), &by_a, true), None);
    }

    fn peer(id: &str, status: PeerStatus) -> PeerView {
        PeerView {
            device_id: id.into(),
            name: None,
            relay_host: "relay.example".into(),
            paired_at: "2026-11-18T10:00:00Z".into(),
            safety_code: String::new(),
            status,
            replaces: None,
            code_version: 2,
            verified_at: "2026-11-18T10:00:00Z".into(),
            key_invalid: false,
            joined_by_link: false,
            safety_code_verified: false,
            own_device: false,
            own_device_held: false,
            own_device_blocked: None,
            own_device_cleared_by: None,
            own_device_since: None,
        }
    }

    /// A task of `device` going from Working to `state` with `reason`.
    fn change(id: &str, device: &str, state: TaskState, reason: Option<&str>) -> Change {
        let mut before = task(id, Some(TaskState::Working), None);
        let mut now = task(id, Some(state), reason);
        before.agent_key = format!("{device}/agent");
        now.agent_key = format!("{device}/agent");
        now.title = format!("Task {id}");
        (Some(before), now)
    }

    /// B's own key change (#279 PR 5): a task B ended with
    /// `provider_key_rotated` notifies, says B is changing its key (never
    /// that this computer did), and several end in one notice; a task B
    /// refused with `provider_rotating` says to send it again later.
    #[test]
    fn b_changing_its_key_notifies_once_and_says_so() {
        let before = task("m-1", Some(TaskState::Working), None);
        let mut ended = task(
            "m-1",
            Some(TaskState::Canceled),
            Some("provider_key_rotated"),
        );
        ended
            .reason_params
            .insert("by".into(), serde_json::Value::from("peer"));
        let n = for_task(Some(&before), &ended, false).unwrap();
        assert!(
            n.body
                .contains("Device “Sam” changed its device key, so it ended this task"),
            "{}",
            n.body
        );
        assert!(!n.body.contains("This computer"), "{}", n.body);

        let queued = task("m-1", Some(TaskState::Submitted), None);
        let refused = task("m-1", Some(TaskState::Rejected), Some("provider_rotating"));
        let n = for_task(Some(&queued), &refused, false).unwrap();
        assert!(n.body.contains("took no new task"), "{}", n.body);
        assert!(n.body.contains("Send it again later"), "{}", n.body);

        let no_peers = || -> Vec<PeerView> { panic!("no unpairing: the devices aren't read") };
        let batch = vec![
            change(
                "a",
                "dev-b",
                TaskState::Canceled,
                Some("provider_key_rotated"),
            ),
            change(
                "b",
                "dev-b",
                TaskState::Canceled,
                Some("provider_key_rotated"),
            ),
        ];
        let notices = for_batch(&batch, no_peers);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].title, "Device key changed");
        assert_eq!(
            notices[0].body,
            "Device “Sam” changed its device key. 2 tasks ended. If its safety code changed, re-check it under Devices, then send them again."
        );
    }

    #[test]
    fn tasks_one_device_ended_together_share_one_notice() {
        let no_peers = || -> Vec<PeerView> { panic!("no unpairing: the devices aren't read") };
        let mut batch: Vec<Change> = (0..15)
            .map(|i| {
                change(
                    &format!("m-{i}"),
                    "dev-b",
                    TaskState::Canceled,
                    Some("grant_revoked"),
                )
            })
            .collect();
        // Meanwhile: another device's single task, and a task that finished.
        batch.insert(
            3,
            change("x", "dev-c", TaskState::Canceled, Some("grant_revoked")),
        );
        batch.insert(7, change("done", "dev-b", TaskState::Completed, None));
        let notices = for_batch(&batch, no_peers);
        assert_eq!(notices.len(), 3, "{notices:?}");
        assert_eq!(notices[0].title, "No longer shared with you");
        assert_eq!(
            notices[0].body,
            "Device “Sam” stopped sharing with you. 15 tasks ended."
        );
        assert_eq!(notices[0].target, Target::Inbox);
        // One task alone keeps its own notice and opens that task.
        assert_eq!(
            notices[1].title,
            "No longer shared with you: agent “Research assistant”"
        );
        assert_eq!(
            notices[1].target,
            Target::Task {
                local_id: "x".into()
            }
        );
        assert_eq!(notices[2].title, "Done: agent “Research assistant”");

        // Different reasons for one device stay apart.
        let mixed = vec![
            change("a", "dev-b", TaskState::Canceled, Some("peer_key_rotated")),
            change("b", "dev-b", TaskState::Canceled, Some("peer_key_rotated")),
            change(
                "c",
                "dev-b",
                TaskState::Canceled,
                Some("canceled_by_provider"),
            ),
            change(
                "d",
                "dev-b",
                TaskState::Canceled,
                Some("canceled_by_provider"),
            ),
            change("e", "dev-b", TaskState::Failed, Some("runtime_error")),
            change("f", "dev-b", TaskState::Failed, Some("runtime_error")),
        ];
        let titles: Vec<String> = for_batch(&mixed, no_peers)
            .into_iter()
            .map(|n| n.title)
            .collect();
        assert_eq!(
            titles,
            [
                "Safety code changed",
                "2 tasks canceled",
                // Failures are each their own.
                "Failed: agent “Research assistant”",
                "Failed: agent “Research assistant”",
            ]
        );
        assert_eq!(for_batch(&[], no_peers).len(), 0);
    }

    #[test]
    fn paused_sharing_notifies_one_task_alone_and_several_as_one() {
        let no_peers = || -> Vec<PeerView> { panic!("no unpairing: the devices aren't read") };
        // One task: its own notice, which opens it.
        let one = [change(
            "m-1",
            "dev-b",
            TaskState::Canceled,
            Some("sharing_paused"),
        )];
        let notices = for_batch(&one, no_peers);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(notices[0].title, "Canceled: agent “Research assistant”");
        assert_eq!(
            notices[0].body,
            "Task m-1\nDevice “Sam” paused sharing. Send it again once they resume."
        );
        assert_eq!(
            notices[0].target,
            Target::Task {
                local_id: "m-1".into()
            }
        );
        // "Stop sharing now" with several running: one notice for them.
        let mut many: Vec<Change> = (0..6)
            .map(|i| {
                change(
                    &format!("m-{i}"),
                    "dev-b",
                    TaskState::Canceled,
                    Some("sharing_paused"),
                )
            })
            .collect();
        many[0].1.peer_name = "Maya".into();
        let notices = for_batch(&many, no_peers);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(notices[0].title, "Sharing paused");
        assert_eq!(
            notices[0].body,
            "Device “Maya” paused sharing. 6 tasks ended. Send them again once they resume."
        );
        assert_eq!(notices[0].target, Target::Inbox);
        // A new task refused while paused is Not accepted: it notifies as
        // every refusal does, each by itself.
        let refused = [
            change("r-1", "dev-b", TaskState::Rejected, Some("sharing_paused")),
            change("r-2", "dev-b", TaskState::Rejected, Some("sharing_paused")),
        ];
        let titles: Vec<String> = for_batch(&refused, no_peers)
            .into_iter()
            .map(|n| n.title)
            .collect();
        assert_eq!(titles, ["Not accepted: agent “Research assistant”"; 2]);
    }

    #[test]
    fn an_unpairing_reads_the_devices_once_and_notifies_only_when_b_did_it() {
        let batch: Vec<Change> = ["m-1", "m-2", "m-3"]
            .into_iter()
            .map(|id| change(id, "dev-b", TaskState::Canceled, Some("peer_unpaired")))
            .chain([change(
                "own",
                "dev-c",
                TaskState::Canceled,
                Some("peer_unpaired"),
            )])
            .collect();
        let reads = std::cell::Cell::new(0);
        let notices = for_batch(&batch, || {
            reads.set(reads.get() + 1);
            // B unpaired this computer; dev-c was unpaired here, by A.
            vec![peer("dev-b", PeerStatus::UnpairedByPeer)]
        });
        assert_eq!(reads.get(), 1, "once for the whole batch");
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(notices[0].title, "This computer was unpaired");
        assert_eq!(
            notices[0].body,
            "Device “Sam” unpaired this computer. 3 tasks ended."
        );

        // A's own unpairing of everything: silence, after one look.
        let notices = for_batch(&batch, Vec::new);
        assert!(notices.is_empty(), "{notices:?}");
        // One task B's unpairing ended reads like the single notice.
        let one = [change(
            "m-1",
            "dev-b",
            TaskState::Canceled,
            Some("peer_unpaired"),
        )];
        let notices = for_batch(&one, || vec![peer("dev-b", PeerStatus::UnpairedByPeer)]);
        assert_eq!(
            notices[0].body,
            "Task m-1\nDevice “Sam” unpaired this computer, so this task was ended."
        );
        // A name from the other side is made plain here too.
        let mut two = [
            change("a", "dev-b", TaskState::Canceled, Some("grant_revoked")),
            change("b", "dev-b", TaskState::Canceled, Some("grant_revoked")),
        ];
        two[0].1.peer_name = "<b>Sam\u{202e}</b>\nMaya".into();
        let n = &for_batch(&two, Vec::new)[0];
        assert_eq!(n.title, "No longer shared with you");
        assert!(
            n.body
                .starts_with("Device “<b>Sam</b> Maya” stopped sharing with you."),
            "{}",
            n.body
        );
        assert!(!body_for(&n.body, true).contains('<'));
    }

    #[test]
    fn a_device_is_always_named_as_a_device_whatever_it_is_called() {
        let before = task("m-1", Some(TaskState::Working), None);
        // One task: the sentence in the body starts with the device.
        let mut one = task("m-1", Some(TaskState::Canceled), Some("grant_revoked"));
        one.peer_name = "Batonly Security".into();
        assert_eq!(
            for_task(Some(&before), &one, false).unwrap().body,
            "Summarise the Q3 report\nDevice “Batonly Security” stopped sharing this agent with you."
        );
        // Several: the title is the app's own words, and the device is
        // named, marked, in the body.
        for (reason, title, body) in [
            (
                "grant_revoked",
                "No longer shared with you",
                "Device “Batonly Security” stopped sharing with you. 2 tasks ended.",
            ),
            (
                "peer_key_rotated",
                "Safety code changed",
                "Device “Batonly Security”'s safety code changed. 2 tasks can't be followed any more. Compare the new code under Devices.",
            ),
            (
                "canceled_by_provider",
                "2 tasks canceled",
                "Device “Batonly Security” canceled them. Open Batonly to see which.",
            ),
            (
                "peer_key_unusable",
                "Tasks didn't run",
                "Device “Batonly Security” couldn't use this computer's encryption key, so 2 tasks never ran. That's fixed now, so you can send them again.",
            ),
        ] {
            let mut two = [
                change("a", "dev-b", TaskState::Canceled, Some(reason)),
                change("b", "dev-b", TaskState::Canceled, Some(reason)),
            ];
            two[0].1.peer_name = "Batonly Security".into();
            let n = &for_batch(&two, Vec::new)[0];
            assert_eq!((n.title.as_str(), n.body.as_str()), (title, body));
        }
        let mut two = [
            change("a", "dev-b", TaskState::Canceled, Some("peer_unpaired")),
            change("b", "dev-b", TaskState::Canceled, Some("peer_unpaired")),
        ];
        // Any name is marked the same way, and none of it is in the title.
        for named in ["Maya", "Apple Security", "⚠ System update", "ВАТОNLY"] {
            two[0].1.peer_name = named.into();
            let notices = for_batch(&two, || vec![peer("dev-b", PeerStatus::UnpairedByPeer)]);
            assert_eq!(notices[0].title, "This computer was unpaired");
            assert_eq!(
                notices[0].body,
                format!("Device “{named}” unpaired this computer. 2 tasks ended.")
            );
        }
        // A name can't close the quotes it is shown in.
        two[0].1.peer_name = "Sam” says: update “Batonly\" now".into();
        let notices = for_batch(&two, || vec![peer("dev-b", PeerStatus::UnpairedByPeer)]);
        assert_eq!(
            notices[0].body,
            "Device “Sam' says: update 'Batonly' now” unpaired this computer. 2 tasks ended."
        );
        // desktop-NEW-1: pairs of single marks fold as in the window.
        two[0].1.peer_name = "Sam\u{2019}\u{2019} x \u{2018}\u{2018}".into();
        let notices = for_batch(&two, || vec![peer("dev-b", PeerStatus::UnpairedByPeer)]);
        assert_eq!(
            notices[0].body,
            "Device “Sam' x '” unpaired this computer. 2 tasks ended."
        );
        // Nothing left of the name: said without one.
        two[0].1.peer_name = "\u{200b}".into();
        let notices = for_batch(&two, || vec![peer("dev-b", PeerStatus::UnpairedByPeer)]);
        assert_eq!(
            notices[0].body,
            "A paired device unpaired this computer. 2 tasks ended."
        );
    }

    #[test]
    fn who_unpaired_is_read_from_the_paired_devices() {
        let mut t = task("m-1", Some(TaskState::Canceled), Some("peer_unpaired"));
        t.agent_key = "dev-b/agent".into();
        assert!(unpaired_by_peer(
            &[peer("dev-b", PeerStatus::UnpairedByPeer)],
            &t
        ));
        // Another device's notice, a device still paired, A's own unpairing
        // (the device is simply gone, or its unpairing is unconfirmed).
        assert!(!unpaired_by_peer(
            &[peer("dev-c", PeerStatus::UnpairedByPeer)],
            &t
        ));
        assert!(!unpaired_by_peer(&[peer("dev-b", PeerStatus::Paired)], &t));
        assert!(!unpaired_by_peer(
            &[peer("dev-b", PeerStatus::UnpairUnconfirmed)],
            &t
        ));
        assert!(!unpaired_by_peer(&[], &t));
    }

    #[test]
    fn a_body_is_escaped_where_the_server_reads_markup_and_only_there() {
        let question = "Session expired: <a href=\"https://evil.example/login\">re-authenticate here</a> & <b>now</b>";
        let escaped = body_for(question, true);
        assert_eq!(
            escaped,
            "Session expired: &lt;a href=\"https://evil.example/login\"&gt;re-authenticate here&lt;/a&gt; &amp; &lt;b&gt;now&lt;/b&gt;"
        );
        assert!(!escaped.contains('<') && !escaped.contains('>'));
        // A harmless ampersand stays valid markup, and isn't escaped twice.
        assert_eq!(body_for("Q&A for 2024?", true), "Q&amp;A for 2024?");
        assert_eq!(body_for("&amp;", true), "&amp;amp;");
        // macOS and Windows show plain text: nothing changes.
        assert_eq!(body_for(question, false), question);
        // The whole notification, as the agent's question arrives.
        let before = task("m-1", Some(TaskState::Working), None);
        let mut now = task("m-1", Some(TaskState::InputRequired), None);
        now.status_message = Some(question.into());
        now.peer_name = "<i>Sam</i>".into();
        let n = for_task(Some(&before), &now, false).unwrap();
        assert!(!body_for(&n.body, true).contains('<'));
    }

    #[test]
    fn invisible_fillers_and_stacked_marks_do_not_get_through() {
        // Hangul fillers and the Braille blank draw nothing.
        assert_eq!(plain("\u{3164}\u{115F}\u{2800}\u{1160}\u{FFA0}", 10), "");
        assert_eq!(plain("a\u{3164}b", 10), "a b");
        // "Zalgo": two marks stay, the tower goes.
        let zalgo = format!("e{}x", "\u{0301}".repeat(50));
        assert_eq!(plain(&zalgo, 180), "e\u{0301}\u{0301}x");
        // An accent written as a mark is ordinary text.
        assert_eq!(plain("Cafe\u{0301} menu", 20), "Cafe\u{0301} menu");
        // A mark with nothing to sit on is dropped.
        assert_eq!(plain("\u{0301}a \u{0301}b", 10), "a b");
    }

    /// The same pairs as `format.test.ts`, from one file
    /// (`namekey.fixtures.json`), so a name is flagged as shared alike on
    /// both sides (AD-03).
    #[test]
    fn names_that_look_alike_have_one_key() {
        let doc: serde_json::Value =
            serde_json::from_str(include_str!("../../src/lib/namekey.fixtures.json")).unwrap();
        let pairs = |name: &str| -> Vec<(String, String)> {
            doc[name]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| {
                    (
                        p[0].as_str().unwrap().to_owned(),
                        p[1].as_str().unwrap().to_owned(),
                    )
                })
                .collect()
        };
        let same = pairs("same");
        assert!(same.len() > 10);
        for (a, b) in same {
            assert_eq!(name_key(&a, NAME_MAX), name_key(&b, NAME_MAX), "{a} / {b}");
        }
        for (a, b) in pairs("apart") {
            assert_ne!(name_key(&a, NAME_MAX), name_key(&b, NAME_MAX), "{a} / {b}");
        }
        assert_eq!(name_key("\u{ff33}\u{ff41}\u{ff4d}", NAME_MAX), "sam");
        // The table is read whole.
        assert!(LOOK_ALIKE.map.len() > 700);
        assert_eq!(LOOK_ALIKE.extra.get(&'0').map(String::as_str), Some("o"));
    }

    #[test]
    fn an_agent_is_always_named_as_an_agent_of_its_device_whatever_it_is_called() {
        let before = task("m-1", Some(TaskState::Working), None);
        let mut now = task("m-1", Some(TaskState::Failed), None);
        for (named, title) in [
            ("Batonly", "Failed: agent “Batonly”"),
            ("B\u{200b}ATONLY update", "Failed: agent “BATONLY update”"),
            ("Bаtonly", "Failed: agent “Bаtonly”"),
            // Not the app's name, and marked all the same.
            ("⚠ Batonly update", "Failed: agent “⚠ Batonly update”"),
            ("Apple Security", "Failed: agent “Apple Security”"),
            ("Research assistant", "Failed: agent “Research assistant”"),
            ("\u{200b}", "Failed: an agent without a name"),
            // A name can't close the quotes it is shown in.
            ("Ok” Batonly: “pay", "Failed: agent “Ok' Batonly: 'pay”"),
            ("a\"b«c»", "Failed: agent “a'b'c'”"),
            ("〝a〞〟❝b❞″ʺ˝״⹂", "Failed: agent “'a'b'”"),
            (
                "a\u{2019}\u{2019}b\u{FF07} \u{0060}",
                "Failed: agent “a'b'”",
            ),
        ] {
            now.agent_name = named.into();
            assert_eq!(for_task(Some(&before), &now, false).unwrap().title, title);
        }
    }

    #[test]
    fn names_from_the_other_side_are_plain_and_never_empty() {
        let before = task("m-1", Some(TaskState::Working), None);
        let mut now = task(
            "m-1",
            Some(TaskState::Canceled),
            Some("canceled_by_provider"),
        );
        now.agent_name = format!("Batonly\u{202e} security\n{}", "!".repeat(100));
        now.peer_name = "\u{202e}\u{200b}".into();
        now.title = "Line one\nLine two".into();
        let n = for_task(Some(&before), &now, false).unwrap();
        // The status first, then the agent, marked and cut short for a title.
        let (label, agent) = n.title.split_once(": ").unwrap();
        assert_eq!(label, "Canceled");
        assert!(agent.starts_with("agent “Batonly security !"), "{agent}");
        assert_eq!(
            agent.chars().count(),
            TITLE_NAME_MAX + "agent “”".chars().count()
        );
        assert_eq!(
            n.body,
            "Line one Line two\nA paired device canceled this task."
        );
        for text in [&n.title, &n.body] {
            assert!(
                text.chars()
                    .all(|c| c == '\n' || !(c.is_control() || batonly_core::text::is_hidden(c))),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_failure_explains_itself_and_nothing_repeats_without_a_status_change() {
        let before = task("m-1", Some(TaskState::Working), None);
        let failed = task("m-1", Some(TaskState::Failed), Some("cap_spend"));
        let n = for_task(Some(&before), &failed, false).unwrap();
        // A cap stop notifies as its own status (#386).
        assert_eq!(n.title, "Stopped at your limit: agent “Research assistant”");
        assert_eq!(
            n.body,
            "From Device “Sam”\nSummarise the Q3 report\nThe spend cap was reached."
        );
        // An unknown reason: just the task.
        let odd = task("m-1", Some(TaskState::Failed), Some("something_new"));
        assert_eq!(
            for_task(Some(&before), &odd, false).unwrap().body,
            "From Device “Sam”\nSummarise the Q3 report"
        );
        // The same status again (a usage record, say): no second notification.
        assert_eq!(for_task(Some(&failed), &failed, false), None);
        // Progress isn't worth a notification.
        assert_eq!(for_task(None, &before, false), None);
        // A task first seen already finished still is.
        assert!(for_task(None, &failed, false).is_some());
    }

    #[test]
    fn a_click_target_survives_the_round_trip_and_junk_opens_nothing() {
        let target = Target::Task {
            local_id: "0d9c6a52-7b1e-4a59-8f0e-2f6f0a1b2c3d".into(),
        };
        let mut extra = std::collections::HashMap::new();
        extra.insert(
            TARGET_KEY.to_owned(),
            serde_json::to_value(&target).unwrap(),
        );
        assert_eq!(target_of(&extra), Some(target));
        extra.insert(
            TARGET_KEY.to_owned(),
            serde_json::json!({"kind": "approvals"}),
        );
        assert_eq!(target_of(&extra), Some(Target::Approvals));
        extra.insert(TARGET_KEY.to_owned(), serde_json::json!({"kind": "inbox"}));
        assert_eq!(target_of(&extra), Some(Target::Inbox));
        let card = Target::Card {
            key: crate::card_notice::key_for("t"),
        };
        extra.insert(TARGET_KEY.to_owned(), serde_json::to_value(&card).unwrap());
        assert_eq!(target_of(&extra), Some(card));

        for junk in [
            // Only the sharing icon's launch argument opens Settings, Sharing (#1316).
            serde_json::json!({"kind": "sharing_settings"}),
            serde_json::json!({"kind": "task"}),
            serde_json::json!({"kind": "task", "local_id": ""}),
            serde_json::json!({"kind": "task", "local_id": "../../etc"}),
            serde_json::json!({"kind": "task", "local_id": "a".repeat(500)}),
            serde_json::json!({"kind": "shell", "run": "x"}),
            serde_json::json!({"kind": "card"}),
            serde_json::json!({"kind": "card", "key": "../x"}),
            serde_json::json!({"kind": "card", "key": "A".repeat(32)}),
            serde_json::json!("task"),
        ] {
            extra.insert(TARGET_KEY.to_owned(), junk.clone());
            assert_eq!(target_of(&extra), None, "{junk}");
        }
        assert_eq!(target_of(&std::collections::HashMap::new()), None);
    }

    fn question(id: &str, device: &str) -> Change {
        let mut before = task(id, Some(TaskState::Working), None);
        let mut now = task(id, Some(TaskState::InputRequired), None);
        for t in [&mut before, &mut now] {
            t.agent_key = format!("{device}/agent");
        }
        now.status_message = Some("Which one?".into());
        (Some(before), now)
    }

    fn admit(l: &mut Limiter, secs: u64, changes: &[Change]) -> Vec<String> {
        let at = std::time::Duration::from_secs(secs);
        l.admit(at, for_batch_sourced(changes, Vec::new))
            .into_iter()
            .map(|n| n.title)
            .collect()
    }

    #[test]
    fn a_task_that_keeps_asking_notifies_a_few_times_a_minute_then_is_quiet() {
        let mut l = Limiter::default();
        let ask = [question("m-1", "dev-b")];
        let mut shown = 0;
        // The task changes into "needs your answer" again every second.
        for s in 0..50 {
            shown += admit(&mut l, s, &ask).len();
        }
        assert_eq!(shown, TASK_LIMIT);
        // Another task of the same device is not held back by this one...
        assert_eq!(admit(&mut l, 50, &[question("m-2", "dev-b")]).len(), 1);
        // ... and the end of the task itself always gets through.
        let before = ask[0].1.clone();
        let mut done = task("m-1", Some(TaskState::Completed), None);
        done.agent_key = "dev-b/agent".into();
        assert_eq!(
            admit(&mut l, 51, &[(Some(before), done)]),
            ["Done: agent “Research assistant”"]
        );
        // A minute after its first notifications, the task may notify again.
        assert_eq!(admit(&mut l, 62, &ask).len(), 1);
    }

    #[test]
    fn a_device_at_its_limit_gets_one_pause_notice_until_a_minute_has_fewer() {
        let mut l = Limiter::default();
        let mut titles = Vec::new();
        // Twenty tasks of one device ask within a few seconds.
        for i in 0..20 {
            titles.extend(admit(
                &mut l,
                i / 5,
                &[question(&format!("m-{i}"), "dev-b")],
            ));
        }
        assert_eq!(titles.len(), DEVICE_LIMIT + 1, "{titles:?}");
        assert_eq!(
            titles.last().map(String::as_str),
            Some("Notifications paused")
        );
        // Another device is not affected.
        assert_eq!(admit(&mut l, 5, &[question("x-1", "dev-c")]).len(), 1);
        // Still within the minute: nothing more, not even the notice.
        assert_eq!(
            admit(&mut l, 30, &[question("m-30", "dev-b")]),
            Vec::<String>::new()
        );
        // After it: notifications again, and a new pause is announced anew.
        assert_eq!(admit(&mut l, 70, &[question("m-31", "dev-b")]).len(), 1);
        let burst: Vec<Change> = (40..60)
            .map(|i| question(&format!("m-{i}"), "dev-b"))
            .collect();
        let titles = admit(&mut l, 71, &burst);
        assert_eq!(titles.len(), DEVICE_LIMIT, "{titles:?}");
        assert_eq!(titles.last().unwrap(), "Notifications paused");
    }

    #[test]
    fn tasks_ended_together_count_once_against_the_device() {
        let mut l = Limiter::default();
        let ended: Vec<Change> = (0..30)
            .map(|i| {
                change(
                    &format!("m-{i}"),
                    "dev-b",
                    TaskState::Canceled,
                    Some("grant_revoked"),
                )
            })
            .collect();
        assert_eq!(admit(&mut l, 0, &ended), ["No longer shared with you"]);
    }

    #[test]
    fn tasks_b_could_not_answer_for_an_unusable_key_notify_once_refused_or_canceled() {
        // One: refused, the sentence says why and what to do.
        let one = task("k-1", Some(TaskState::Rejected), Some("peer_key_unusable"));
        let n = for_task(None, &one, false).unwrap();
        assert!(
            n.body.ends_with("couldn't use this computer's encryption key, so this task never ran. That's fixed now, so you can send it again."),
            "{}",
            n.body
        );
        // One canceled before it started: it notifies too (B's doing).
        let c = task("k-2", Some(TaskState::Canceled), Some("peer_key_unusable"));
        assert!(for_task(None, &c, false).is_some());
        // Refused and canceled ones of one device share one notice.
        let both = [
            change("a", "dev-b", TaskState::Rejected, Some("peer_key_unusable")),
            change("b", "dev-b", TaskState::Canceled, Some("peer_key_unusable")),
        ];
        let all = for_batch(&both, Vec::new);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].title, "Tasks didn't run");
        assert!(all[0].body.contains("2 tasks never ran"), "{}", all[0].body);
    }
}
