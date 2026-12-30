//! Where invite records are kept (invite.md § The invite link; N4).
//!
//! - **The record** (everything but the secret) is one owner-only file,
//!   `<data dir>/invites/<id>.json`, in an owner-only folder, written to a
//!   temporary file and renamed.
//! - **The secret** is in the data directory's key store (the OS key store,
//!   or the owner-only key files where it falls back), entry
//!   `invite-<id>`, like the device's own keys ([key-storage.md]).
//! - **Order.** The record is written before the secret and deleted after
//!   it (the secret first, overwritten where the store keeps it in a file),
//!   so there is never a secret without its record to find and delete it.
//! - **One writer at a time.** Every change happens under the folder's
//!   lock file, so the connector and another process on the same data
//!   directory never write over each other.
//!
//! Nothing here logs, and no error text carries a secret, a link or a
//! relay token.
//!
//! [key-storage.md]: ../../../../docs/dev/key-storage.md

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use batonly_core::crypto::{EncKeyStatement, KeyStore};
use batonly_core::pairing::invite::{InviteLink, relay_token};
use batonly_core::pairing::{PairingSecret, proof_matches};
use batonly_core::types::{DeviceId, Timestamp};
use batonly_relay_client::device_dir::{self, LockGuard};
use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

use super::record::{InviteRecord, RECORD_V, State, StateError, Withdrawal};
use super::{name, six_words};

/// The folder of the records, under the data directory.
pub const DIR: &str = "invites";
/// The lock file of the folder.
const LOCK_FILE: &str = ".lock";
/// The prefix of a secret's key-store entry.
const SECRET_PREFIX: &str = "invite-";
/// How long a change waits for the folder's lock.
const LOCK_WAIT: Duration = Duration::from_secs(5);
/// Between two tries for the lock.
const LOCK_GAP: Duration = Duration::from_millis(25);

/// Why the store could not do what was asked. No text carries a secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// A file or the key store failed.
    #[error("the invite links could not be read or saved: {0}")]
    Io(String),
    /// The folder's lock stayed taken.
    #[error("the invite links are busy; try again in a moment")]
    Busy,
    /// No record by that ID.
    #[error("there is no such invite link on this computer")]
    NotFound,
    /// The record is there but its state does not allow the change.
    #[error(transparent)]
    State(#[from] StateError),
}

fn io(e: impl std::fmt::Display) -> StoreError {
    StoreError::Io(e.to_string())
}

/// The invite records of one data directory.
#[derive(Clone)]
pub struct InviteStore {
    dir: PathBuf,
    keys: Arc<dyn KeyStore>,
}

impl std::fmt::Debug for InviteStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InviteStore")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

/// What [`InviteStore::sweep`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Swept {
    /// Records past keeping, deleted with their secrets.
    pub expired: usize,
    /// Files that were not a record, deleted with the secret their name
    /// points to.
    pub damaged: usize,
}

impl InviteStore {
    /// The store of `data_dir`, its folder made owner-only (created if
    /// missing), secrets in `keys`.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`]: the folder could not be made private.
    pub fn open(data_dir: &Path, keys: Arc<dyn KeyStore>) -> Result<Self, StoreError> {
        let dir = data_dir.join(DIR);
        device_dir::private_dir(&dir).map_err(io)?;
        Ok(Self { dir, keys })
    }

    /// The folder.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn lock(&self) -> Result<LockGuard, StoreError> {
        let p = self.dir.join(LOCK_FILE);
        let until = Instant::now() + LOCK_WAIT;
        loop {
            if let Some(g) = device_dir::lock_file(&p).map_err(io)? {
                return Ok(g);
            }
            if Instant::now() >= until {
                return Err(StoreError::Busy);
            }
            std::thread::sleep(LOCK_GAP);
        }
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    fn entry(id: &str) -> String {
        format!("{SECRET_PREFIX}{id}")
    }

