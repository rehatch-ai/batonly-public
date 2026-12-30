//! `batonly pair`: pair this device with another over the relay (#9).
//!
//! `pair show` creates a one-time link (what the app shows as a QR code) and
//! waits for the other device; `pair join` uses one. Both print the six-word
//! safety code and the relay host and ask whether the words match the other
//! screen. The device identity lives in `<data dir>/keys` (`0600` files) and
//! each pinned peer in `<data dir>/peers/<device id>.json`. After `pair
//! show` pairs, B is offered a first grant for the new peer
//! ([`crate::grant_offer`]).
//!
//! On A's computer, `pair remove` unpairs a device (it is told with
//! `pair.remove`), `pair verify` re-verifies a pair with a fresh safety
//! code (both users present), and `pair confirm` re-checks a device whose
//! key rotated by re-verifying with its new key
//! ([`batonly_client::requester`]'s unpairing, rotation and
//! re-verification). On B's computer, `pair verify` (with `--respond` to
//! answer the other device) and `pair confirm` run through the connector,
//! with the person at the terminal answering, and so does `pair remove`,
//! which revokes the device's grant before it tells it and forgets it
//! ([`crate::pair_b`]). Unpairing is not pausing: `batonly grant revoke`
//! stops sharing and keeps the pair.
//!
//! `pair own` marks a paired device as the user's own, which Mode 3 needs
//! on both devices (pairing.md § Own devices; mode3.md § 14). The device
//! is named by its device ID, never by its name. Setting the mark asks a
//! person at a terminal to type a code shown after what the mark allows;
//! nothing skips that. `pair own --clear` withdraws it and needs no
//! terminal. On B's computer (a connector set up) `pair own` is `batonly
//! connector own` ([`crate::pair_own`]).

use std::io::{self, BufRead, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use batonly_client::requester::{Requester, UnpairOutcome};
use batonly_connector::daemon::own_device::{self, ClearedBy};
use batonly_connector::daemon::pair_invite::{self, Invite, InviteError};
use batonly_core::crypto::DeviceIdentity;
use batonly_core::pairing::{Confirmation, PairingPayload, PeerRecord};
use batonly_core::types::{DeviceId, Timestamp};
use batonly_relay_client::client::{self, Client};
use batonly_relay_client::device_dir::DataDir;
use batonly_relay_client::pairing::{self, Decision, Device, Paired, PairingUi};
use clap::{Args, Subcommand};

use crate::commands::{clean, clean_line, clean_name, error_text, print_json};
use crate::exit;
use crate::grant_offer::GrantOffer;

/// The hosted relay.
pub const DEFAULT_RELAY: &str = batonly_client::pairing::DEFAULT_RELAY;

#[derive(Debug, Args)]
pub struct PairArgs {
    /// Where this device's keys and paired peers are kept
    /// [default: `$BATONLY_DATA_DIR`, else the connector's folder if one is set up
    /// here, else ~/.config/batonly]
    #[arg(long, value_name = "DIR")]
    pub data_dir: Option<PathBuf>,

    #[command(subcommand)]
    pub command: PairCommand,
}

// `Show` carries the grant options (`IssueOpts`); parsed once per run.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
pub enum PairCommand {
    /// Create a one-time pairing link and wait for the other device to use it.
    Show {
        /// The relay to pair on (both devices use it from then on).
        #[arg(long, env = "BATONLY_RELAY", default_value = DEFAULT_RELAY)]
        relay: String,
        /// The name the other device sees for this one.
        #[arg(long)]
        name: Option<String>,
        /// After pairing, issue the other device the grant shown, without
        /// asking (needs connector.toml). Without `--grant` or `--no-grant`
        /// you are asked at a terminal, and nothing is granted otherwise.
        #[arg(long, conflicts_with = "no_grant")]
        grant: bool,
        /// After pairing, do not offer a grant (`batonly grant issue` later).
        #[arg(long)]
        no_grant: bool,
        #[command(flatten, next_help_heading = "The grant offered after pairing")]
        grant_opts: crate::connector::IssueOpts,
    },
    /// Pair using a link from the other device. `-` reads it from standard
    /// input, which keeps the link's secret out of the process list.
    Join {
        /// The `https://batonly.ai/pair#…` or `batonly://pair#…` link, or `-`.
        link: String,
        /// The name the other device sees for this one.
        #[arg(long)]
        name: Option<String>,
    },
    /// List paired devices.
    List,
    /// Re-verify a paired device: compare a fresh six-word safety code with
    /// the other person, both of you present or on a call. The other device
    /// asks its user first. `--respond` answers the other device's request
    /// instead (a device never answers one on its own).
    Verify {
        /// The device ID (from `batonly pair list`), a prefix of it, or its name.
        #[arg(allow_hyphen_values = true)]
        peer: String,
        /// Answer this device's pending re-verification request.
        #[arg(long)]
        respond: bool,
        /// With `--respond`: how long to wait for the request, seconds.
        #[arg(long, value_name = "SECS", default_value_t = 60)]
        wait: u64,
    },
    /// Re-check a paired device whose safety code changed (it rotated its
    /// device key): this re-verifies with its new key, comparing fresh
    /// safety words with the other person.
    Confirm {
        /// The new device ID (from `batonly pair list`), a prefix of it, or its name.
        // Device IDs are base64url and can start with '-'.
        #[arg(allow_hyphen_values = true)]
        peer: String,
        /// How long to wait for the running connector, seconds.
        #[arg(long, value_name = "SECS", default_value_t = crate::connector::WAIT_SECS)]
        wait: u64,
    },
    /// Mark a paired device as your own. Mode 3 runs only between your own
    /// devices, and needs this mark on both of them, each set by you at
    /// that device. Asks you, at a terminal, to type a code it shows
    /// (nothing skips it). Only for a device you own and control, never
    /// someone else's. On a computer with a connector set up, this runs
    /// `batonly connector own` (with its default wait): there the device
    /// is named by its ID, the start of it or its exact name, and the
    /// question is answered with y/N after what was typed ahead is
    /// discarded (with a code it shows where that can't be done, as on
    /// Windows).
    Own {
        /// The device ID (from `batonly pair list`) or the start of it (at
        /// least 4 characters). Not its name: that is the other device's
        /// own text (on a computer with a connector, its exact name works
        /// too).
        #[arg(allow_hyphen_values = true)]
        peer: String,
        /// Withdraw the mark instead. Needs no confirmation, and stops
        /// Mode 3 tasks between the two devices at once.
        #[arg(long)]
        clear: bool,
    },
    /// List when this computer's own-device marks were set and cleared,
    /// and why, oldest first: for paired devices and for ones no longer
    /// paired (the newest 100 entries of those). Read-only.
    #[command(name = "own-history")]
    OwnHistory {
        /// Only this device ID, or the devices whose IDs start with it.
        #[arg(allow_hyphen_values = true)]
        peer: Option<String>,
    },
    /// On the computer that shares: give a person a name, so Batonly shows
    /// it in place of their device ID. A name can't be changed once it's
    /// saved. At most 30 characters.
    Name {
        /// The device ID (from `batonly pair list`) or its start.
        #[arg(allow_hyphen_values = true)]
        peer: String,
        /// The name, in quotes.
        name: String,
        /// How long to wait for the running connector, seconds.
        #[arg(long, value_name = "SECS", default_value_t = crate::connector::WAIT_SECS)]
        wait: u64,
    },
    /// Unpair a device: it is told (now, or the next time this computer
    /// reaches the relay) and forgotten here, and to work with it again you
    /// pair again. On A's computer your open tasks to it end and its grant
    /// and agents are forgotten. On B's computer (the connector must be
    /// running) its grant is revoked first and its tasks end, after you
    /// confirm. To stop sharing for now and stay paired, use `batonly grant
    /// revoke` instead. For a device whose safety code changed and doesn't
    /// match, this forgets the new key.
    Remove {
        /// The device ID (from `batonly pair list`), a prefix of it, or its name.
        #[arg(allow_hyphen_values = true)]
        peer: String,
        /// On B's computer: unpair without asking first.
        #[arg(long, short = 'y')]
        yes: bool,
        /// On B's computer: how long to wait for the running connector,
        /// seconds.
        #[arg(long, value_name = "SECS", default_value_t = crate::connector::WAIT_SECS)]
        wait: u64,
    },
}

/// What `peers/<device id>.json` holds (shared with the connector).
pub use batonly_relay_client::device_dir::StoredPeer;

/// Why a command that asks *Match* / *Doesn't match* (or whether the other
/// person is there) refuses to run without a person at a terminal.
pub(crate) const NEEDS_PERSON: &str = "comparing safety words needs a person at a terminal: run this in a terminal, with standard input and standard error not redirected";

/// The gate for every safety-word prompt: standard input and standard
/// error must both be terminals. A pipe could answer *Match* with nobody
/// comparing the words, so anything that can run commands as the user
/// could confirm a pair. There is no way around it (no option, no
/// environment variable).
fn person_gate(stdin_is_tty: bool, stderr_is_tty: bool) -> Result<(), &'static str> {
    if stdin_is_tty && stderr_is_tty {
        Ok(())
    } else {
        Err(NEEDS_PERSON)
    }
}

/// [`person_gate`] for this process: the one terminal check,
/// [`crate::own_confirm::person_at_terminal`].
fn person_at_terminal() -> Result<(), &'static str> {
    let ok = crate::own_confirm::person_at_terminal();
    person_gate(ok, ok)
}

/// The requester's (A's) default data directory. The connector's is
/// [`crate::data_dir::provider_dir`]; commands both use,
/// [`crate::data_dir::shared_dir`].
pub(crate) fn default_data_dir() -> PathBuf {
    DataDir::default_root()
}

