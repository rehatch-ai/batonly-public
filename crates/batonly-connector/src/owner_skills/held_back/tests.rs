use super::*;
use crate::sharing::tests::{dev, grant};

/// A friend's grant on `research` whose policy for `trip-planner` is `p`
/// (`None`: not named, so the grant's default, `never`, applies).
fn friend_grant(peer: &DeviceId, p: Option<SkillPolicy>) -> (DeviceId, Grant) {
    let mut g = grant(peer, &["research"], GrantStatus::Active);
    g.expires_at = None;
    if let Some(p) = p {
        g.agents[0].skills.insert("trip-planner".to_owned(), p);
    }
    (peer.clone(), g)
}

fn named(peer: &DeviceId, name: &str) -> Pairing {
    Pairing {
        peer: peer.clone(),
        name: Some(name.to_owned()),
        own_device: false,
    }
}

fn short(peer: &DeviceId) -> String {
    peer.as_str().chars().take(8).collect()
}

fn held(grants: &[(DeviceId, Grant)], pairings: &[Pairing]) -> Vec<Friend> {
    from_grants(
        grants,
        pairings,
        "research",
        "trip-planner",
        Timestamp::now(),
    )
}

#[test]
fn who_is_held_back() {
    let (never, ask, auto, default, own, revoked, mode3, other) = (
        dev(1),
        dev(2),
        dev(3),
        dev(4),
        dev(5),
        dev(6),
        dev(7),
        dev(8),
    );
    let mut gs = vec![
        friend_grant(&never, Some(SkillPolicy::Never)),
        friend_grant(&ask, Some(SkillPolicy::Ask)),
        friend_grant(&auto, Some(SkillPolicy::Auto)),
        // Not named: the grant's default (`never` in the example).
        friend_grant(&default, None),
        friend_grant(&own, Some(SkillPolicy::Never)),
        friend_grant(&revoked, Some(SkillPolicy::Never)),
        friend_grant(&mode3, Some(SkillPolicy::Never)),
        friend_grant(&other, Some(SkillPolicy::Never)),
    ];
    gs[5].1.status = GrantStatus::Revoked;
    gs[6].1.agents[0].modes = vec![Mode::AHostsExecution];
    gs[7].1.agents[0].agent_id = "writer".parse().unwrap();
    let mut pairings = vec![
        named(&never, "Maya"),
        named(&ask, "Ann"),
        named(&default, "Zed"),
        named(&own, "Me"),
    ];
    pairings[3].own_device = true;
    let f = held(&gs, &pairings);
    let got: Vec<(Option<&str>, Held)> = f.iter().map(|f| (f.name.as_deref(), f.held)).collect();
    // Named first, by name. The owner's own device, a revoked grant, a
    // Mode 3 only agent and another agent are left out.
    assert_eq!(
        got,
        [
            (Some("Ann"), Held::Waits),
            (Some("Maya"), Held::Refused),
            (Some("Zed"), Held::Refused),
        ]
    );
    // An expired grant is left out too.
    let mut late = friend_grant(&never, Some(SkillPolicy::Never));
    late.1.expires_at = Some(Timestamp::now());
    assert_eq!(held(&[late], &pairings), []);
}

#[test]
fn one_named_friend_switching_on() {
    let maya = dev(1);
    let p = [named(&maya, "Maya")];
    // Shared agent: the skill stays off until the friend's access ends or
    // the owner lets them use it.
    let f = held(&[friend_grant(&maya, Some(SkillPolicy::Never))], &p);
    assert_eq!(
        left_out_lines("trip-planner", &f),
        [
            "trip-planner stays off for now, so Maya's cards work as before. It starts once Maya's access ends or you let Maya use it.",
            "To let Maya use it: batonly grant issue Maya --skill trip-planner=auto",
        ]
    );
    // An explicit ask keeps the today wait line (the skill stays loaded).
    let f = held(&[friend_grant(&maya, Some(SkillPolicy::Ask))], &p);
    assert_eq!(
        left_out_lines("trip-planner", &f),
        [
            "Maya's access leaves out trip-planner. While it's on, every card from Maya waits for you.",
            "To let Maya use it: batonly grant issue Maya --skill trip-planner=auto",
        ]
    );
    // Per-requester copy: the friend keeps what they had.
    let mut f = held(&[friend_grant(&maya, Some(SkillPolicy::Never))], &p);
    f[0].own_copy = true;
    assert_eq!(
        left_out_lines("trip-planner", &f),
        [
            "Maya keeps what they had and does not get trip-planner. Their cards work as before. People you invite from now on get it.",
            "To let Maya use it: batonly grant issue Maya --skill trip-planner=auto",
        ]
    );
    // Per-requester explicit ask still waits for the owner as before.
    let mut f = held(&[friend_grant(&maya, Some(SkillPolicy::Ask))], &p);
    f[0].own_copy = true;
    assert_eq!(
        left_out_lines("trip-planner", &f),
        [
            "Maya's access leaves out trip-planner. While it's on, every card from Maya waits for you.",
            "To let Maya use it: batonly grant issue Maya --skill trip-planner=auto",
        ]
    );
}

