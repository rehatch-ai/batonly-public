use batonly_core::grant::Grant;
use batonly_core::types::{DeviceId, Timestamp};
use serde_json::Value;

use super::{grants_of, session_retry_wait_ms};

fn device(n: u8) -> DeviceId {
    DeviceId::from_verifying_key(&ed25519_dalek::SigningKey::from_bytes(&[n; 32]).verifying_key())
}

fn grant(requester: &DeviceId, issued_s: i64) -> Grant {
    let v: Value = serde_json::from_str(include_str!(
        "../../../../../docs/protocol/examples/grant.valid.json"
    ))
    .unwrap();
    let mut g = Grant::from_value(&v).unwrap();
    g.grant_id = crate::ids::new_id().parse().unwrap();
    g.requester = requester.clone();
    g.issued_at = Timestamp::from_unix_seconds(issued_s);
    g
}

/// The erase takes the friend's grants only, and after a re-pair only those
/// issued before the new pin: the new pairing's grants are never erased.
#[test]
fn only_the_friends_grants_and_not_a_later_pairings() {
    let (a, c) = (device(1), device(2));
    let old = grant(&a, 100);
    let new = grant(&a, 300);
    let other = grant(&c, 100);
    let all = vec![old.clone(), new.clone(), other];
    assert_eq!(
        grants_of(all.clone(), &a, None),
        [old.grant_id.clone(), new.grant_id]
    );
    assert_eq!(
        grants_of(all, &a, Some((Timestamp::from_unix_seconds(200), None))),
        [old.grant_id]
    );
}

/// After a re-pair, the unpaired pair's grant the unpairing row names is
/// erased though its revoke, after the re-pair, issued its last revision
/// later than the new pin (Randy, #1670); the new pairing's stays.
#[test]
fn the_old_pairs_grant_revoked_after_the_re_pair_is_erased() {
    let a = device(1);
    let old_revoked_late = grant(&a, 250);
    let new = grant(&a, 300);
    let all = vec![old_revoked_late.clone(), new];
    let old = old_revoked_late.grant_id.as_str();
    assert_eq!(
        grants_of(
            all.clone(),
            &a,
            Some((Timestamp::from_unix_seconds(200), Some(old)))
        ),
        [old_revoked_late.grant_id]
    );
    assert_eq!(
        grants_of(all, &a, Some((Timestamp::from_unix_seconds(200), None))),
        []
    );
}

/// A failed session erase waits a minute first, then doubles, capped at an
/// hour (the first wait used to be two minutes).
#[test]
fn a_failed_session_erase_backs_off_from_a_minute_to_an_hour() {
    assert_eq!(session_retry_wait_ms(1), 60_000);
    assert_eq!(session_retry_wait_ms(2), 120_000);
    assert_eq!(session_retry_wait_ms(3), 240_000);
    assert_eq!(session_retry_wait_ms(6), 1_920_000);
    assert_eq!(session_retry_wait_ms(7), 3_600_000);
    assert_eq!(session_retry_wait_ms(u32::MAX), 3_600_000);
}