#[allow(clippy::too_many_lines)]
pub fn run(args: PairArgs, json: bool) -> u8 {
    // A computer with a connector pairs in the connector's folder (#396).
    let Ok(dir) = crate::data_dir::shared_dir(args.data_dir).map_err(|e| fail(&e)) else {
        return exit::USAGE;
    };
    match args.command {
        PairCommand::List => list(&dir, json),
        PairCommand::Verify {
            peer,
            respond,
            wait,
        } => {
            if crate::data_dir::is_b_computer(&dir) {
                let mode = if respond {
                    crate::pair_b::Mode::Respond
                } else {
                    crate::pair_b::Mode::Start
                };
                return crate::pair_b::verify(&dir, &peer, mode, wait, json);
            }
            let id = match DataDir::new(&dir).find_peer(&peer) {
                Ok(p) => p.record.device_id,
                Err(e) => return fail(&e.to_string()),
            };
            if let Err(e) = person_at_terminal() {
                return fail(e);
            }
            with_runtime(|| verify_a(&dir, id, respond, wait, json))
        }
        PairCommand::Confirm { peer, wait } => match a_side_rotation(&dir, &peer) {
            Ok(Some(id)) => {
                if let Err(e) = person_at_terminal() {
                    return fail(e);
                }
                with_runtime(|| confirm_a(&dir, id, json))
            }
            Ok(None) => {
                crate::pair_b::verify(&dir, &peer, crate::pair_b::Mode::Confirm, wait, json)
            }
            Err(e) => fail(&e),
        },
        PairCommand::Name { peer, name, wait } => {
            // The owner's names for people are kept by the connector (C49):
            // only where one is set up.
            if json {
                return fail("`batonly pair name` has no --json output; run it without --json");
            }
            if !crate::data_dir::is_b_computer(&dir) {
                eprintln!("{}", crate::pair_name::NOBODY);
                return exit::NOT_DONE;
            }
            crate::pair_name::run(&dir, &peer, &name, std::time::Duration::from_secs(wait))
        }
        PairCommand::Remove { peer, yes, wait } => {
            if crate::data_dir::is_b_computer(&dir) {
                return crate::pair_b::remove(&dir, &peer, yes, wait, json);
            }
            with_runtime(|| remove(&dir, &peer, json))
        }
        PairCommand::Own { peer, clear } => {
            // B's computer: the connector's own command, as `batonly
            // connector own` runs it.
            if crate::data_dir::is_b_computer(&dir) {
                return crate::pair_own::run(&dir, &peer, clear, crate::connector::WAIT_SECS, json);
            }
            own(&dir, &peer, clear, json)
        }
        PairCommand::OwnHistory { peer } => own_history(&dir, peer.as_deref(), json),
        PairCommand::Show {
            relay,
            name,
            grant,
            no_grant,
            grant_opts,
        } => {
            let offer = if no_grant {
                GrantOffer::Skip
            } else if grant {
                GrantOffer::Issue
            } else {
                GrantOffer::Ask
            };
            // Check the grant before pairing, so a typo does not cost a pairing.
            if let Err(e) = crate::grant_offer::precheck(&dir, offer, &grant_opts) {
                return fail(&e);
            }
            // A record that can't be read may name the relay this device uses.
            if let Some(why) = batonly_client::pairing::unreadable_record(&DataDir::new(&dir)) {
                return fail(&why);
            }
            if let Err(e) = person_at_terminal() {
                return fail(e);
            }
            let mut peer = None;
            let code = with_runtime(|| show(&dir, &relay, name, json, &mut peer));
            match peer {
                Some(peer) if code == exit::DONE => {
                    crate::grant_offer::offer(&dir, &peer, offer, &grant_opts, json)
                }
                _ => code,
            }
        }
        PairCommand::Join { link, name } => {
            // The link from standard input is typed or pasted by a person.
            if link == "-"
                && let Err(e) = person_at_terminal()
            {
                return fail(e);
            }
            let link = if link == "-" {
                let mut s = String::new();
                if io::stdin().lock().read_line(&mut s).is_err() {
                    return fail("could not read the link from standard input");
                }
                s
            } else {
                link
            };
            with_runtime(|| join(&dir, &link, name, json))
        }
    }
}

fn fail(msg: &str) -> u8 {
    eprintln!("error: {}", clean_line(msg));
    exit::USAGE
}

fn with_runtime<F, Fut>(f: F) -> u8
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = u8>,
{
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => {
            let code = rt.block_on(f());
            // A prompt may still be blocked reading stdin (the peer declined
            // or time ran out while it was open). Don't wait for it.
            rt.shutdown_background();
            code
        }
        Err(e) => fail(&format!("could not start: {e}")),
    }
}

/// Keeping the retired encryption keys A's side holds for peers that have
/// not used the new key yet, and on B's computer those B's connector holds
/// while a paired device's pinned key can't be used
/// (`batonly_connector::daemon::key_hold`), so this never prunes what the
/// connector keeps. On A's side, a rotation of the encryption key here
/// reaches the paired peers through the requester, which compares the
/// current key with what each peer was sent (`Requester::maintain_keys`).
pub(crate) fn identity(dir: &Path) -> Result<DeviceIdentity, String> {
    let now = Timestamp::now();
    let b_side = batonly_connector::daemon::key_hold::retired_keys_kept_in(dir, now);
    let (id, done) = batonly_client::requester::load_identity_keeping(dir, now, b_side)
        .map_err(|e| e.to_string())?;
    if done.clock_behind {
        eprintln!("warning: this computer's clock is behind the newest key; check the time");
    }
    Ok(id)
}

/// Asks in the terminal, and saves the peer when pairing completes.
struct TerminalUi<'a> {
    dir: &'a Path,
    saved: Mutex<Option<PathBuf>>,
}

fn show_code(c: &Confirmation) {
    let name = c
        .name
        .as_deref()
        .map_or_else(|| "(no name)".to_owned(), clean_name);
    eprintln!();
    eprintln!("Pairing with: {name}");
    eprintln!("Device ID:    {}", c.peer);
    eprintln!("Relay:        {}", clean(&c.relay_host));
    eprintln!("{}{}", check_words::WORDS, c.safety_code);
}

impl PairingUi for TerminalUi<'_> {
    fn confirm(&self, c: Confirmation) -> impl Future<Output = Decision> + Send {
        show_code(&c);
        async move {
            if person_at_terminal().is_err() {
                return Decision::Cancel;
            }
            let answer = tokio::task::spawn_blocking(|| {
                eprint!("{} [y/N] ", check_words::SAME);
                let _ = io::stderr().flush();
                let mut line = String::new();
                match io::stdin().lock().read_line(&mut line) {
                    Ok(0) | Err(_) => None,
                    Ok(_) => Some(line),
                }
            })
            .await
            .ok()
            .flatten();
            match answer.as_deref().map(str::trim) {
                Some("y" | "Y" | "yes" | "Yes") => Decision::Match,
                Some(_) => Decision::NoMatch,
                None => Decision::Cancel,
            }
        }
    }

    async fn cancelled(&self) {
        if tokio::signal::ctrl_c().await.is_err() {
            // No signal handling here: never cancel.
            std::future::pending::<()>().await;
        }
        eprintln!();
        eprintln!("Cancelling...");
    }

    fn already_paired(&self, peer: &batonly_core::types::DeviceId) -> bool {
        pair_invite::already_paired(self.dir, peer)
    }

    fn use_link(&self, token: &str, expires_at: Timestamp) -> Result<(), String> {
        let dd = DataDir::new(self.dir);
        let before = dd.damaged_files().len();
        let r = dd
            .use_link(token, expires_at, Timestamp::now())
            .map_err(|e| e.to_string());
        if dd.damaged_files().len() > before {
            eprintln!(
                "warning: the list of pairing links used on this device was damaged; it was set aside and started again"
            );
        }
        r
    }

    fn connecting(&self, peer: &DeviceId) {
        eprintln!();
        eprintln!("A device is connecting ({peer})...");
    }

    fn persist(&self, paired: &Paired) -> Result<(), String> {
        let path = pair_invite::save_peer(self.dir, paired)?;
        *self.saved.lock().map_err(|_| "lock poisoned")? = Some(path);
        Ok(())
    }
}

fn finish(
    result: Result<Paired, pairing::PairError>,
    ui: &TerminalUi<'_>,
    json: bool,
    peer: &mut Option<PeerRecord>,
) -> u8 {
    match result {
        Ok(p) => {
            *peer = Some(p.record.clone());
            if json {
                print_json(&p.record);
            } else {
                let name = p
                    .record
                    .name
                    .as_deref()
                    .map_or_else(String::new, clean_name);
                println!("Paired with {name} ({}).", p.record.device_id);
                if let Some(path) = ui.saved.lock().ok().and_then(|g| g.clone()) {
                    println!("Saved to {}", path.display());
                }
            }
            exit::DONE
        }
        Err(e) => {
            eprintln!("Not paired: {}", error_text(&e));
            exit::NOT_DONE
        }
    }
}

async fn connect(url: &str, id: &DeviceIdentity) -> Result<Client, String> {
    Client::connect(url, id.device.signing_key(), &client::Options::default())
        .await
        .map(|(c, _)| c)
        .map_err(|e| connect_failed(url, &e))
}

fn connect_failed(url: &str, e: &client::ClientError) -> String {
    format!("could not connect to {}: {e}", clean(url))
}

async fn show(
    dir: &Path,
    relay: &str,
    name: Option<String>,
    json: bool,
    peer: &mut Option<PeerRecord>,
) -> u8 {
    if let Err(e) = batonly_core::pairing::check_relay_url(relay) {
        return fail(e);
    }
    // Keeps this device's connector off the relay while pairing runs. Taken
    // before the identity is loaded: a device key rotation of this computer
    // promotes only under this lock, and refuses pairing once it was sent.
    let _pairing = match pair_invite::take_lock(&DataDir::new(dir)) {
        Ok(g) => g,
        Err(e) => return fail(&e),
    };
    if let Some((_, why)) = batonly_client::pairing::rotation_blocks_pairing(&DataDir::new(dir)) {
        return fail(&why);
    }
    let id = match identity(dir) {
        Ok(id) => id,
        Err(e) => return fail(&e),
    };
    let opts = pairing::Options::default();
    let invite = match Invite::open(relay, &id, name.as_deref(), &opts).await {
        Ok(i) => i,
        Err(InviteError::Connect(e)) => return fail(&connect_failed(relay, &e)),
        Err(InviteError::Open(e)) => return fail(&e.to_string()),
    };
    if json {
        print_json(&serde_json::json!({
            "link": invite.link().as_str(),
            "app_link": invite.app_link().as_str(),
            "expires_at": invite.expires_at(),
        }));
    } else {
        eprintln!("Open this link on the other device (it works once, for 15 minutes):");
        println!("{}", invite.link().as_str());
        // Only to a person at a terminal: stderr often goes to logs, and
        // this is the same secret again.
        if io::stderr().is_terminal() {
            eprintln!(
                "With the Batonly app on the other device, this opens it there: {}",
                invite.app_link().as_str()
            );
        }
        eprintln!("Waiting for the other device...");
    }
    let _ = io::stdout().flush();
    let ui = TerminalUi {
        dir,
        saved: Mutex::new(None),
    };
    let result = invite.run(&id, name.as_deref(), &ui, &opts).await;
    finish(result, &ui, json, peer)
}