#[test]
fn one_nameless_friend_switching_on() {
    let d = dev(1);
    let s = short(&d);
    for p in [vec![], vec![named(&d, "\u{200b}\n")]] {
        let f = held(&[friend_grant(&d, Some(SkillPolicy::Never))], &p);
        assert_eq!(
            left_out_lines("trip-planner", &f),
            [
                "trip-planner stays off for now, so that friend's cards work as before. It starts once that friend's access ends or you let that friend use it.".to_owned(),
                format!(
                    "To let that friend use it: batonly grant issue {d} --skill trip-planner=auto"
                ),
            ]
        );
    }
    let f = held(&[friend_grant(&d, Some(SkillPolicy::Ask))], &[]);
    assert_eq!(
        left_out_lines("trip-planner", &f)[0],
        format!(
            "A friend with no name (device {s}\u{2026}) has access that leaves out trip-planner. While it's on, every card from that friend waits for you."
        )
    );
    let mut f = held(&[friend_grant(&d, Some(SkillPolicy::Never))], &[]);
    f[0].own_copy = true;
    assert_eq!(
        left_out_lines("trip-planner", &f)[0],
        "That friend keeps what they had and does not get trip-planner. Their cards work as before. People you invite from now on get it."
    );
}

/// The command names a friend by name only when the name is one plain
/// word that names this device alone; else by the full device ID.
#[test]
fn the_command_takes_what_grant_issue_accepts() {
    let (a, b) = (dev(1), dev(2));
    let line = |pairings: &[Pairing]| {
        let f = held(&[friend_grant(&a, None)], pairings);
        left_out_lines("trip-planner", &f)[1].clone()
    };
    for name in ["Maya Lee", "-x", "Maya;rm", "Ma\u{301}ya"] {
        assert!(
            line(&[named(&a, name)]).contains(&format!("grant issue {a} ")),
            "{name}"
        );
    }
    // Another device with the same name, or one whose ID starts with it.
    assert!(line(&[named(&a, "Maya"), named(&b, "Maya")]).contains(&format!("grant issue {a} ")));
    // A device whose ID starts with a plain word (the first such test key).
    let c = (3..=255)
        .map(dev)
        .find(|d| {
            d.as_str()
                .chars()
                .take(5)
                .all(|c| c.is_ascii_alphanumeric())
        })
        .unwrap();
    let prefix: String = c.as_str().chars().take(5).collect();
    assert!(line(&[named(&a, &prefix), named(&c, "Bo")]).contains(&format!("grant issue {a} ")));
    assert!(line(&[named(&a, "Maya.L-2")]).contains("grant issue Maya.L-2 "));
}

#[test]
fn several_friends_switching_on() {
    let (maya, d) = (dev(1), dev(2));
    let s = short(&d);
    let f = held(
        &[
            friend_grant(&d, Some(SkillPolicy::Ask)),
            friend_grant(&maya, Some(SkillPolicy::Never)),
        ],
        &[named(&maya, "Maya")],
    );
    // Shared agent with one friend leaving the skill out: the skill stays
    // off for everyone, so no card waits while it is off.
    assert_eq!(
        left_out_lines("trip-planner", &f),
        [
            "trip-planner stays off for now, so your friends' cards work as before. It starts once none of them leaves it out: end their access or let each use it.",
            "To let one use it: batonly grant issue <friend> --skill trip-planner=auto",
        ]
    );
    // A copy per requester with mixed friends: each friend's own outcome.
    let mut per = f.clone();
    for x in &mut per {
        x.own_copy = true;
    }
    let lines = left_out_lines("trip-planner", &per);
    assert_eq!(lines.len(), 3);
    assert!(lines.contains(
        &"Maya keeps what they had and does not get trip-planner. Their cards work as before. People you invite from now on get it.".to_owned()
    ));
    assert!(lines.contains(&format!(
        "A friend with no name (device {s}\u{2026}) has access that leaves out trip-planner. While it's on, every card from that friend waits for you."
    )));
    assert!(lines.contains(
        &"To let one use it: batonly grant issue <friend> --skill trip-planner=auto".to_owned()
    ));
    // Shared friends all on explicit ask: the skill loads and their cards
    // wait.
    let all_ask = held(
        &[
            friend_grant(&maya, Some(SkillPolicy::Ask)),
            friend_grant(&d, Some(SkillPolicy::Ask)),
        ],
        &[named(&maya, "Maya")],
    );
    let lines = left_out_lines("trip-planner", &all_ask);
    assert!(lines[0].contains("2 friends' access leaves out trip-planner. While it's on:"));
    assert!(
        lines
            .iter()
            .any(|l| l.contains("Maya: every card waits for you"))
    );
    assert!(!lines.iter().any(|l| l.contains("refused")));
}

