//! C44 (Sam's choice B): the line the terminal prints once when a share
//! starts on a personal-subscription login, in Dee's words.

use super::{
    Detection, SHARE_ON_SUBSCRIPTION, SubscriptionLogin, SubscriptionProvider, share_note,
};

fn login(provider: SubscriptionProvider) -> SubscriptionLogin {
    SubscriptionLogin {
        provider,
        runtime_provider: "openai".into(),
        evidence: "x".into(),
    }
}

#[test]
fn a_login_found_gives_dee_s_two_sentences_once() {
    let d = Detection {
        logins: vec![
            login(SubscriptionProvider::OpenaiCodex),
            login(SubscriptionProvider::AnthropicClaude),
        ],
        ..Detection::default()
    };
    assert_eq!(share_note(&d), Some(SHARE_ON_SUBSCRIPTION));
    assert_eq!(
        SHARE_ON_SUBSCRIPTION,
        "A personal subscription is meant for your own use. Sharing on one is your choice."
    );
    assert_eq!(SHARE_ON_SUBSCRIPTION.lines().count(), 1);
}

#[test]
fn nothing_found_or_not_checked_says_nothing() {
    assert_eq!(share_note(&Detection::default()), None);
    assert_eq!(
        share_note(&Detection::not_checked("a file could not be read")),
        None
    );
}

/// The connector prints it at the start, after the check's own lines.
#[test]
fn the_start_prints_it() {
    let src = include_str!("../../daemon/mod.rs");
    let at = src
        .find("subscription::log_lines(&d)")
        .expect("the start's lines");
    let note = src.find("subscription::share_note(&d)").expect("the note");
    assert!(note > at);
    assert_eq!(src.matches("subscription::share_note(").count(), 1);
}
