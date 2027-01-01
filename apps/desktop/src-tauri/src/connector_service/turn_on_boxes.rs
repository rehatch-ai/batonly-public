//! C44 (Dee, handover 6.12): turning sharing on asks one of two system
//! questions. Installing (nothing installed yet: a first share, or one
//! removed and set up again) asks "Keep sharing when the app is closed?",
//! unchanged. Starting an installed one that is switched off (turned off
//! by the owner, or installed from a terminal) asks "Turn sharing on?",
//! whose text is the same whether or not anybody is paired (item 2456).

use std::path::{Path, PathBuf};

use super::{
    BACK_ON_NOBODY_WORDS, BACK_ON_TITLE, BACK_ON_WORDS, KEEP_SHARING_TITLE, KEEP_SHARING_WORDS,
    ServiceSpec, anybody_paired, install_question, turn_on_question,
};

const UNIT: &str = "/Users/ada/Library/LaunchAgents/ai.batonly.connector.plist";

/// Pin a device in the connector's folder `dir`, as pairing does.
fn pin_a_device(dir: &Path) {
    use batonly_core::pairing::{PeerRecord, Role, SafetyCode};
    use batonly_core::types::Timestamp;
    use batonly_relay_client::device_dir::{DataDir, StoredPeer};
    let now = Timestamp::now();
    let other = batonly_core::crypto::DeviceIdentity::generate(now).unwrap();
    let enc_key = other.enc_keys.current_statement().clone();
    DataDir::new(dir)
        .save_peer(&StoredPeer {
            record: PeerRecord {
                device_id: enc_key.device_id.clone(),
                name: Some("Ada".into()),
                enc_key,
                relay: "ws://127.0.0.1:9/v1/ws".into(),
                versions: vec![1],
                features: Vec::new(),
                paired_at: now,
                safety_code: SafetyCode::from_hash(&[0; 64]),
                safety_code_verified: true,
                safety_code_version: 2,
                safety_code_verified_at: None,
                role: Role::Inviter,
                own_device: false,
                joined_by_link: false,
            },
            last_seq_sent: 0,
            last_seq_received: 0,
            seen: Vec::new(),
            peer_paired_at_ms: None,
        })
        .unwrap();
}

#[test]
fn turning_back_on_with_somebody_paired_says_the_new_words() {
    let dir = tempfile::tempdir().unwrap();
    pin_a_device(dir.path());
    assert!(anybody_paired(dir.path()));
    let q = turn_on_question(dir.path(), Path::new(UNIT), false, None);
    assert_eq!(
        (q.title, q.message.as_str(), q.yes),
        (BACK_ON_TITLE, BACK_ON_WORDS, "Turn on")
    );
    assert_eq!(q.title, "Turn sharing on?");
    assert_eq!(q.message, "People you invite can ask your agent for help.");
}

#[test]
fn turning_on_with_nobody_paired_does_not_say_again() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!anybody_paired(dir.path()));
    let q = turn_on_question(dir.path(), Path::new(UNIT), false, None);
    assert_eq!(
        (q.title, q.message.as_str(), q.yes),
        (BACK_ON_TITLE, BACK_ON_NOBODY_WORDS, "Turn on")
    );
    assert_eq!(BACK_ON_WORDS, BACK_ON_NOBODY_WORDS);
    assert_eq!(q.message, "People you invite can ask your agent for help.");
    // An empty `peers` folder is nobody too.
    std::fs::create_dir_all(dir.path().join("peers")).unwrap();
    assert!(!anybody_paired(dir.path()));
}

#[test]
fn a_peers_folder_that_cannot_be_read_counts_as_somebody() {
    let dir = tempfile::tempdir().unwrap();
    let peers = dir.path().join("peers");
    std::fs::create_dir_all(&peers).unwrap();
    std::fs::write(peers.join("not-a-pin.json"), "{").unwrap();
    assert!(anybody_paired(dir.path()));
}

/// A share removed ("Take sharing off this computer") uninstalls the task or
/// file, so setting it up again installs, and asks the first-share box
/// again (Dee accepted this).
#[test]
fn a_share_removed_and_set_up_again_is_asked_the_first_share_box() {
    let spec = ServiceSpec {
        exe: PathBuf::from("/apps/Batonly/batonly"),
        data_dir: PathBuf::from("/data"),
        env: Vec::new(),
    };
    let q = install_question(None, &spec, Path::new(UNIT), &[]);
    assert_eq!(
        (q.title, q.message.as_str(), q.yes),
        (KEEP_SHARING_TITLE, KEEP_SHARING_WORDS, "Turn on")
    );
    assert_eq!(q.title, "Keep sharing when the app is closed?");
}

/// A task or file installed from a terminal and switched off is started,
/// so it is asked "Turn sharing on?", though the first-share box was never
/// shown (Dee accepted this).
#[test]
fn a_share_installed_from_a_terminal_is_asked_the_turn_back_on_box() {
    let dir = tempfile::tempdir().unwrap();
    let q = turn_on_question(
        dir.path(),
        Path::new(UNIT),
        false,
        Some("Batonly Connector"),
    );
    assert_eq!(q.title, BACK_ON_TITLE);
    // Restarting keeps its own question.
    let r = turn_on_question(dir.path(), Path::new(UNIT), true, None);
    assert_eq!(r.title, "Restart sharing?");
}
