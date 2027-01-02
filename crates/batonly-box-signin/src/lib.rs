//! Sharing-only sign-in folders for boxed agents.
//!
//! Each agent and friend gets its own folder under a sharing root, separate
//! from the owner's real settings and sign-in. Batonly manages the folder,
//! its lock and its small metadata file, but never reads, copies or stores the
//! sign-in value itself. The provider reports signed-in state and an expiry
//! timestamp; the sign-in files stay inside the sharing folder.
//!
//! The one-time sign-in and the refresh both run through a pluggable
//! [`SignInUpstream`]. The default [`BoxedUpstream`] launches a box through
//! the shared [`batonly_sandbox::boxed::BoxLauncher`] interface, so a build
//! with no real box refuses to run. A future subscription mode can plug its
//! own upstream without changing the folder, lock or state rules.
//!
//! Refresh, sign-out and the expiry helper share one writer lock with a
//! lease record: only one mutation runs at a time, across threads and across
//! processes, and the lease is removed when the writer ends.
//!
//! [`BoxSignIn`] implements the shared [`batonly_sandbox::boxed::SignIn`]
//! interface as well as its own richer state report.

mod folder;
mod fs_util;
mod lock;
mod manager;
mod meta;
pub mod provider;
pub mod upstream;

use serde::{Deserialize, Serialize};

pub use batonly_sandbox::boxed::SignInState;
pub use folder::{SharingFolder, SharingSignInHome};
pub use manager::{
    BoxSignIn, BoxSignInConfig, Clock, RefreshOutcome, SignInReport, SignInStatus, SystemClock,
};
pub use provider::{FileSignInProvider, ProviderState, SignInProvider};
pub use upstream::{
    BoxedUpstream, DEFAULT_SIGN_IN_TIMEOUT, RefreshReport, SignInUpstream, UpstreamContext,
};

/// A started one-time sign-in attempt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignInStart {
    /// URL the owner opens to finish signing in.
    pub url: String,
}

/// Errors from managing a sharing sign-in folder.
#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    /// The interactive sign-in ended without credentials.
    #[error("sign-in was canceled")]
    Canceled,
    /// The interactive sign-in exceeded its time limit.
    #[error("sign-in timed out")]
    TimedOut,
    /// A path, id or setting was refused before changing anything.
    #[error("invalid sign-in setting: {0}")]
    Invalid(String),
    /// A local file operation failed.
    #[error("sign-in folder I/O: {0}")]
    Io(#[from] std::io::Error),
    /// The provider failed or returned an invalid state.
    #[error("sign-in provider failed: {0}")]
    Provider(String),
    /// The upstream failed while starting or refreshing sign-in.
    #[error("sign-in upstream failed: {0}")]
    Upstream(String),
    /// The box guard refused or the box backend failed.
    #[error("box refused: {0}")]
    Box(#[from] batonly_sandbox::boxed::BoxError),
    /// Another writer holds the lock.
    #[error("sign-in folder is busy")]
    Busy,
    /// The folder has no usable sign-in.
    #[error("not signed in")]
    NotSignedIn,
}