/// AC-07: what a link's relay allows before anything is contacted. A device
/// uses one relay, so a link naming another is refused. A relay other than
/// the usual one is named, and the person says yes (at a terminal; with
/// none, it is refused) before this computer connects there.
fn relay_gate(
    link: &str,
    dir: &Path,
    default_relay: &str,
    at_terminal: bool,
    ask: impl FnOnce(&str) -> bool,
) -> Result<(), String> {
    // A record that can't be read may name the relay this device uses; read
    // again here, under the pairing lock.
    if let Some(why) = batonly_client::pairing::unreadable_record(&DataDir::new(dir)) {
        return Err(why);
    }
    let Some(l) = batonly_client::pairing::link_relay(link, dir, default_relay) else {
        return Err("that isn't a usable pairing link".into());
    };
    if l.refused {
        let mine = batonly_client::pairing::relay_host_in_use(dir)
            .unwrap_or_else(|| "another relay".into());
        return Err(format!(
            "this link uses the relay {}, but this computer already uses {mine}. A device can use only one relay for now.",
            l.host
        ));
    }
    if !l.usual {
        if !at_terminal {
            return Err(format!(
                "this link uses the relay {}, not Batonly's usual one, and connecting there needs a person at a terminal to agree",
                l.host
            ));
        }
        if !ask(&l.host) {
            return Err("not paired; nothing changed".into());
        }
    }
    Ok(())
}

/// The words that ask about an unusual relay, and the code to type back
/// when what was typed ahead could not be discarded (a pasted "y" must not
/// answer it); `None` code means a plain y/N.
fn relay_question(host: &str, code: Option<&str>) -> String {
    let what = format!(
        "This link uses the relay {}, not Batonly's usual one. Connecting there tells it this computer's address. Only continue if the other device's owner told you to use it.",
        clean(host)
    );
    match code {
        None => format!("{what}\nConnect to it? [y/N] "),
        Some(c) => format!("{what}\nType {c} to connect to it, anything else to cancel: "),
    }
}

/// The question for a relay that is not the usual one; true on a yes.
fn ask_about_relay(host: &str) -> bool {
    use crate::own_confirm::{discard_typed_ahead, fresh_code, own_confirmed, read_answer};
    let code = (!discard_typed_ahead()).then(fresh_code);
    eprint!("{}", relay_question(host, code.as_deref()));
    read_answer().is_some_and(|a| own_confirmed(&a, code.as_deref()))
}

async fn join(dir: &Path, link: &str, name: Option<String>, json: bool) -> u8 {
    let payload = match PairingPayload::parse_link(link) {
        Ok(p) => p,
        Err(e) => return fail(&e.to_string()),
    };
    if let Err(e) = payload.check_fresh(Timestamp::now()) {
        return fail(&e.to_string());
    }
    // A record that can't be read may name the relay this device uses.
    if let Some(why) = batonly_client::pairing::unreadable_record(&DataDir::new(dir)) {
        return fail(&why);
    }
    if let Err(e) = person_at_terminal() {
        return fail(e);
    }
    // Keeps this device's connector off the relay while pairing runs; taken
    // before the identity is loaded (see `show`).
    let _pairing = match DataDir::new(dir).pairing_guard() {
        Ok(g) => g,
        // Taken: by another session, or by the key change.
        Err(_) if DataDir::new(dir).pairing_in_progress() => {
            return fail(pair_invite::PAIRING_LOCK_TAKEN);
        }
        Err(e) => return fail(&e.to_string()),
    };
    // AC-07: under the lock, so the answer is about the state pairing uses.
    if let Err(e) = relay_gate(
        link,
        dir,
        &batonly_client::pairing::default_relay(),
        crate::own_confirm::person_at_terminal(),
        ask_about_relay,
    ) {
        return fail(&e);
    }
    if let Some((_, why)) = batonly_client::pairing::rotation_blocks_pairing(&DataDir::new(dir)) {
        return fail(&why);
    }
    let id = match identity(dir) {
        Ok(id) => id,
        Err(e) => return fail(&e),
    };
    let mut c = match connect(&payload.relay, &id).await {
        Ok(c) => c,
        Err(e) => return fail(&e),
    };
    let device = Device {
        identity: &id,
        name: name.as_deref(),
        features: &[],
    };
    let ui = TerminalUi {
        dir,
        saved: Mutex::new(None),
    };
    eprintln!("Sent the pairing request. Compare the words with the other screen.");
    let result = pairing::join(payload, &mut c, device, &ui, &pairing::Options::default()).await;
    c.close().await;
    finish(result, &ui, json, &mut None)
}

/// How long `pair remove` and `pair confirm` try to reach the relay.
const RELAY_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// A's store in `dir`, if it opens. One refused for another schema version
/// or damage is warned about, with what to do, not silently skipped (#278).
fn a_store(dir: &Path) -> Option<batonly_client::store::Store> {
    match batonly_client::requester::open_store(dir) {
        Ok(s) => Some(s),
        Err(e) => {
            if matches!(
                e,
                batonly_client::requester::RequesterError::Store(
                    batonly_client::store::StoreError::Refused { .. }
                )
            ) {
                eprintln!("warning: {}", error_text(&e));
            }
            None
        }
    }
}

/// The device `query` names, if A's store has a rotation of it waiting for
/// the re-check (then `pair confirm` is A's, not the connector's). With
/// rotations pending on A, a query that names no device, or several, is
/// reported here rather than handed to the connector.
fn a_side_rotation(dir: &Path, query: &str) -> Result<Option<DeviceId>, String> {
    if !batonly_client::requester::store_path(dir).exists() {
        return Ok(None);
    }
    let Some(store) = a_store(dir) else {
        return Ok(None);
    };
    let pending = batonly_client::requester::pending_rotations(&store).unwrap_or_default();
    if pending.is_empty() {
        return Ok(None);
    }
    let id = DataDir::new(dir)
        .find_peer(query)
        .map_err(|e| e.to_string())?
        .record
        .device_id;
    Ok(pending.iter().any(|r| r.new == id).then_some(id))
}

/// Push what is queued and make the relay allowlist changes, if the relay
/// answers within [`RELAY_WAIT`]. Returns why not, if it didn't.
async fn reach_relay(req: &mut Requester, relay: &str, drain: bool) -> Option<String> {
    let mut c = match tokio::time::timeout(RELAY_WAIT, req.connect(relay)).await {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => return Some(e.to_string()),
        Err(_) => return Some("no answer".into()),
    };
    let r = if drain {
        // What the device sends now (a re-issued grant, its cards).
        tokio::time::timeout(
            RELAY_WAIT,
            req.sync(&mut c, std::time::Duration::from_secs(2), |_| false, |_| {}),
        )
        .await
    } else {
        tokio::time::timeout(RELAY_WAIT, req.flush(&mut c))
            .await
            .map(|r| r.map(|_| ()))
    };
    // Mode 2 keys of the tasks that just ended, the connection kept alive.
    if let Err(e) = req.service_credentials_over(&mut c).await {
        eprintln!("warning: {}", error_text(&e));
    }
    let _ = tokio::time::timeout(RELAY_WAIT, req.flush(&mut c)).await;
    c.close().await;
    match r {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e.to_string()),
        Err(_) => Some("no answer".into()),
    }
}

/// `pair remove` on A's side (module docs; B's is [`crate::pair_b::remove`]).
async fn remove(dir: &Path, query: &str, json: bool) -> u8 {
    let dd = DataDir::new(dir);
    let (id, name) = match dd.find_peer(query) {
        Ok(p) => (p.record.device_id, p.record.name),
        // A device that unpaired this one: clears the note.
        Err(e) => match query.trim().parse::<DeviceId>() {
            Ok(id) => (id, None),
            Err(_) => return fail(&e.to_string()),
        },
    };
    let mut req = match crate::task::open_requester(dir) {
        Ok(r) => r,
        Err(e) => return fail(&e),
    };
    let relay = req.relay_for(&id).ok();
    let shown = name.as_deref().map_or_else(|| id.to_string(), clean_name);
    let outcome = match req.unpair(&id) {
        Ok(o) => o,
        Err(e) => return fail(&e.to_string()),
    };
    let not_told = match (outcome, relay) {
        (UnpairOutcome::Unpaired, Some(relay)) => reach_relay(&mut req, &relay, false).await,
        _ => None,
    };
    // The relay refused the `pair.remove` (#276).
    let refused = batonly_client::requester::unconfirmed_unpairings(req.store())
        .unwrap_or_default()
        .into_iter()
        .find(|n| n.peer == id);
    if json {
        print_json(&serde_json::json!({
            "peer": id,
            "outcome": match outcome {
                UnpairOutcome::Unpaired => "unpaired",
                UnpairOutcome::Declined => "declined",
                UnpairOutcome::AlreadyUnpaired => "not_paired",
            },
            "told": outcome == UnpairOutcome::Unpaired && not_told.is_none() && refused.is_none(),
            "refused": refused.is_some(),
        }));
        return exit::DONE;
    }
    match outcome {
        UnpairOutcome::Unpaired => {
            println!("Unpaired {shown}. Your open tasks to it were ended.");
            // The refusal can also come from the second push in
            // `reach_relay`, after the first one timed out.
            match (&refused, not_told) {
                (Some(n), _) => println!(
                    "Note: {} `batonly pair list` keeps this note until `batonly pair remove {id}`.",
                    n.message_with(clean_name)
                ),
                (None, None) => {
                    println!("It was told, and it is off this device's relay allowlist.");
                }
                (None, Some(why)) => println!(
                    "It isn't told yet (the relay: {}); the next `batonly task` run or the app tells it.",
                    error_text(&why)
                ),
            }
        }
        UnpairOutcome::Declined => {
            println!("Forgot the new key of {shown}. To work with it again, pair again.");
        }
        UnpairOutcome::AlreadyUnpaired => println!("{shown} is not paired."),
    }
    exit::DONE
}

/// Why `pair own` refuses to set the mark without a person at a terminal.
/// There is no way around it: no option, environment variable or setting.
const OWN_NEEDS_PERSON: &str = "marking a device as your own needs a person at a terminal: run this in a terminal, with standard input and standard error not redirected (nothing skips the confirmation; `--clear` needs none)";

