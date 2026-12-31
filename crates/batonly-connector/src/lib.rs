//! Batonly connector library: the core of the daemon on B's machine.
//!
//! Policy (#13):
//! - [`policy`]: grant admission, approvals and follow-up checks.
//! - [`revocation`]: grant changes and revocation as an ordered action plan.
//! - [`audit`]: the append-only, hash-chained audit log per grant.
//! - [`lockdown`]: the shared-profile tool check the runtime adapters run
//!   before serving an agent (#72, #73).
//! - [`sharing`]: one requester per shared agent unless B opts in (#283).
//! - [`disclosure`]: the shared agent's rule against handing over its
//!   skill text, and the audit flag for extraction-like requests (#424).
//! - [`shared_skills`]: the skills B approves for the shared agent in
//!   Modes 1 and 2 (#427).
//!
//! Connector core (#14):
//! - [`runtime`]: the [`runtime::RuntimeAdapter`] trait each runtime
//!   implements, and [`runtime::fake::FakeAdapter`] for tests.
//! - [`store`]: the durable task store (SQLite).
//! - [`passthrough`]: allowlist rebuilding of A2A messages both ways, and
//!   the inline size limit.
//! - [`orchestrator`]: the A2A server A talks to; drives the adapter.
//! - [`outbox`], [`blob`]: boundaries to the envelope and relay side (#10,
//!   #11) and the blob store (#12), with in-memory implementations.
//!
//! The daemon (#14 wiring):
//! - [`daemon`]: `batonly connector run`: identity and peers from the data
//!   directory, the relay connection, sealed envelopes in and out, grants
//!   and Agent Cards, and the orchestrator over the configured runtime.
//! - `control` (crate-private): the control socket (Unix) or named pipe
//!   (Windows) B's app and CLI reach the running connector through (#387).
//!
//! Instances (#425, B side; library only, not wired into the daemon yet):
//! - [`instances`]: per-requester copies of the shared agent: the requester
//!   key, the instance store, lifecycle and sweep, on a runtime trait.
//!
//! Mode 3 (#22, B side):
//! - [`mode3`]: the connector-owned SSH client: the master, the
//!   `batonly-ssh` wrapper, the `tunnel attach` end.
//!
//! The tray UI lives elsewhere.

// Unit tests open SQLite files of their own directly; the product code opens
// a file by its path only through `sqlite_open` or with a reasoned allow (the
// crate's `clippy.toml`, #1337).
#![cfg_attr(test, allow(clippy::disallowed_methods))]

// `test-util` holds the fake runtime and test hooks for this crate's own
// tests and the CLI's. It is never on in a release build (#359): a build with
// it and without debug assertions does not compile, however the feature got
// in (a manifest, `--features`, `--all-features`, feature unification).
#[cfg(all(feature = "test-util", not(debug_assertions)))]
compile_error!(
    "the `test-util` feature of batonly-connector is for tests: never in a release build (#359)"
);

pub mod approval_view;
pub mod audit;
pub mod blob;
pub mod box_live;
pub mod box_paths;
pub mod box_runtime;
pub mod box_probe;
pub mod box_skills;
pub mod box_task_control;
pub mod cards;
pub mod clock;
pub mod config_backup;
#[cfg(any(unix, windows))]
pub(crate) mod control;
#[cfg(any(unix, windows))]
pub mod control_client;
pub mod daemon;
pub mod disclosure;
pub mod discovery;
pub mod friend_folder;
pub mod friends_key;
pub mod identity_handle;
pub mod ids;
pub mod instances;
pub mod invites;
pub mod lockdown;
#[cfg(any(unix, windows))]
pub mod lookup;
pub mod mode2;
pub mod mode3;
pub mod neutral_path;
pub mod notices;
pub mod orchestrator;
pub mod outbox;
pub mod owner_region;
pub mod owner_skills;
pub mod owner_window;
pub mod passthrough;
pub mod policy;
pub mod redact;
pub(crate) mod reply_check;
pub mod revocation;
pub mod runtime;
pub mod service;
pub mod shared_skills;
pub mod sharing;
pub mod sharing_icon;
pub(crate) mod sqlite_open;
pub mod starter;
pub mod starter_key;
pub mod store;
pub mod terms;
pub mod version_words;