    /// The IDs of the record files present (damaged ones included).
    fn ids(&self) -> Result<Vec<String>, StoreError> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(&self.dir).map_err(io)? {
            let e = e.map_err(io)?;
            let n = e.file_name();
            let Some(n) = n.to_str() else { continue };
            if let Some(id) = n.strip_suffix(".json")
                && id_ok(id)
            {
                out.push(id.to_owned());
            }
        }
        out.sort();
        Ok(out)
    }

    /// The record `id`: `Ok(None)` when there is none, `Err` when its file
    /// is damaged or unreadable.
    fn read(&self, id: &str) -> Result<Option<InviteRecord>, StoreError> {
        let text = match std::fs::read_to_string(self.path(id)) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io(e)),
        };
        let r: InviteRecord =
            serde_json::from_str(&text).map_err(|_| io("an invite record is damaged"))?;
        if r.v != RECORD_V || r.id != id {
            return Err(io("an invite record is damaged"));
        }
        Ok(Some(r))
    }

    fn write(&self, r: &InviteRecord) -> Result<(), StoreError> {
        let text = serde_json::to_string(r).map_err(io)?;
        write_private(&self.path(&r.id), &text)
    }

    /// Delete `id`'s secret (overwritten first where it is a file), then
    /// its record.
    fn delete(&self, id: &str) -> Result<(), StoreError> {
        self.keys.shred(&Self::entry(id)).map_err(io)?;
        match std::fs::remove_file(self.path(id)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io(e)),
        }
    }

    fn records_unlocked(&self) -> Result<Vec<InviteRecord>, StoreError> {
        Ok(self
            .ids()?
            .iter()
            .filter_map(|id| self.read(id).ok().flatten())
            .collect())
    }

    /// Every record that can be read, in ID order.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`]: the folder cannot be read.
    pub fn records(&self) -> Result<Vec<InviteRecord>, StoreError> {
        self.records_unlocked()
    }

    /// Every record that can be read, in ID order, given to `f` while the
    /// folder's lock is held: no record can change between the read and
    /// what `f` decides or writes from it.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`]: the folder cannot be read.
    /// [`StoreError::Busy`]: the lock could not be taken.
    pub fn with_records<T>(&self, f: impl FnOnce(&[InviteRecord]) -> T) -> Result<T, StoreError> {
        let _g = self.lock()?;
        let records = self.records_unlocked()?;
        Ok(f(&records))
    }

    /// The record `id`.
    ///
    /// # Errors
    ///
    /// [`StoreError::NotFound`], [`StoreError::Io`].
    pub fn get(&self, id: &str) -> Result<InviteRecord, StoreError> {
        if !id_ok(id) {
            return Err(StoreError::NotFound);
        }
        self.read(id)?.ok_or(StoreError::NotFound)
    }

    /// Keep a new link: its record (*opening*), then its secret. Durable
    /// before anything is sent (invite.md § Steps, 1).
    ///
    /// # Errors
    ///
    /// [`StoreError`]; nothing is kept then.
    pub fn create(
        &self,
        link: &InviteLink,
        enc_key: &EncKeyStatement,
        made_at: Timestamp,
    ) -> Result<InviteRecord, StoreError> {
        let id = new_id().map_err(io)?;
        let r = InviteRecord {
            v: RECORD_V,
            id: id.clone(),
            handshake: batonly_core::pairing::invite::HANDSHAKE,
            made_at,
            expires_at: link.expires_at,
            relay: link.relay.clone(),
            device_id: link.device_id.clone(),
            enc_key: enc_key.clone(),
            name: link.name.clone(),
            state: State::Opening,
            holder: None,
            holder_removed: false,
            handed_out: false,
            handed_out_at: None,
            holder_kind: None,
            holder_admitted: false,
            relay_closed_at: None,
        };
        let _g = self.lock()?;
        self.write(&r)?;
        if let Err(e) = self.keys.put(&Self::entry(&id), link.secret.as_bytes()) {
            let _ = self.delete(&id);
            return Err(io(e));
        }
        Ok(r)
    }

    /// Change record `id` with `f` under the lock and save it.
    ///
    /// # Errors
    ///
    /// [`StoreError::NotFound`], [`StoreError::State`] (nothing saved),
    /// [`StoreError::Io`].
    pub fn update<T>(
        &self,
        id: &str,
        f: impl FnOnce(&mut InviteRecord) -> Result<T, StateError>,
    ) -> Result<T, StoreError> {
        if !id_ok(id) {
            return Err(StoreError::NotFound);
        }
        let _g = self.lock()?;
        let mut r = self.read(id)?.ok_or(StoreError::NotFound)?;
        let out = f(&mut r)?;
        self.write(&r)?;
        Ok(out)
    }

    /// Delete record `id` and its secret: a link that was never handed out
    /// (the relay refused it, or nobody took it), or one past keeping.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`], [`StoreError::Busy`].
    pub fn discard(&self, id: &str) -> Result<(), StoreError> {
        if !id_ok(id) {
            return Err(StoreError::NotFound);
        }
        let _g = self.lock()?;
        self.delete(id)
    }

    /// Record `id`'s link, built from the record and its secret. It carries
    /// the secret: hand it only to the owner.
    ///
    /// # Errors
    ///
    /// [`StoreError::NotFound`] (also when the secret is gone),
    /// [`StoreError::Io`].
    pub fn link(&self, id: &str) -> Result<InviteLink, StoreError> {
        let r = self.get(id)?;
        let secret = self.secret(id)?.ok_or(StoreError::NotFound)?;
        InviteLink::with_secret(
            &r.relay,
            r.device_id.clone(),
            enc_pk_of(&r.enc_key)?,
            secret,
            r.expires_at,
            r.name.clone(),
            Vec::new(),
        )
        .map_err(io)
    }

    fn secret(&self, id: &str) -> Result<Option<PairingSecret>, StoreError> {
        let Some(bytes) = self.keys.get(&Self::entry(id)).map_err(io)? else {
            return Ok(None);
        };
        let b: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| io("an invite secret is damaged"))?;
        Ok(Some(PairingSecret::from_bytes(b)))
    }

    /// The record whose relay token is `token` (base64url, as an
    /// `invite.request` carries it), compared in constant time; for
    /// [`super::judge`] (C8) and C13 (invite.md § Receiving a request, check 2).
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`].
    pub fn find_by_token(&self, token: &str) -> Result<Option<InviteRecord>, StoreError> {
        for r in self.records()? {
            if let Some(s) = self.secret(&r.id)?
                && proof_matches(relay_token(&s).as_bytes(), token)
            {
                return Ok(Some(r));
            }
        }
        Ok(None)
    }

    /// The record of the link whose reference is `link_ref`
    /// ([`super::link_ref`], what the terminal sends for a pasted link),
    /// compared in constant time.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`].
    pub fn find_by_ref(&self, link_ref: &str) -> Result<Option<InviteRecord>, StoreError> {
        for r in self.records()? {
            if let Some(s) = self.secret(&r.id)?
                && super::link_ref_of(&s)
                    .as_bytes()
                    .ct_eq(link_ref.as_bytes())
                    .into()
            {
                return Ok(Some(r));
            }
        }
        Ok(None)
    }

    /// Withdraw record `id` (invite.md § How a link ends before its time).
    /// `Ok(false)`: it was withdrawn already.
    ///
    /// # Errors
    ///
    /// [`StoreError::NotFound`], [`StoreError::Io`].
    pub fn withdraw(&self, id: &str, how: Withdrawal) -> Result<bool, StoreError> {
        self.update(id, |r| {
            let was = r.state == State::Withdrawn;
            r.withdraw(how);
            Ok(!was)
        })
    }

    /// Withdraw every link ("Remove everyone's access", C52, with
    /// [`Withdrawal::HolderRemoved`]; the terminal's stop of all links,
    /// with [`Withdrawal::LinkOnly`]). A record whose file is damaged
    /// cannot be answered on anyway, and is deleted with its secret.
    /// Returns how many links that still worked at `now` (handed out, not
    /// run out, not withdrawn) were stopped.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`], [`StoreError::Busy`].
    pub fn withdraw_all(&self, how: Withdrawal, now: Timestamp) -> Result<usize, StoreError> {
        let _g = self.lock()?;
        let mut n = 0;
        for id in self.ids()? {
            match self.read(&id) {
                Ok(Some(mut r)) => {
                    let counts = r.live_at(now)
                        && matches!(r.state, State::Open | State::Held | State::Spent);
                    let before = r.clone();
                    r.withdraw(how);
                    if r != before {
                        self.write(&r)?;
                    }
                    n += usize::from(counts);
                }
                Ok(_) => {}
                Err(_) => self.delete(&id)?,
            }
        }
        Ok(n)
    }

    /// The links whose relay token is to be closed at `now`
    /// ([`InviteRecord::close_due`], C82): each one's ID and the relay it
    /// names. A damaged record is left to the sweep.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`].
    pub fn closes_due(&self, now: Timestamp) -> Result<Vec<(String, String)>, StoreError> {
        Ok(self
            .records()?
            .into_iter()
            .filter(|r| r.close_due(now))
            .map(|r| (r.id, r.relay))
            .collect())
    }

    /// The relay token (base64url) of link `id`, from its secret, for its
    /// `pair.close`.
    ///
    /// # Errors
    ///
    /// [`StoreError::NotFound`] (no record or no secret), [`StoreError::Io`].
    pub fn relay_token(&self, id: &str) -> Result<Zeroizing<String>, StoreError> {
        Ok(Zeroizing::new(self.link(id)?.relay_token().to_b64u()))
    }

    /// The relay closed link `id`'s token at `now`: it is never closed
    /// again.
    ///
    /// # Errors
    ///
    /// [`StoreError::NotFound`], [`StoreError::Io`], [`StoreError::Busy`].
    pub fn mark_relay_closed(&self, id: &str, now: Timestamp) -> Result<(), StoreError> {
        self.update(id, |r| {
            r.relay_closed_at = Some(now);
            Ok(())
        })
    }

    /// The links `device` holds (*held* or *spent*), or held when the link
    /// alone was stopped and it stayed in: the links that let it in.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`].
    pub fn held_by(&self, device: &DeviceId) -> Result<Vec<InviteRecord>, StoreError> {
        Ok(self
            .records()?
            .into_iter()
            .filter(|r| r.holder.as_ref() == Some(device) && !r.holder_removed)
            .collect())
    }

    /// The owner removed `device` (every removal path: "Remove", `batonly
    /// pair remove`, `peer.remove`, the device's own `pair.remove`, a key
    /// change that forgets its old key): every link it holds is withdrawn
    /// with [`Withdrawal::HolderRemoved`], so it is answered `removed` on
    /// that link and never let in on it again. Returns how many changed.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`], [`StoreError::Busy`].
    pub fn withdraw_held_by(&self, device: &DeviceId) -> Result<usize, StoreError> {
        let _g = self.lock()?;
        let mut n = 0;
        for id in self.ids()? {
            if let Ok(Some(mut r)) = self.read(&id)
                && r.holder.as_ref() == Some(device)
                && !r.holder_removed
            {
                r.withdraw(Withdrawal::HolderRemoved);
                self.write(&r)?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// `device` passed a card (invite.md § What counts as passing a card):
    /// every link it holds becomes *spent*. Returns how many changed.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`], [`StoreError::Busy`].
    pub fn card_passed_by(&self, device: &DeviceId) -> Result<usize, StoreError> {
        let _g = self.lock()?;
        let mut n = 0;
        for id in self.ids()? {
            if let Ok(Some(mut r)) = self.read(&id)
                && r.state == State::Held
                && r.holder.as_ref() == Some(device)
            {
                r.card_passed(device)?;
                self.write(&r)?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// Delete every record past keeping at `now` (`clock_slack` after its
    /// `expires_at`), the secret first, and every damaged record file.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`], [`StoreError::Busy`].
    pub fn sweep(&self, now: Timestamp) -> Result<Swept, StoreError> {
        self.sweep_keeping(now, |_| false)
    }

    /// [`Self::sweep`], keeping a record past keeping while `keep` says so
    /// (the connector keeps one whose holder's admission was never
    /// finished, until it is undone: C13, Randy's review).
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`], [`StoreError::Busy`].
    pub fn sweep_keeping(
        &self,
        now: Timestamp,
        keep: impl Fn(&InviteRecord) -> bool,
    ) -> Result<Swept, StoreError> {
        let _g = self.lock()?;
        let mut out = Swept::default();
        for id in self.ids()? {
            match self.read(&id) {
                Ok(Some(r)) if r.due_for_deletion(now) && !keep(&r) => {
                    self.delete(&id)?;
                    out.expired += 1;
                }
                Ok(_) => {}
                Err(_) => {
                    self.delete(&id)?;
                    out.damaged += 1;
                }
            }
        }
        Ok(out)
    }

    /// Withdraw every link that was never handed out and is not withdrawn
    /// yet: one still *opening* (its relay token may or may not be open),
    /// and one made but not taken before a stop or crash. Nobody holds such
    /// a link, so it never works again; it is withdrawn rather than deleted
    /// so that its relay token is closed ([`InviteRecord::close_due`], C82)
    /// and its place among the relay's live invite tokens freed (deleted,
    /// it would hold that place until it ran out); the sweep deletes it
    /// after its time. Run at the connector's start. Returns how many.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`], [`StoreError::Busy`].
    pub fn withdraw_never_handed_out(&self) -> Result<usize, StoreError> {
        let _g = self.lock()?;
        let mut n = 0;
        for id in self.ids()? {
            if let Ok(Some(mut r)) = self.read(&id)
                && r.state != State::Withdrawn
                && (r.state == State::Opening || !r.handed_out)
            {
                r.withdraw(Withdrawal::LinkOnly);
                self.write(&r)?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// The links that still work at `now` (not withdrawn, not spent, not
    /// expired, handed out or ready to be).
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`].
    pub fn live(&self, now: Timestamp) -> Result<usize, StoreError> {
        Ok(self
            .records()?
            .iter()
            .filter(|r| r.live_at(now) && matches!(r.state, State::Open | State::Held))
            .count())
    }

    /// The name a new link carries: the one the owner chose, else the
    /// computer's user's first name, else none ([`name`]).
    ///
    /// # Errors
    ///
    /// The chosen name's file is there and damaged.
    pub fn owner_name(&self) -> Result<Option<String>, StoreError> {
        Ok(self.owner_name_from()?.0)
    }

    /// [`Self::owner_name`] and where it comes from.
    ///
    /// # Errors
    ///
    /// As [`Self::owner_name`].
    pub fn owner_name_from(&self) -> Result<(Option<String>, NameFrom), StoreError> {
        self.owner_name_with(name::system_first_name)
    }

    /// [`Self::owner_name_from`] with the computer's first name given by
    /// `computer` (so each system's answer can be tried in tests).
    pub(super) fn owner_name_with(
        &self,
        computer: impl FnOnce() -> Option<String>,
    ) -> Result<(Option<String>, NameFrom), StoreError> {
        if let Some(n) = name::chosen(&self.dir).map_err(StoreError::Io)? {
            return Ok((Some(n), NameFrom::Chosen));
        }
        Ok(match computer() {
            Some(n) => (Some(n), NameFrom::Computer),
            None => (None, NameFrom::None),
        })
    }

    /// Whether "Always check new people with six words" is on (C15): the
    /// owner's answer, else off ([`six_words::DEFAULT`]). A file that is
    /// there and cannot be read counts as on, with why in the second value.
    #[must_use]
    pub fn six_words(&self) -> (bool, Option<String>) {
        six_words::read(&self.dir)
    }

    /// Turn the six-word check on or off. Turning it on also withdraws
    /// every invite link, link only ([`Withdrawal::LinkOnly`]): whoever a
    /// link let in stays in, and no one else gets in on one without the
    /// words. The switch is written first, so a link made meanwhile is
    /// either withdrawn here or sees the switch on and is not handed out
    /// (`invite.make` looks again after making it). Returns how many links
    /// that still worked were stopped.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`], [`StoreError::Busy`]. A failed withdrawal after
    /// the switch was written leaves it on, and the next `invite.make` is
    /// refused all the same.
    pub fn set_six_words(&self, on: bool, now: Timestamp) -> Result<usize, StoreError> {
        {
            let _g = self.lock()?;
            write_private(&self.dir.join(six_words::FILE), &six_words::text(on))?;
        }
        if on {
            self.withdraw_all(Withdrawal::LinkOnly, now)
        } else {
            Ok(0)
        }
    }

    /// Put `chosen` in place of the computer's name for links made from
    /// now on; `None` goes back to the computer's. Links already made keep
    /// their name.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] (also for a name a link may not carry,
    /// [`name::NAME_REFUSED`]).
    pub fn set_owner_name(&self, chosen: Option<&str>) -> Result<(), StoreError> {
        let _g = self.lock()?;
        let p = self.dir.join(name::CHOSEN_FILE);
        match chosen {
            Some(n) => {
                let n = n.trim();
                if !batonly_core::pairing::name_ok(n) {
                    return Err(StoreError::Io(name::NAME_REFUSED.to_owned()));
                }
                write_private(&p, &name::chosen_text(n))
            }
            None => match std::fs::remove_file(&p) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(io(e)),
            },
        }
    }
}

/// Where the owner's name comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameFrom {
    /// The owner chose it.
    Chosen,
    /// The computer's user's first name.
    Computer,
    /// There is none: the link carries no name.
    None,
}

impl NameFrom {
    /// The name a result uses.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chosen => "chosen",
            Self::Computer => "computer",
            Self::None => "none",
        }
    }
}

fn enc_pk_of(st: &EncKeyStatement) -> Result<[u8; 32], StoreError> {
    st.public_key()
        .map_err(|_| io("an invite record is damaged"))
}

/// A record ID: 32 lowercase hex digits.
fn id_ok(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn new_id() -> Result<String, batonly_core::crypto::CryptoError> {
    let b = batonly_core::crypto::random_bytes::<16>()?;
    Ok(b.iter().fold(String::with_capacity(32), |mut s, x| {
        use std::fmt::Write as _;
        let _ = write!(s, "{x:02x}");
        s
    }))
}

/// Write `text` to `path` owner-only: a new temporary file (never through
/// a link), flushed, then renamed over `path`.
fn write_private(path: &Path, text: &str) -> Result<(), StoreError> {
    use std::io::Write as _;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let suffix = new_id().map_err(io)?;
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", &suffix[..16]));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        o.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut f = o.open(&tmp).map_err(io)?;
    let written = f.write_all(text.as_bytes()).and_then(|()| f.sync_all());
    drop(f);
    let done = written.and_then(|()| std::fs::rename(&tmp, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done.map_err(io)
}

#[cfg(test)]
mod tests {
    use batonly_core::crypto::{DeviceIdentity, MemoryKeyStore};

    use super::*;

    const T0: i64 = 1_765_000_000_000;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_millis(T0).plus_seconds(secs)
    }

    struct Fx {
        tmp: tempfile::TempDir,
        keys: Arc<MemoryKeyStore>,
        store: InviteStore,
        id: DeviceIdentity,
    }

    fn fx() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let keys = Arc::new(MemoryKeyStore::default());
        let store = InviteStore::open(tmp.path(), keys.clone()).unwrap();
        let id = DeviceIdentity::generate(at(0)).unwrap();
        Fx {
            tmp,
            keys,
            store,
            id,
        }
    }

    impl Fx {
        fn make(&self, now: Timestamp) -> (InviteRecord, InviteLink) {
            let st = self.id.enc_keys.current_statement();
            let link = InviteLink::create(
                "wss://relay.batonly.ai/v1/ws",
                self.id.device.device_id(),
                st.public_key().unwrap(),
                Some("Sam".into()),
                vec![],
                now,
            )
            .unwrap();
            let r = self.store.create(&link, st, now).unwrap();
            (r, link)
        }
    }

    fn dev(n: u8) -> DeviceId {
        batonly_core::crypto::DeviceKey::from_seed(&[n; 32]).device_id()
    }

    #[test]
    fn a_link_is_kept_and_built_again_the_same() {
        let f = fx();
        let (r, link) = f.make(at(0));
        assert_eq!(r.state, State::Opening);
        // The secret is in the key store, not in the record's file.
        let text = std::fs::read_to_string(f.store.path(&r.id)).unwrap();
        assert!(!text.contains(link.secret.to_b64u().as_str()));
        assert!(!text.contains(&link.relay_token().to_b64u()));
        assert!(f.keys.get(&InviteStore::entry(&r.id)).unwrap().is_some());
        // The same link, from another store on the same directory and key
        // store (a restart).
        let again = InviteStore::open(f.tmp.path(), f.keys.clone()).unwrap();
        assert_eq!(
            again.link(&r.id).unwrap().to_link().as_str(),
            link.to_link().as_str()
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_folder_and_record_are_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let f = fx();
        let (r, _) = f.make(at(0));
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(f.store.dir()), 0o700);
        assert_eq!(mode(&f.store.path(&r.id)), 0o600);
    }

    #[test]
    fn found_by_its_token_and_by_its_reference_only() {
        let f = fx();
        let (r, link) = f.make(at(0));
        let (other, _) = f.make(at(0));
        let t = link.relay_token().to_b64u();
        assert_eq!(f.store.find_by_token(&t).unwrap().unwrap().id, r.id);
        // The six-word token of the same secret names nothing.
        let six = link.secret.relay_token().to_b64u();
        assert_eq!(f.store.find_by_token(&six).unwrap(), None);
        let rf = super::super::link_ref(&link.to_link()).unwrap();
        assert_eq!(f.store.find_by_ref(&rf).unwrap().unwrap().id, r.id);
        assert_ne!(f.store.find_by_ref(&rf).unwrap().unwrap().id, other.id);
        assert_eq!(f.store.find_by_ref("nothing").unwrap(), None);
    }

    #[test]
    fn withdraw_one_and_all() {
        let f = fx();
        let (a, _) = f.make(at(0));
        let (b, _) = f.make(at(0));
        let (c, _) = f.make(at(0));
        for id in [&a.id, &b.id, &c.id] {
            f.store.update(id, InviteRecord::opened).unwrap();
        }
        f.store.update(&b.id, |r| r.admit(&dev(1))).unwrap();
        assert_eq!(f.store.live(at(1)).unwrap(), 3);
        assert!(f.store.withdraw(&a.id, Withdrawal::LinkOnly).unwrap());
        assert!(!f.store.withdraw(&a.id, Withdrawal::LinkOnly).unwrap());
        assert_eq!(f.store.live(at(1)).unwrap(), 2);
        assert_eq!(
            f.store.withdraw_all(Withdrawal::LinkOnly, at(1)).unwrap(),
            2
        );
        assert_eq!(f.store.live(at(1)).unwrap(), 0);
        // Stopped alone, b keeps its holder in; removing it ("Remove
        // everyone's access") marks it removed.
        let b_id = b.id.clone();
        let b = f.store.get(&b_id).unwrap();
        assert_eq!(b.holder, Some(dev(1)));
        assert_eq!(b.state, State::Withdrawn);
        assert!(!b.holder_removed);
        assert_eq!(
            f.store
                .withdraw_all(Withdrawal::HolderRemoved, at(1))
                .unwrap(),
            0
        );
        assert!(f.store.get(&b_id).unwrap().holder_removed);
        assert!(!f.store.get(&a.id).unwrap().holder_removed);
        assert_eq!(
            f.store
                .withdraw("0123456789abcdef0123456789abcdef", Withdrawal::LinkOnly),
            Err(StoreError::NotFound)
        );
    }

    #[test]
    fn the_sweep_deletes_the_secret_then_the_record_after_the_slack() {
        let f = fx();
        let (r, _) = f.make(at(0));
        let end = batonly_core::pairing::invite::LIFETIME_SECS;
        assert_eq!(f.store.sweep(at(end + 299)).unwrap(), Swept::default());
        assert!(f.store.get(&r.id).is_ok());
        let s = f.store.sweep(at(end + 300)).unwrap();
        assert_eq!(s.expired, 1);
        assert_eq!(f.store.get(&r.id), Err(StoreError::NotFound));
        assert!(f.keys.get(&InviteStore::entry(&r.id)).unwrap().is_none());
    }

    #[test]
    fn a_damaged_record_is_deleted_with_its_secret() {
        let f = fx();
        let (r, _) = f.make(at(0));
        std::fs::write(f.store.path(&r.id), "{").unwrap();
        assert_eq!(f.store.records().unwrap(), Vec::new());
        let s = f.store.sweep(at(1)).unwrap();
        assert_eq!(s.damaged, 1);
        assert!(f.keys.get(&InviteStore::entry(&r.id)).unwrap().is_none());
    }

    /// C82: a link never handed out is withdrawn at the start, not deleted,
    /// so its relay token is closed; the sweep deletes it after its time.
    #[test]
    fn links_never_handed_out_are_withdrawn_at_start() {
        let f = fx();
        let (a, _) = f.make(at(0));
        let (b, _) = f.make(at(0));
        let (c, _) = f.make(at(0));
        f.store.update(&b.id, InviteRecord::opened).unwrap();
        f.store
            .update(&b.id, |r| {
                r.handed_out = true;
                Ok(())
            })
            .unwrap();
        // Opened, never handed out: nobody holds it either.
        f.store.update(&c.id, InviteRecord::opened).unwrap();
        assert_eq!(f.store.withdraw_never_handed_out().unwrap(), 2);
        for id in [&a.id, &c.id] {
            let rec = f.store.get(id).unwrap();
            assert_eq!(rec.state, State::Withdrawn);
            assert!(rec.close_due(at(0)), "{id}");
            assert!(
                f.store.relay_token(id).is_ok(),
                "{id}: the secret is kept for the close"
            );
        }
        assert_eq!(f.store.get(&b.id).unwrap().state, State::Open);
        // Once withdrawn, a later start changes nothing.
        assert_eq!(f.store.withdraw_never_handed_out().unwrap(), 0);
        // The sweep deletes them after their time, secret first.
        f.store
            .sweep(at(batonly_core::pairing::invite::LIFETIME_SECS + 300))
            .unwrap();
        assert_eq!(f.store.get(&a.id), Err(StoreError::NotFound));
        assert!(f.keys.get(&InviteStore::entry(&a.id)).unwrap().is_none());
    }

    #[test]
    fn a_bad_id_names_nothing() {
        let f = fx();
        for id in ["", "../x", "ABCDEF0123456789ABCDEF0123456789", "x.json"] {
            assert_eq!(f.store.get(id), Err(StoreError::NotFound), "{id}");
            assert_eq!(f.store.discard(id), Err(StoreError::NotFound), "{id}");
        }
    }

    #[test]
    fn the_six_word_check_on_stops_every_link_and_keeps_who_is_in() {
        let f = fx();
        assert_eq!(f.store.six_words(), (false, None));
        let (open, _) = f.make(at(0));
        let (held, _) = f.make(at(0));
        for id in [&open.id, &held.id] {
            f.store.update(id, InviteRecord::opened).unwrap();
        }
        f.store.update(&held.id, |r| r.admit(&dev(1))).unwrap();
        assert_eq!(f.store.set_six_words(true, at(1)).unwrap(), 2);
        assert_eq!(f.store.six_words(), (true, None));
        assert_eq!(f.store.get(&open.id).unwrap().state, State::Withdrawn);
        // The holder stays in: the link alone was stopped.
        let h = f.store.get(&held.id).unwrap();
        assert_eq!(h.state, State::Withdrawn);
        assert!(!h.holder_removed);
        assert_eq!(f.store.held_by(&dev(1)).unwrap().len(), 1);
        // Off withdraws nothing, and is kept across a restart.
        assert_eq!(f.store.set_six_words(false, at(2)).unwrap(), 0);
        let again = InviteStore::open(f.tmp.path(), f.keys.clone()).unwrap();
        assert_eq!(again.six_words(), (false, None));
        // The switch's file is not taken for a record.
        assert_eq!(again.records().unwrap().len(), 2);
    }

    #[test]
    fn the_owner_can_choose_a_name_and_go_back() {
        let f = fx();
        f.store.set_owner_name(Some("  Sammy ")).unwrap();
        assert_eq!(
            f.store.owner_name_from().unwrap(),
            (Some("Sammy".into()), NameFrom::Chosen)
        );
        assert!(f.store.set_owner_name(Some("")).is_err());
        assert!(f.store.set_owner_name(Some("\u{202E}x")).is_err());
        f.store.set_owner_name(None).unwrap();
        let (_, from) = f.store.owner_name_from().unwrap();
        assert_ne!(from, NameFrom::Chosen);
    }

    /// A name changed while a link is live changes nothing for that link.
    #[test]
    fn a_link_keeps_its_own_name() {
        let f = fx();
        let (r, _) = f.make(at(0));
        f.store.set_owner_name(Some("Other")).unwrap();
        assert_eq!(f.store.link(&r.id).unwrap().name.as_deref(), Some("Sam"));
    }

    /// Nothing the store says carries a secret.
    #[test]
    fn errors_say_nothing_of_the_secret() {
        let f = fx();
        let (r, link) = f.make(at(0));
        f.keys.put(&InviteStore::entry(&r.id), b"short").unwrap();
        let e = f.store.link(&r.id).unwrap_err().to_string();
        assert!(!e.contains(link.secret.to_b64u().as_str()));
        assert!(!e.contains(&r.id));
    }
}