/// What the confirmation of `pair own` says before the mark is set
/// (mode3.md § 14.3): whose device, what it allows, why it matters, that
/// both devices need it, and how to undo it.
const OWN_FACTS: [&str; 5] = [
    "Only mark a device that is yours: one you own and control. Never mark a device that belongs to someone else, whoever asks and whatever the reason.",
    "It allows Mode 3 between the two devices, once both have marked each other. The other device's agent then gets a sandbox on this computer: it runs its tools there and uses this computer's processor, memory, disk and the network destinations you approve. The other way round, this computer's agent runs its tools in a sandbox on the other device, and the skill files approved for that agent are copied there.",
    "Between your own devices Batonly leaves out protections it would need against another person's device.",
    "Both devices need the mark, and each asks for its own confirmation. The other device having marked this one changes nothing here.",
    "You can withdraw it at any time, on either device, which stops running Mode 3 tasks between the two at once. If a marked device is lost, stolen, sold or given away, withdraw the mark or unpair it on the other one.",
];

/// The six-word check at the terminal, on both sides (`pair verify`,
/// `pair confirm`; also `pair_b.rs` on the sharing computer) and at first
/// joining: Dee's words (15 Dec 2026, C79), one set for both sides. It is
/// "six words" and "check" throughout, with no version label.
/// `{name}`: the other device's name; `{id}`: its device ID.
pub(crate) mod check_words {
    /// The side that starts.
    pub(crate) const ASKING: &str = "Asking {name} to check six words with you. Their device asks them first. Keep this window open.";
    /// Both sides started at once.
    pub(crate) const BOTH_STARTED: &str = "{name} started a check too. Answering theirs.";
    /// The side that is asked, first line.
    pub(crate) const ASKS: &str = "{name} asks to check six words with you.";
    /// The first question (`[y/N]` follows).
    pub(crate) const WITH_YOU: &str =
        "Is the person using {name} with you now, or on a call with you?";
    /// The heading above the words.
    pub(crate) const HEADING: &str = "Checking {name}";
    /// The device's ID, under the heading.
    pub(crate) const DEVICE_ID: &str = "Device ID: {id}";
    /// The words' label (here and at first joining).
    pub(crate) const WORDS: &str = "Six words: ";
    /// The match question (here and at first joining; `[y/N]` follows).
    pub(crate) const SAME: &str = "Are these six words the same on both screens?";
    /// A device marked as your own, before each answer.
    pub(crate) const OWN_MARKED: &str = "{name} is marked as your own device. If you say the words are different, the mark is taken off and running tools between the two stops. You can mark it again after a check that passes.";
    /// The mark was taken off by "no" (the owner's computer).
    pub(crate) const MARK_TAKEN_OFF: &str = "{name} is no longer marked as your own device, because the six words were different. Running tools between the two has stopped. After a check that passes you can mark it again: `batonly pair own {id}`";
    /// After "no" on the sharing computer, in place of the old last line.
    pub(crate) const REMOVE_INSTEAD: &str = "To remove {name} instead: `batonly pair remove {id}`";

    /// `text` with `{id}` and then `{name}` filled in: a name that holds
    /// "{id}" stays as it is, never becomes an ID.
    pub(crate) fn fill(text: &str, name: &str, id: &str) -> String {
        text.replace("{id}", id).replace("{name}", name)
    }
}

/// The paired device `query` names for `pair own`: its full device ID, or
/// a prefix of it (at least 4 characters) that only one paired device
/// has. Never its name: a name is the other device's own text, and two
/// devices can carry the same one.
fn own_target(dir: &Path, query: &str) -> Result<PeerRecord, String> {
    let (peers, warnings) = DataDir::new(dir).load_peers();
    let q = query.trim();
    let matches: Vec<&StoredPeer> = peers
        .iter()
        .filter(|p| {
            let id = p.record.device_id.as_str();
            id == q || (q.len() >= 4 && id.starts_with(q))
        })
        .collect();
    match matches.as_slice() {
        [one] => Ok(one.record.clone()),
        [] => {
            let mut why = format!(
                "no paired device has the device ID {}; name it by its device ID (or the start of it) from `batonly pair list`, not by its name",
                batonly_core::log::untrusted(q)
            );
            if !warnings.is_empty() {
                why.push_str("; these peer files could not be read, and it may be one of them: ");
                why.push_str(&warnings.join("; "));
            }
            Err(why)
        }
        _ => Err(format!(
            "{} is the start of more than one paired device's ID; use more of it",
            batonly_core::log::untrusted(q)
        )),
    }
}

/// `pair own` on A's computer: mark a paired device as the user's own, or
/// withdraw the mark (`clear`). On B's computer [`run`] hands it to
/// [`crate::pair_own::run`].
fn own(dir: &Path, query: &str, clear: bool, json: bool) -> u8 {
    let record = match own_target(dir, query) {
        Ok(record) => record,
        Err(e) => return fail(&e),
    };
    if clear {
        return with_runtime(|| own_clear(dir, record, json));
    }
    // A person, before anything is opened or asked.
    if !crate::own_confirm::person_at_terminal() {
        return fail(OWN_NEEDS_PERSON);
    }
    own_mark(dir, &record, json)
}

/// The name `pair own` shows for a device: as its pair record has it,
/// escaped (it is the other device's text).
fn own_name(r: &PeerRecord) -> String {
    r.name
        .as_deref()
        .map_or_else(|| "(no name)".to_owned(), batonly_core::log::untrusted)
}

/// `pair own <peer>`: say what the mark allows, ask, and set it.
fn own_mark(dir: &Path, record: &PeerRecord, json: bool) -> u8 {
    use crate::own_confirm;
    use batonly_client::requester::OwnDeviceStanding;
    let id = &record.device_id;
    let mut req = match crate::task::open_requester(dir) {
        Ok(r) => r,
        Err(e) => return fail(&e),
    };
    // Not offered for a pair that can't be marked: the reason, no question.
    let standing = req.own_device_standing(id);
    if standing == OwnDeviceStanding::Held {
        if json {
            print_json(&serde_json::json!({"peer": id, "own_device": true, "changed": false}));
        } else {
            println!("{} is already marked as your own device.", own_name(record));
        }
        return exit::DONE;
    }
    if let Err(e) = req.can_mark_own_device(id) {
        return fail(&e.to_string());
    }
    eprintln!();
    eprintln!("Mark this device as your own?");
    eprintln!("  Name:         {}", own_name(record));
    eprintln!("  Device ID:    {id}");
    eprintln!(
        "  Safety words: {} (last compared {})",
        record.safety_code,
        record.verified_at()
    );
    eprintln!();
    for (i, fact) in OWN_FACTS.iter().enumerate() {
        eprintln!("{}. {fact}", i + 1);
    }
    eprintln!("   To withdraw it: `batonly pair own {id} --clear`");
    eprintln!();
    // A code shown only now: nothing typed before this point, and no
    // stray "y", confirms.
    let code = own_confirm::fresh_code();
    eprint!(
        "Is this device yours, and do you want to mark it as your own? Type {code} to confirm, anything else to cancel: "
    );
    let confirmed = own_confirm::read_answer()
        .is_some_and(|line| own_confirm::own_confirmed(&line, Some(&code)));
    if !confirmed {
        eprintln!("{}", own_confirm::NOT_MARKED);
        return exit::USAGE;
    }
    if let Err(e) = req.mark_own_device(id) {
        return fail(&e.to_string());
    }
    if json {
        print_json(&serde_json::json!({"peer": id, "own_device": true, "changed": true}));
    } else {
        println!(
            "Marked {} as your own device. Mode 3 also needs the mark on that device: run `batonly pair own {}` there.",
            own_name(record),
            req.device_id()
        );
    }
    exit::DONE
}

/// `pair own <peer> --clear`: withdraw the mark, and tell the device to
/// stop the Mode 3 tasks this ends, if the relay answers.
async fn own_clear(dir: &Path, record: PeerRecord, json: bool) -> u8 {
    let id = record.device_id.clone();
    let mut req = match crate::task::open_requester(dir) {
        Ok(r) => r,
        Err(e) => return fail(&e),
    };
    let was = match req.unmark_own_device(&id) {
        Ok(was) => was,
        Err(e) => return fail(&e.to_string()),
    };
    // The cancels of the Mode 3 tasks this ended.
    let untold = match req.relay_for(&id) {
        Ok(relay) if was => reach_relay(&mut req, &relay, false).await,
        _ => None,
    };
    if json {
        print_json(&serde_json::json!({"peer": id, "own_device": false, "changed": was}));
        return exit::DONE;
    }
    if was {
        println!(
            "{} is no longer marked as your own device. Mode 3 tasks between the two were ended.",
            own_name(&record)
        );
        if let Some(why) = untold {
            println!(
                "It isn't told yet (the relay: {}); the next `batonly task` run or the app tells it.",
                error_text(&why)
            );
        }
    } else {
        println!("{} was not marked as your own device.", own_name(&record));
    }
    exit::DONE
}

/// `pair confirm` on A's side: re-verify with the device's new key.
async fn confirm_a(dir: &Path, id: DeviceId, json: bool) -> u8 {
    verify_session(dir, id, Start::Rotation, 0, json).await
}

/// `pair verify` on A's side.
async fn verify_a(dir: &Path, id: DeviceId, respond: bool, wait: u64, json: bool) -> u8 {
    let start = if respond {
        Start::Respond
    } else {
        Start::Initiate
    };
    verify_session(dir, id, start, wait, json).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Start {
    Initiate,
    Rotation,
    Respond,
}

/// Ask a yes/no question at the terminal (stdin). `None` when stdin ends.
async fn ask(question: String) -> Option<bool> {
    // No person at a terminal: no answer (never a "yes" from a pipe).
    person_at_terminal().ok()?;
    tokio::task::spawn_blocking(move || {
        eprint!("{question} [y/N] ");
        let _ = io::stderr().flush();
        let mut line = String::new();
        match io::stdin().lock().read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(matches!(line.trim(), "y" | "Y" | "yes" | "Yes")),
        }
    })
    .await
    .ok()
    .flatten()
}

/// The longest a re-verification can run here: the 15-minute windows of
/// both sides, plus margin.
const VERIFY_LIMIT: std::time::Duration = std::time::Duration::from_mins(32);

