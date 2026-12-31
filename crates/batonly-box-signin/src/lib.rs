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
//! the X0 [`BoxLauncher`](x0_stub::BoxLauncher) guard, so a release build with
//! no real box refuses to run. A future subscription mode can plug its own
//! upstream without changing the folder, lock or state rules.
//!
//! Refresh, sign-out and the expiry helper share one writer lock with a
//! lease record: only one mutation runs at a time, across threads and across
//! processes, and the lease is removed when the writer ends.

mod folder;
mod fs_util;
mod lock;
mod manager;
mod meta;
pub mod provider;
pub mod upstream;
pub mod x0_stub;

pub use folder::{SharingFolder, SharingSignInHome};
pub use manager::{
    BoxSignIn, BoxSignInConfig, Clock, RefreshOutcome, SignInReport, SignInStatus, SystemClock,
};
pub use provider::{FileSignInProvider, ProviderState, SignInProvider};
pub use upstream::{BoxedUpstream, RefreshReport, SignInUpstream, UpstreamContext};
pub use x0_stub::{Agent, SignInStart};

/// Errors from managing a sharing sign-in folder.
#[derive(Debug, thiserror::Error)]
pub enum SignInError {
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
    Box(String),
    /// Another writer holds the lock.
    #[error("sign-in folder is busy")]
    Busy,
    /// The folder has no usable sign-in.
    #[error("not signed in")]
    NotSignedIn,
}

impl From<x0_stub::BoxError> for SignInError {
    fn from(error: x0_stub::BoxError) -> Self {
        Self::Box(error.to_string())
    }
}