#[test]
fn over_five_friends() {
    let peers: Vec<DeviceId> = (1..=8).map(dev).collect();
    let gs: Vec<_> = peers
        .iter()
        .map(|p| friend_grant(p, Some(SkillPolicy::Never)))
        .collect();
    let names = ["A1", "A2", "A3", "A4", "A5", "A6", "A7", "A8"];
    let ps: Vec<Pairing> = peers.iter().zip(names).map(|(p, n)| named(p, n)).collect();
    let f = held(&gs, &ps);
    let l = left_out_lines("trip-planner", &f);
    assert_eq!(
        l,
        [
            "trip-planner stays off for now, so your friends' cards work as before. It starts once none of them leaves it out: end their access or let each use it.",
            "To let one use it: batonly grant issue <friend> --skill trip-planner=auto",
        ]
    );
    let mut per = f.clone();
    for x in &mut per {
        x.own_copy = true;
    }
    assert_eq!(
        left_out_lines("trip-planner", &per),
        [
            "8 friends keep what they had and do not get trip-planner. Their cards work as before. People you invite from now on get it.",
            "To let one use it: batonly grant issue <friend> --skill trip-planner=auto",
        ]
    );

    let w = withdrawn_lines("trip-planner", &f);
    assert_eq!(
        w[0],
        "trip-planner changed since you switched it on, so friends don't get it until you switch it on again. These friends' cards are no longer held back by it:"
    );
    assert_eq!(
        w[1..6],
        names[..5]
            .iter()
            .map(|n| format!("  {n}"))
            .collect::<Vec<_>>()
    );
    assert_eq!(w[6], "  and 3 more");
    assert_eq!(w.len(), 7);
}

#[test]
fn withdrawn_and_switched_off() {
    let (maya, d) = (dev(1), dev(2));
    let s = short(&d);
    let one = held(
        &[friend_grant(&maya, Some(SkillPolicy::Ask))],
        &[named(&maya, "Maya")],
    );
    assert_eq!(
        withdrawn_lines("trip-planner", &one),
        [
            "trip-planner changed since you switched it on, so friends don't get it until you switch it on again. Maya's cards are no longer held back by it."
        ]
    );
    assert_eq!(
        switched_off_lines("trip-planner", &one),
        ["trip-planner is off. Maya's cards are no longer held back by it."]
    );
    let nameless = held(&[friend_grant(&d, None)], &[]);
    assert_eq!(
        withdrawn_lines("trip-planner", &nameless),
        [format!(
            "trip-planner changed since you switched it on, so friends don't get it until you switch it on again. Cards from a friend with no name (device {s}\u{2026}) are no longer held back by it."
        )]
    );
    assert_eq!(
        switched_off_lines("trip-planner", &nameless),
        [format!(
            "trip-planner is off. Cards from a friend with no name (device {s}\u{2026}) are no longer held back by it."
        )]
    );
    let both = held(
        &[friend_grant(&d, None), friend_grant(&maya, None)],
        &[named(&maya, "Maya")],
    );
    assert_eq!(
        switched_off_lines("trip-planner", &both),
        [
            "trip-planner is off. These friends' cards are no longer held back by it:".to_owned(),
            "  Maya".to_owned(),
            format!("  A friend with no name (device {s}\u{2026})"),
        ]
    );
    // No friend held back: no line.
    assert_eq!(withdrawn_lines("trip-planner", &[]), Vec::<String>::new());
    assert_eq!(
        switched_off_lines("trip-planner", &[]),
        Vec::<String>::new()
    );
    assert_eq!(left_out_lines("trip-planner", &[]), Vec::<String>::new());
}

/// A name is text only: no line break, no control or invisible character
/// reaches the terminal or the log.
#[test]
fn a_name_cannot_forge_a_line() {
    let a = dev(1);
    let f = held(
        &[friend_grant(&a, None)],
        &[named(&a, "Maya\nTo let\u{1b}[2J\u{202e} x")],
    );
    for l in left_out_lines("trip-planner", &f)
        .into_iter()
        .chain(switched_off_lines("trip-planner", &f))
    {
        assert!(
            !l.chars().any(|c| c.is_control() || c == '\u{202e}'),
            "{l:?}"
        );
    }
}