/// Run one re-verification with `id` to its end over this device's relay
/// connection, asking at the terminal.
#[allow(clippy::too_many_lines)] // one loop over the session's stages
async fn verify_session(dir: &Path, id: DeviceId, start: Start, wait: u64, json: bool) -> u8 {
    use batonly_client::model::ReverifyStage;
    let mut req = match crate::task::open_requester(dir) {
        Ok(r) => r,
        Err(e) => return fail(&e),
    };
    let relay = match req.relay_for(&id) {
        Ok(r) => r,
        Err(e) => return fail(&e.to_string()),
    };
    let name = DataDir::new(dir)
        .load_peer(&id)
        .ok()
        .flatten()
        .and_then(|p| p.record.name)
        .map_or_else(|| id.to_string(), |n| clean_name(&n));
    let started = match start {
        Start::Initiate => req.reverify_start(&id).map(drop),
        Start::Rotation => req.confirm_peer(&id).map(drop),
        Start::Respond => Ok(()),
    };
    if let Err(e) = started {
        return fail(&e.to_string());
    }
    if start != Start::Respond && !json {
        eprintln!("{}", check_words::fill(check_words::ASKING, &name, ""));
    }
    let until = std::time::Instant::now() + VERIFY_LIMIT;
    let prompt_until = std::time::Instant::now() + std::time::Duration::from_secs(wait);
    let mut client: Option<Client> = None;
    // The request the user was asked about (a replacement is asked again).
    let mut asked: Option<String> = None;
    // The pair was marked as an own device when its words were shown.
    let mut marked_before = false;
    let mut ctrl_c = std::pin::pin!(tokio::signal::ctrl_c());
    loop {
        if std::time::Instant::now() >= until {
            let _ = req.reverify_cancel(&id);
        }
        let mut c = match client.take() {
            Some(c) => c,
            None => match tokio::time::timeout(RELAY_WAIT, req.connect(&relay)).await {
                Ok(Ok(c)) => c,
                Ok(Err(e)) => return fail(&e.to_string()),
                Err(_) => return fail("the relay didn't answer"),
            },
        };
        let synced = tokio::select! {
            r = req.sync(&mut c, std::time::Duration::from_millis(500), |_| false, |_| {}) => Some(r),
            _ = &mut ctrl_c => None,
        };
        match synced {
            None => {
                let _ = req.reverify_cancel(&id);
                let _ = tokio::time::timeout(RELAY_WAIT, req.flush(&mut c)).await;
                c.close().await;
                eprintln!("Cancelled.");
                return exit::NOT_DONE;
            }
            // A connection that dropped (a long prompt): connect again.
            Some(Err(e)) => {
                eprintln!("warning: {}; reconnecting", error_text(&e));
                continue;
            }
            Some(Ok(())) => client = Some(c),
        }
        let view = req.reverify_view(&id);
        match view.as_ref().map(|v| &v.stage) {
            None if start == Start::Respond && std::time::Instant::now() >= prompt_until => {
                return fail(&format!("no re-verification request from {name} arrived"));
            }
            Some(ReverifyStage::Prompt) if asked != view.as_ref().map(|v| v.session.clone()) => {
                let session = view.as_ref().map(|v| v.session.clone()).unwrap_or_default();
                asked = Some(session.clone());
                if start != Start::Respond {
                    // The other device asked too and won the tie-break.
                    eprintln!(
                        "{}",
                        check_words::fill(check_words::BOTH_STARTED, &name, "")
                    );
                }
                eprintln!("{}", check_words::fill(check_words::ASKS, &name, ""));
                if req.own_device_marked(&id) {
                    eprintln!("{}", check_words::fill(check_words::OWN_MARKED, &name, ""));
                }
                let yes = ask(check_words::fill(check_words::WITH_YOU, &name, ""))
                    .await
                    .unwrap_or(false);
                if let Err(e) = req.reverify_respond(&id, &session, yes) {
                    return fail(&e.to_string());
                }
            }
            Some(ReverifyStage::Compare { words, .. }) => {
                eprintln!();
                let id_text = id.to_string();
                eprintln!(
                    "{}",
                    check_words::fill(check_words::HEADING, &name, &id_text)
                );
                eprintln!(
                    "{}",
                    check_words::fill(check_words::DEVICE_ID, &name, &id_text)
                );
                eprintln!("{}{}", check_words::WORDS, words.join(" "));
                marked_before = req.own_device_marked(&id);
                if marked_before {
                    eprintln!("{}", check_words::fill(check_words::OWN_MARKED, &name, ""));
                }
                let session = view.as_ref().map(|v| v.session.clone()).unwrap_or_default();
                let answer = ask(check_words::SAME.into()).await;
                let done = match answer {
                    Some(matched) => req.reverify_decide(&id, &session, matched).map(drop),
                    // No answer (input ended): cancelled, not a mismatch.
                    None => req.reverify_cancel(&id),
                };
                if let Err(e) = done {
                    return fail(&e.to_string());
                }
            }
            Some(ReverifyStage::Done { .. }) => break,
            None | Some(_) => {}
        }
    }
    // Send the result, and give the other device's result a moment.
    if let Some(mut c) = client.take() {
        let _ = tokio::time::timeout(
            RELAY_WAIT,
            req.sync(&mut c, std::time::Duration::from_secs(2), |_| false, |_| {}),
        )
        .await;
        c.close().await;
    }
    warn_damaged(dir);
    let Some(v) = req.reverify_view(&id) else {
        return exit::NOT_DONE;
    };
    let ReverifyStage::Done {
        outcome,
        message,
        by_peer,
        ..
    } = &v.stage
    else {
        return exit::NOT_DONE;
    };
    // *Doesn't match* clears the own-device mark: said with the result.
    let mark_cleared = marked_before && outcome != "match" && !req.own_device_marked(&id);
    if json {
        print_json(&v);
    } else {
        println!("{}", clean(message));
        if let Some(w) = &v.peer_warning {
            println!("WARNING: {}", clean(w));
        }
        if mark_cleared {
            println!(
                "{}",
                check_words::fill(check_words::MARK_TAKEN_OFF, &name, &id.to_string())
            );
        }
    }
    // Done only on this device's own user's Match: nothing the other
    // device reports counts as one.
    if outcome == "match" && !by_peer && v.peer_warning.is_none() {
        exit::DONE
    } else {
        exit::NOT_DONE
    }
}

/// `pair list` on A's side: the pair's own-device mark as A's side treats
/// it (`mark`), and the latest entry of its own-device history.
fn print_own_device(
    r: &PeerRecord,
    mark: Option<&batonly_client::model::PeerView>,
    store: Option<&batonly_client::store::Store>,
) {
    // Only as A's side counts it (`PeerView.own_device`): the file alone,
    // read without A's store, says nothing (a mark counts only with the
    // user's confirmation recorded there).
    if let Some(v) = mark.filter(|v| v.own_device) {
        // In the record, but in effect only on a verified pair.
        let effect = if v.own_device_held {
            ""
        } else {
            " (without effect until the pair is verified again)"
        };
        let since = v
            .own_device_since
            .as_deref()
            .map(|at| format!(" since {}", clean(at)))
            .unwrap_or_default();
        println!(
            "  Marked as your own device{since}{effect}. Mode 3 needs the mark on both devices. Withdraw it: `batonly pair own {} --clear`",
            r.device_id
        );
    } else if let Some(by) = mark.and_then(|v| v.own_device_cleared_by.as_deref()) {
        println!(
            "  {} Once the safety words are compared again, you can mark it again: `batonly pair own {}`",
            cleared_sentence(by),
            r.device_id
        );
    }
    let last = store
        .and_then(|s| batonly_client::requester::own_device_history(s, &r.device_id).ok())
        .and_then(|mut h| h.pop());
    if let Some(e) = last {
        println!(
            "  Own-device mark, last change: {}{} (`batonly pair own-history {}`)",
            event_text(&e),
            stamp_note(batonly_client::requester::StampTime::of(&e.at)),
            r.device_id
        );
    }
}

/// Why a mark was cleared for the user, as `pair list` says it.
fn cleared_sentence(by: &str) -> &'static str {
    use batonly_client::requester::{BY_NOT_SAVED, CLEARED_BY_KEY_ROTATION, CLEARED_BY_NO_MATCH};
    match by {
        CLEARED_BY_KEY_ROTATION => "Its own-device mark was cleared by the device's key change.",
        CLEARED_BY_NO_MATCH => {
            "Its own-device mark was cleared when you said the safety words don't match."
        }
        BY_NOT_SAVED => "Marking it as your own device could not be saved, so it is not marked.",
        _ => "Its own-device mark was cleared.",
    }
}

/// One own-device history entry in words: what changed, when, and why.
fn event_text(e: &batonly_client::requester::OwnDeviceEvent) -> String {
    use batonly_client::requester::{
        BY_NOT_SAVED, BY_UNPAIRED, BY_USER, CHANGE_SET, CLEARED_BY_KEY_ROTATION,
        CLEARED_BY_NO_MATCH,
    };
    let what = match (e.change.as_str(), e.by.as_str()) {
        (CHANGE_SET, _) => "marked by you",
        (_, BY_USER) => "withdrawn by you",
        (_, CLEARED_BY_KEY_ROTATION) => "cleared by the device's key change",
        (_, CLEARED_BY_NO_MATCH) => "cleared when you said the safety words don't match",
        (_, BY_NOT_SAVED) => "not marked after all: it could not be saved",
        (_, BY_UNPAIRED) => "gone with the pair when it was unpaired",
        _ => "cleared",
    };
    format!("{what}, {}", clean(&e.at))
}

/// What a history line adds about a stamp that is not used for the order
/// (`own_device_events` lists it after the event stored before it).
fn stamp_note(time: batonly_client::requester::StampTime) -> &'static str {
    use batonly_client::requester::StampTime;
    match time {
        StampTime::Readable => "",
        StampTime::Unreadable => " (time unreadable)",
        StampTime::Ahead => " (time ahead of this computer's clock; not used for ordering)",
    }
}

/// `pair own-history [<device id>]`: every own-device history entry this
/// device holds, oldest first, for paired devices and for pairs that are
/// gone (said as an "earlier pairing": the device ID may be paired again);
/// only those of device IDs starting with `query`, if given. Read-only.
fn own_history(dir: &Path, query: Option<&str>, json: bool) -> u8 {
    if !batonly_client::requester::store_path(dir).exists() {
        if json {
            print_json(&serde_json::json!([]));
        } else {
            println!("No own-device history.");
        }
        return exit::DONE;
    }
    let Some(store) = a_store(dir) else {
        return fail("Batonly's store on this computer can't be read, so the history isn't known");
    };
    let events = match batonly_client::requester::own_device_events(&store) {
        Ok(e) => e,
        Err(e) => return fail(&e.to_string()),
    };
    let q = query.map(str::trim).unwrap_or_default();
    let events: Vec<_> = events
        .into_iter()
        .filter(|e| e.device.starts_with(q))
        .collect();
    if json {
        print_json(&events);
        return exit::DONE;
    }
    if events.is_empty() {
        println!("No own-device history.");
        return exit::DONE;
    }
    for e in &events {
        // By where it came from: the list of pairs that are gone. The
        // device ID may be paired again now.
        let earlier = if e.earlier_pairing {
            " (earlier pairing)"
        } else {
            ""
        };
        println!(
            "{}{earlier}: {}{}",
            clean(&e.device),
            event_text(&e.event),
            stamp_note(e.time)
        );
    }
    exit::DONE
}

/// Warn about state files that were damaged and set aside.
fn warn_damaged(dir: &Path) {
    for f in DataDir::new(dir).damaged_files() {
        eprintln!(
            "warning: a Batonly state file was damaged and set aside as {} in {}; Batonly started it again",
            clean(&f),
            dir.display()
        );
    }
}

/// `pair list --json`: each pin as stored, plus `key_invalid` (its
/// encryption key can't be used, so it needs pairing again; the same name as
/// A's app's `PeerView.key_invalid`), `own_device` (this device's user
/// marked it as their own; `PeerView.own_device`), and on B's side
/// `own_device_cleared_by` for a pair whose own-device mark a key change or
/// *Doesn't match* cleared (`cleared_by`), until it is marked again or the
/// note is dismissed.
fn json_rows(
    peers: &[PeerRecord],
    marks: &[batonly_client::model::PeerView],
    cleared_by: &[(DeviceId, ClearedBy)],
) -> Vec<serde_json::Value> {
    peers
        .iter()
        .map(|r| {
            let mut v = serde_json::to_value(r).unwrap_or_default();
            if let Some(m) = v.as_object_mut() {
                // A device an invite link let in never compared words: leave
                // its placeholder code and unmatched date out of the output.
                if !r.safety_code_verified {
                    m.remove("safety_code");
                    m.remove("safety_code_verified_at");
                }
                m.insert("key_invalid".into(), r.enc_key_invalid().into());
                // Always there, marked or not (the stored record leaves
                // out a false one).
                m.insert("own_device".into(), r.own_device.into());
                // Since when, by A's own-device history.
                if let Some(since) = marks
                    .iter()
                    .find(|v| v.device_id == r.device_id.as_str())
                    .and_then(|v| v.own_device_since.as_deref())
                    .filter(|_| r.own_device)
                {
                    m.insert("own_device_since".into(), since.into());
                }
                if let Some((_, by)) = cleared_by.iter().find(|(id, _)| id == &r.device_id) {
                    m.insert("own_device_cleared_by".into(), by.code().into());
                }
            }
            v
        })
        .collect()
}

/// `pair list`'s notice for a pin whose encryption key can't be used, on
/// B's computer (`b_side`) or A's.
fn key_invalid_notice(r: &PeerRecord, b_side: bool) -> String {
    if b_side {
        format!(
            "  NEEDS PAIRING AGAIN: its encryption key can't be used, so nothing can be sent to it and no task from it is accepted.\n  Unpair it (`batonly pair remove {}`; it can't be told, so ask its user to unpair this computer too), then pair again\n  (or wait for it to send a newer key, which clears this). `batonly grant revoke {}` frees its agents now and keeps the pair",
            r.device_id, r.device_id
        )
    } else {
        format!(
            "  NEEDS PAIRING AGAIN: its encryption key can't be used, so nothing can be sent to it.\n  Unpair it (`batonly pair remove {}`) and pair again, or wait for it to send a newer key",
            r.device_id
        )
    }
}

/// `pair list`'s notice on A's computer for a device whose safety code
/// changed: it says it changed its device key, which a thief holding the
/// old key could also say (#279).
fn key_changed_notice(r: &PeerRecord) -> String {
    let id = &r.device_id;
    format!(
        "  WARNING: safety code changed. It says it changed its device key; nothing is sent to it until you re-check it.\n  Re-check it with the other person: `batonly pair confirm {id}` compares fresh safety words.\n  If the words don't match: answer N, then `batonly pair remove {id}` and pair again.\n  {}",
        batonly_client::requester::key_change_not_them(id)
    )
}

/// How A's side treats each pair ([`batonly_client::requester::peer_views`]),
/// from A's `store` (or why it did not open).
///
/// # Errors
///
/// The store could not be opened (with the reason) or read: how the
/// pairs stand is not known.
fn a_views(
    dir: &Path,
    store: Result<&batonly_client::store::Store, &str>,
) -> Result<Vec<batonly_client::model::PeerView>, String> {
    let store = store.map_err(|why| format!("the task store could not be opened: {why}"))?;
    batonly_client::requester::peer_views(dir, store).map_err(|e| e.to_string())
}

/// The pinned devices as `pair list` shows them, oldest pair first, and
/// why how they stand isn't known, if it isn't.
///
/// On A's side (`views`, [`a_views`]) a pair counts as verified only where
/// the requester treats it so: one flagged apart from its file, because
/// an interrupted re-verification could not be written to it, is listed
/// as unverified too. When A's side can't say, no pair is listed as
/// verified on the word of its file alone. Without an A side (`None`:
/// B's side alone), the file is all there is.
fn listed(
    dir: &Path,
    views: Option<Result<Vec<batonly_client::model::PeerView>, String>>,
) -> (Vec<PeerRecord>, Option<String>) {
    let (peers, warnings) = DataDir::new(dir).load_peers();
    for w in warnings {
        eprintln!("warning: {}", clean_line(&w));
    }
    let mut out: Vec<PeerRecord> = peers.into_iter().map(|p| p.record).collect();
    out.sort_by_key(|r| r.paired_at);
    let mut unknown = None;
    match views {
        None => {}
        Some(Ok(views)) => {
            for r in &mut out {
                let paired = batonly_client::model::PeerStatus::Paired;
                if views
                    .iter()
                    .any(|v| v.device_id == r.device_id.as_str() && v.status != paired)
                {
                    r.safety_code_verified = false;
                    r.joined_by_link = false;
                }
                // Marked only as A's side counts it: with the user's
                // confirmation, and not cleared for them (a key change, a
                // *Doesn't match*), whatever the file says.
                r.own_device = views
                    .iter()
                    .any(|v| v.device_id == r.device_id.as_str() && v.own_device);
            }
        }
        Some(Err(why)) => {
            for r in &mut out {
                r.safety_code_verified = false;
                r.joined_by_link = false;
                // Not known: not listed as marked on the file's word.
                r.own_device = false;
            }
            unknown = Some(why);
        }
    }
    (out, unknown)
}

/// `batonly pair list`, as text: who is paired with this computer now
/// (`grant revoke --all` shows it after a removal that did not reach
/// everyone, C102).
pub(crate) fn list_paired(dir: &Path) -> u8 {
    list(dir, false)
}

#[allow(clippy::too_many_lines)] // one listing for both sides of a pair
fn list(dir: &Path, json: bool) -> u8 {
    warn_damaged(dir);
    let b_side = crate::data_dir::is_b_computer(dir);
    // B's side: rotated keys waiting for a re-check, and re-verification
    // requests waiting for this device's user.
    let (b_rotations, b_views) = crate::pair_b::status(dir, b_side);
    // B's side: own-device marks a key change or *Doesn't match* cleared.
    let cleared_by = if b_side {
        own_device::cleared_by_notes(dir).unwrap_or_default()
    } else {
        Vec::new()
    };
    // A's side: devices that unpaired this one. A store that does not
    // open keeps its reason. A data directory that can't be used is an
    // error (nothing here works until it is fixed); a store of another
    // version, or a damaged one, a warning, as before.
    let a_side = batonly_client::requester::store_path(dir).exists();
    let opened = a_side.then(|| batonly_client::requester::open_store(dir));
    let dir_refused = matches!(
        opened,
        Some(Err(batonly_client::requester::RequesterError::DataDir(_)))
    );
    let opened = opened.map(|o| o.map_err(|e| e.to_string()));
    let views = opened
        .as_ref()
        .map(|o| a_views(dir, o.as_ref().map_err(String::as_str)));
    let store = opened.and_then(Result::ok);
    // How A's side treats each pair's own-device mark.
    let marks: Vec<batonly_client::model::PeerView> = views
        .as_ref()
        .and_then(|v| v.as_ref().ok())
        .cloned()
        .unwrap_or_default();
    let no_views = views.is_none();
    let (mut out, unknown) = listed(dir, views);
    // Neither A's store nor B's connector here: no side counts a mark, so
    // none is listed on the file's word (as when A's store can't be read).
    if no_views && !b_side {
        for r in &mut out {
            r.own_device = false;
        }
    }
    if let Some(why) = &unknown {
        eprintln!(
            "{}: whether the pairs are verified is not known ({}); none is listed as verified",
            if dir_refused { "error" } else { "warning" },
            clean(why)
        );
    }
    let notices = store
        .as_ref()
        .and_then(|s| batonly_client::requester::unpaired_notices(s).ok())
        .unwrap_or_default();
    // Unpairings the relay refused: the other device may still list this one.
    let refused = store
        .as_ref()
        .and_then(|s| batonly_client::requester::unconfirmed_unpairings(s).ok())
        .unwrap_or_default();
    if json {
        print_json(&json_rows(&out, &marks, &cleared_by));
    } else if out.is_empty() && notices.is_empty() && refused.is_empty() {
        println!("No paired devices.");
    } else {
        // B's side: the names the owner typed (C102 item 4, Dee), in front.
        let typed = if b_side {
            batonly_connector::owner_window::People::read(dir).typed_names
        } else {
            std::collections::BTreeMap::new()
        };
        for r in &out {
            let name = r
                .name
                .as_deref()
                .map_or_else(|| "(no name)".to_owned(), clean_name);
            let name = match typed.get(&r.device_id) {
                Some(t) => format!("{}  {name}", clean_name(t)),
                None => name,
            };
            println!(
                "{name}  {}  paired {}  relay {}",
                r.device_id,
                r.paired_at,
                clean(&r.relay)
            );
            // A's side only: B's side prints its own own-device lines for
            // the connector's record (`pair_b`).
            if !b_side {
                let mark = marks.iter().find(|v| v.device_id == r.device_id.as_str());
                print_own_device(r, mark, store.as_ref());
            }
            if unknown.is_some() {
                // Its key can't be used whatever its verification says.
                if r.enc_key_invalid() {
                    println!("{}", key_invalid_notice(r, b_side));
                }
                println!(
                    "  UNKNOWN: whether this pair is verified could not be read. Run `batonly pair list` again; if this stays, check the data directory"
                );
                continue;
            }
            let rotated = !r.safety_code_verified
                && store.as_ref().is_some_and(|s| {
                    batonly_client::requester::pending_rotations(s)
                        .unwrap_or_default()
                        .iter()
                        .any(|p| p.new == r.device_id)
                });
            crate::pair_b::print_pending(&b_views, &r.device_id);
            // B's side: the own-device mark, with how to withdraw it.
            if b_side && r.own_device {
                println!("{}", crate::pair_own::listed(r));
            }
            if let Some((_, by)) = cleared_by.iter().find(|(id, _)| id == &r.device_id) {
                println!("{}", crate::pair_own::listed_cleared(r, *by));
            }
            // First: no re-verification clears it.
            if r.enc_key_invalid() {
                println!("{}", key_invalid_notice(r, b_side));
            } else if b_side && r.joined_by_link && !r.safety_code_verified {
                println!(
                    "  Let in on an invite link: no safety words were compared. Remove it with `batonly pair remove {}`",
                    r.device_id
                );
            } else if !b_side && r.joined_by_link && !r.safety_code_verified {
                println!("  Let in on an invite link - no safety words were compared.");
            } else if !r.safety_code_verified && !rotated && !b_side {
                println!(
                    "  UNVERIFIED: a safety code check failed or did not finish. Nothing new is sent to it.\n  Re-verify with both of you present: `batonly pair verify {}`, or unpair and pair again in person",
                    r.device_id
                );
            } else if r.safety_code_verified && r.safety_code_version < 2 {
                println!(
                    "  Verified with the old code. Re-verify when you are both there: `batonly pair verify {}`",
                    r.device_id
                );
            } else if !r.safety_code_verified && b_side && b_rotations.contains(&r.device_id) {
                println!(
                    "  WARNING: safety code changed (new device key). No task is accepted from it until you\n  re-verify it with the other person present: `batonly pair confirm {}` compares fresh safety words\n  If they don't match: `batonly pair remove {}` (forgets the new key), then pair again in person",
                    r.device_id, r.device_id
                );
            } else if !r.safety_code_verified && b_side {
                println!(
                    "  UNVERIFIED: a safety code check failed or did not finish. No new task is accepted from it.\n  Re-verify with both of you present: `batonly pair verify {}`, or unpair (`batonly pair remove {}`) and pair again in person",
                    r.device_id, r.device_id
                );
            } else if !r.safety_code_verified {
                println!("{}", key_changed_notice(r));
            }
        }
        for n in &notices {
            let name = n
                .name
                .as_deref()
                .map_or_else(|| "(no name)".to_owned(), clean_name);
            println!(
                "{name}  {}  unpaired this device ({}); its open tasks were ended. `batonly pair remove {}` clears this note",
                n.peer, n.at, n.peer
            );
        }
        for n in &refused {
            println!(
                "{}  Note ({}): {} `batonly pair remove {}` clears this note",
                n.peer,
                n.at,
                n.message_with(clean_name),
                n.peer
            );
        }
    }
    // The pairs are listed either way, unverified; with a data directory
    // that can't be used the listing has not succeeded.
    if dir_refused {
        return exit::USAGE;
    }
    exit::DONE
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The confirmation of `pair own` carries the five facts of
    /// mode3.md § 14.3.
    #[test]
    fn the_own_device_confirmation_says_the_five_facts() {
        let said = [
            "one you own and control",
            "Mode 3 between the two devices, once both have marked each other",
            "leaves out protections",
            "each asks for its own confirmation",
            "withdraw it at any time",
        ];
        for (fact, want) in OWN_FACTS.iter().zip(said) {
            assert!(fact.contains(want), "{fact}");
        }
        assert!(OWN_FACTS[0].contains("Never mark a device that belongs to someone else"));
        assert!(OWN_FACTS[1].contains("sandbox on this computer"));
        assert!(OWN_FACTS[1].contains("skill files approved for that agent are copied there"));
        assert!(OWN_FACTS[3].contains("changes nothing here"));
        assert!(OWN_FACTS[4].contains("lost, stolen, sold or given away"));
        assert!(OWN_NEEDS_PERSON.contains("nothing skips the confirmation"));
        // Only the code just shown confirms (`own_confirm`'s tests).
    }

    /// Each way a mark ends is said as what happened: a mark that could
    /// not be saved is never put as the user's "doesn't match".
    #[test]
    fn a_cleared_mark_is_worded_by_why() {
        assert!(cleared_sentence("key_rotation").contains("key change"));
        assert!(cleared_sentence("no_match").contains("don't match"));
        let not_saved = cleared_sentence("not_saved");
        assert!(not_saved.contains("could not be saved"), "{not_saved}");
        assert!(!not_saved.contains("match"), "{not_saved}");
        assert_eq!(
            cleared_sentence("other"),
            "Its own-device mark was cleared."
        );
        let e = |change: &str, by: &str| {
            event_text(&batonly_client::requester::OwnDeviceEvent {
                at: "2026-11-23T10:00:00Z".into(),
                change: change.into(),
                by: by.into(),
            })
        };
        assert_eq!(e("set", "user"), "marked by you, 2026-11-23T10:00:00Z");
        assert!(e("cleared", "unpaired").starts_with("gone with the pair"));
        assert!(e("cleared", "not_saved").contains("could not be saved"));
    }

    /// `pair list --json` always says `own_device`, marked or not.
    #[test]
    fn the_json_rows_always_say_own_device() {
        let dk = batonly_core::crypto::DeviceKey::from_seed(&[4; 32]);
        let at = batonly_core::types::Timestamp::from_unix_seconds(1_800_000_000);
        let mut record = PeerRecord {
            device_id: dk.device_id(),
            name: None,
            enc_key: batonly_core::crypto::EncKeyStatement::sign(&dk, &[9; 32], at),
            relay: "wss://relay.example/v1/ws".into(),
            versions: vec![1],
            features: Vec::new(),
            paired_at: at,
            safety_code: batonly_core::pairing::SafetyCode::from_hash(&[0; 64]),
            safety_code_verified: true,
            safety_code_version: 2,
            safety_code_verified_at: None,
            role: batonly_core::pairing::Role::Joiner,
            own_device: false,
            joined_by_link: false,
        };
        let rows = |r: &PeerRecord| json_rows(std::slice::from_ref(r), &[], &[]);
        assert_eq!(rows(&record)[0]["own_device"], false);
        record.own_device = true;
        assert_eq!(rows(&record)[0]["own_device"], true);
        assert!(rows(&record)[0].get("own_device_since").is_none());
    }

    /// A device whose safety code changed (#279 PR 5): `pair list` on A
    /// says the other device says it changed its key, how to re-check it,
    /// and that a key change the other person did not make, or a re-check
    /// with no words on their side, is not them.
    #[test]
    fn a_changed_safety_code_says_how_to_tell_it_is_not_them() {
        let dk = batonly_core::crypto::DeviceKey::from_seed(&[5; 32]);
        let at = batonly_core::types::Timestamp::from_unix_seconds(1_800_000_000);
        let record = PeerRecord {
            device_id: dk.device_id(),
            name: None,
            enc_key: batonly_core::crypto::EncKeyStatement::sign(&dk, &[9; 32], at),
            relay: "wss://relay.example/v1/ws".into(),
            versions: vec![1],
            features: Vec::new(),
            paired_at: at,
            safety_code: batonly_core::pairing::SafetyCode::from_hash(&[0; 64]),
            safety_code_verified: false,
            safety_code_version: 2,
            safety_code_verified_at: None,
            role: batonly_core::pairing::Role::Joiner,
            own_device: false,
            joined_by_link: false,
        };
        let text = key_changed_notice(&record);
        let id = &record.device_id;
        assert!(text.contains("It says it changed its device key"), "{text}");
        assert!(
            text.contains(&format!("`batonly pair confirm {id}`")),
            "{text}"
        );
        assert!(
            text.contains("no safety words appear even after they run the respond command"),
            "{text}"
        );
        assert!(
            text.contains("`batonly pair verify --respond <peer>`"),
            "{text}"
        );
        assert!(
            text.contains("answer N when asked whether the six words match"),
            "{text}"
        );
        assert!(
            text.contains(&format!("run `batonly pair remove {id}`")),
            "{text}"
        );
        // One sentence or two per line, each ended: none run together.
        for line in text.lines() {
            assert!(line.ends_with('.'), "{line:?}");
        }
    }

    /// Only a terminal on both standard input and standard error lets a
    /// safety-word prompt run.
    #[test]
    fn the_prompts_need_both_ends_to_be_terminals() {
        assert_eq!(person_gate(true, true), Ok(()));
        for (i, e) in [(false, true), (true, false), (false, false)] {
            assert_eq!(person_gate(i, e), Err(NEEDS_PERSON));
        }
        assert!(NEEDS_PERSON.starts_with("comparing safety words needs a person at a terminal"));
    }

    /// `pair list` (and `--json`) lists a pair as marked only as A's side
    /// counts it: never on the file's word alone, and not when A's store
    /// can't be read.
    #[test]
    fn a_pair_is_listed_as_marked_only_as_as_side_counts_it() {
        use batonly_core::crypto::{DeviceKey, EncKeyStatement, EncryptionSecret};
        use batonly_core::pairing::{Role, SafetyCode};
        use batonly_core::types::Timestamp;
        let tmp = tempfile::tempdir().unwrap();
        let now = Timestamp::now();
        let dd = DataDir::new(tmp.path());
        let _ = dd.identity(now).unwrap();
        let b = DeviceKey::generate().unwrap();
        let enc = EncryptionSecret::generate().unwrap();
        dd.save_peer(&StoredPeer {
            record: PeerRecord {
                device_id: b.device_id(),
                name: None,
                enc_key: EncKeyStatement::sign(&b, &enc.public_key(), now),
                relay: "ws://127.0.0.1:1/v1/ws".into(),
                versions: vec![1],
                features: Vec::new(),
                paired_at: now,
                safety_code: SafetyCode::from_hash(&[0; 64]),
                safety_code_verified: true,
                safety_code_version: 2,
                safety_code_verified_at: None,
                role: Role::Joiner,
                // In the file, with no confirmation behind it.
                own_device: true,
                joined_by_link: false,
            },
            last_seq_sent: 0,
            last_seq_received: 0,
            seen: Vec::new(),
            peer_paired_at_ms: None,
        })
        .unwrap();
        drop(batonly_client::requester::Requester::open(tmp.path()).unwrap());
        // Marked in the file again, whatever opening A's side did to it.
        let mut stored = dd.load_peer(&b.device_id()).unwrap().unwrap();
        stored.record.own_device = true;
        dd.save_peer(&stored).unwrap();
        let store = a_store(tmp.path()).unwrap();
        let (out, _) = listed(tmp.path(), Some(a_views(tmp.path(), Ok(&store))));
        assert!(!out[0].own_device);
        assert_eq!(json_rows(&out, &[], &[])[0]["own_device"], false);
        // A's store can't be read: not marked either.
        let (out, unknown) = listed(tmp.path(), Some(Err("unreadable".into())));
        assert!(unknown.is_some());
        assert!(!out[0].own_device);
        assert_eq!(json_rows(&out, &[], &[])[0]["own_device"], false);
        // A view that counts the mark: marked.
        let mut views = a_views(tmp.path(), Ok(&store)).unwrap();
        views[0].own_device = true;
        let (out, _) = listed(tmp.path(), Some(Ok(views)));
        assert!(out[0].own_device);
    }

    /// `pair list` shows a pair as the requester treats it: one flagged
    /// apart from its file is listed as unverified.
    #[test]
    fn a_pair_flagged_apart_from_its_file_is_listed_as_unverified() {
        use batonly_core::crypto::{DeviceKey, EncKeyStatement, EncryptionSecret};
        use batonly_core::pairing::{Role, SafetyCode};
        use batonly_core::types::Timestamp;
        let tmp = tempfile::tempdir().unwrap();
        let now = Timestamp::now();
        let dd = DataDir::new(tmp.path());
        let _ = dd.identity(now).unwrap();
        let b = DeviceKey::generate().unwrap();
        let enc = EncryptionSecret::generate().unwrap();
        dd.save_peer(&StoredPeer {
            record: PeerRecord {
                device_id: b.device_id(),
                name: None,
                enc_key: EncKeyStatement::sign(&b, &enc.public_key(), now),
                relay: "ws://127.0.0.1:1/v1/ws".into(),
                versions: vec![1],
                features: Vec::new(),
                paired_at: now,
                safety_code: SafetyCode::from_hash(&[0; 64]),
                safety_code_verified: true,
                safety_code_version: 2,
                safety_code_verified_at: None,
                role: Role::Joiner,
                own_device: false,
                joined_by_link: false,
            },
            last_seq_sent: 0,
            last_seq_received: 0,
            seen: Vec::new(),
            peer_paired_at_ms: None,
        })
        .unwrap();
        drop(batonly_client::requester::Requester::open(tmp.path()).unwrap());
        let store = a_store(tmp.path()).unwrap();
        let shown = |views| listed(tmp.path(), views);
        let (out, unknown) = shown(Some(a_views(tmp.path(), Ok(&store))));
        assert!(out[0].safety_code_verified && unknown.is_none());
        store
            .set_meta(
                &format!("requester/reverify_unrecorded/{}", b.device_id()),
                "1",
            )
            .unwrap();
        let (out, unknown) = shown(Some(a_views(tmp.path(), Ok(&store))));
        assert!(!out[0].safety_code_verified && unknown.is_none());
        // A's side can't say (its store didn't open): unknown, with the
        // reason, and not verified on the word of the file.
        let (out, unknown) = shown(Some(a_views(tmp.path(), Err("the reason"))));
        assert!(!out[0].safety_code_verified);
        assert_eq!(
            unknown.unwrap(),
            "the task store could not be opened: the reason"
        );
        // Without an A side (B's side alone), the file is all there is.
        let (out, unknown) = shown(None);
        assert!(out[0].safety_code_verified && unknown.is_none());
    }

    /// On B's computer, with a paired device whose pinned key can't be
    /// used, `batonly pair` keeps the key retired 20 days ago that B's
    /// connector holds for it; once the pin is usable, the usual 14 days.
    #[test]
    fn a_flagged_pin_on_b_keeps_the_retired_keys() {
        use batonly_core::crypto::{DeviceKey, EncKeyStatement, EncryptionSecret};
        use batonly_core::pairing::{PeerRecord, Role, SafetyCode};
        use batonly_relay_client::device_dir::{DataDir, StoredPeer};
        const DAY: i64 = 86_400;
        let dir = tempfile::tempdir().unwrap();
        let dd = DataDir::new(dir.path());
        let now = Timestamp::now();
        // A key made 51 days ago, rotated (retired) 20 days ago.
        let store = dd.key_store().unwrap();
        let _ = DeviceIdentity::load_or_create(&store, now.plus_seconds(-51 * DAY)).unwrap();
        let (id, done) =
            DeviceIdentity::load_or_create(&store, now.plus_seconds(-20 * DAY)).unwrap();
        assert!(done.rotated.is_some());
        let old = id.enc_keys.retired()[0].statement.kid.clone();
        // B's connector ran here, and holds a pin with an unusable key.
        std::fs::create_dir_all(dir.path().join("connector")).unwrap();
        batonly_connector::daemon::wire::WireStore::open(
            &dir.path().join("connector").join("wire.sqlite"),
        )
        .unwrap();
        let a_key = DeviceKey::from_seed(&[8; 32]);
        let mut pin = StoredPeer {
            record: PeerRecord {
                device_id: a_key.device_id(),
                name: None,
                enc_key: EncKeyStatement::sign(&a_key, &[0u8; 32], now),
                relay: "wss://relay.example".into(),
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
        };
        assert!(pin.record.enc_key_invalid());
        dd.save_peer(&pin).unwrap();
        let kept =
            |id: &DeviceIdentity| id.enc_keys.retired().iter().any(|k| k.statement.kid == old);
        assert!(kept(&identity(dir.path()).unwrap()));
        // Saved so: the next load still has it.
        assert!(kept(&identity(dir.path()).unwrap()));
        // The pin usable again: pruned at once.
        pin.record.enc_key = EncKeyStatement::sign(
            &a_key,
            &EncryptionSecret::generate().unwrap().public_key(),
            now,
        );
        dd.save_peer(&pin).unwrap();
        assert!(!kept(&identity(dir.path()).unwrap()));
    }

    fn link_to(relay: &str) -> String {
        batonly_core::pairing::PairingPayload::create(
            relay,
            batonly_core::crypto::DeviceKey::from_seed(&[3; 32]).device_id(),
            [9; 32],
            None,
            vec![],
            Timestamp::now(),
        )
        .unwrap()
        .to_link()
        .as_str()
        .to_owned()
    }

    /// A data directory paired on `relay`.
    fn paired_on(relay: &str) -> tempfile::TempDir {
        use batonly_core::crypto::{DeviceKey, EncKeyStatement, EncryptionSecret};
        use batonly_core::pairing::{PeerRecord, Role, SafetyCode};
        use batonly_relay_client::device_dir::StoredPeer;
        let dir = tempfile::tempdir().unwrap();
        let key = DeviceKey::from_seed(&[8; 32]);
        let now = Timestamp::now();
        let pin = StoredPeer {
            record: PeerRecord {
                device_id: key.device_id(),
                name: None,
                enc_key: EncKeyStatement::sign(
                    &key,
                    &EncryptionSecret::generate().unwrap().public_key(),
                    now,
                ),
                relay: relay.into(),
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
        };
        DataDir::new(dir.path()).save_peer(&pin).unwrap();
        dir
    }

    const USUAL: &str = "wss://relay.batonly.ai/v1/ws";

    /// AC-07: a link naming another relay than the one this computer uses
    /// is refused, naming both, and the person is never asked.
    #[test]
    fn a_link_naming_another_relay_is_refused() {
        let dir = paired_on("wss://mine.example/v1/ws");
        let err = relay_gate(&link_to(USUAL), dir.path(), USUAL, true, |_| {
            panic!("must not ask")
        })
        .unwrap_err();
        assert!(
            err.contains("relay.batonly.ai") && err.contains("mine.example"),
            "{err}"
        );
    }

    /// AC-07: on a first pairing, a relay other than the usual one is asked
    /// about; a no (or no answer) changes nothing, a yes goes on.
    #[test]
    fn an_unusual_relay_is_asked_about_first() {
        let dir = tempfile::tempdir().unwrap();
        let link = link_to("wss://other.example/v1/ws");
        let mut asked = None;
        let err = relay_gate(&link, dir.path(), USUAL, true, |h| {
            asked = Some(h.to_owned());
            false
        })
        .unwrap_err();
        assert_eq!(asked.as_deref(), Some("other.example"));
        assert!(err.contains("nothing changed"), "{err}");
        assert!(relay_gate(&link, dir.path(), USUAL, true, |_| true).is_ok());
        // The usual relay needs no question.
        let usual = link_to(USUAL);
        assert!(relay_gate(&usual, dir.path(), USUAL, true, |_| panic!("must not ask")).is_ok());
    }

    /// AC-07: with no terminal, an unusual relay is refused without a question.
    #[test]
    fn an_unusual_relay_without_a_terminal_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let err = relay_gate(
            &link_to("wss://other.example/v1/ws"),
            dir.path(),
            USUAL,
            false,
            |_| panic!("must not ask"),
        )
        .unwrap_err();
        assert!(
            err.contains("other.example") && err.contains("terminal"),
            "{err}"
        );
    }

    /// AC-07: a link that isn't a pairing link is refused, never skipped.
    #[test]
    fn an_unusable_link_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let err = relay_gate("not a link", dir.path(), USUAL, true, |_| {
            panic!("must not ask")
        })
        .unwrap_err();
        assert!(err.contains("usable pairing link"), "{err}");
    }

    /// AC-07: a pin that can't be read is refused under the lock too.
    #[test]
    fn an_unreadable_pin_is_refused_by_the_gate() {
        let dir = tempfile::tempdir().unwrap();
        let peers = DataDir::new(dir.path()).peers_dir().unwrap();
        let other = batonly_core::crypto::DeviceKey::from_seed(&[4; 32]).device_id();
        std::fs::write(peers.join(format!("{other}.json")), b"not a pin").unwrap();
        let err = relay_gate(&link_to(USUAL), dir.path(), USUAL, true, |_| {
            panic!("must not ask")
        })
        .unwrap_err();
        assert!(err.contains("can't be read"), "{err}");
    }

    /// AC-07: the question names the relay (control characters removed); with
    /// typed-ahead input that can't be discarded it asks for a code, which a
    /// "y" does not answer.
    #[test]
    fn the_relay_question_names_the_host_and_can_need_a_code() {
        let plain = relay_question("other.exa\u{1b}mple", None);
        assert!(
            plain.contains("other.example") && plain.contains("[y/N]"),
            "{plain}"
        );
        assert!(!plain.contains('\u{1b}'), "{plain:?}");
        let coded = relay_question("other.example", Some("4321"));
        assert!(coded.contains("Type 4321"), "{coded}");
        assert!(!crate::own_confirm::own_confirmed("y", Some("4321")));
        assert!(crate::own_confirm::own_confirmed("4321\n", Some("4321")));
    }
}
