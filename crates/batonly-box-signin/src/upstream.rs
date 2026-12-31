//! Pluggable execution boundary for one-time sign-in and refresh.
//!
//! The default [`BoxedUpstream`] runs the agent inside a box through the X0
//! launcher guard. A future subscription mode can plug a different upstream
//! that talks to its own subscription flow; the manager's folder, lock and
//! state rules do not change.

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::x0_stub::{BoxLaunch, BoxLauncher, BoxLimits, SignInStart, launch_agent};
use crate::{ProviderState, SignInError, SignInProvider};

/// The inputs an upstream needs for one sign-in or refresh action.
pub struct UpstreamContext<'a> {
    /// The provider whose folder is used.
    pub provider: &'a dyn SignInProvider,
    /// The sharing settings home handed to the box.
    pub home: &'a Path,
    /// An empty scratch folder handed to the box as its friend folder.
    pub work: &'a Path,
    /// The friend this folder belongs to.
    pub friend_id: &'a str,
}

/// Metadata returned after a refresh, never a token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshReport {
    /// Account label, if the provider has one.
    pub account: Option<String>,
    /// New expiry timestamp from the upstream, if it sets one.
    pub expires_at_ms: Option<u64>,
}

/// Starts one-time sign-in and refreshes the sign-in.
pub trait SignInUpstream: Send + Sync {
    /// Starts a one-time sign-in attempt.
    ///
    /// # Errors
    /// Returns [`SignInError`] when the attempt cannot start.
    fn start_sign_in(&self, ctx: &UpstreamContext<'_>) -> Result<SignInStart, SignInError>;

    /// Refreshes an expired sign-in and returns only metadata.
    ///
    /// # Errors
    /// Returns [`SignInError`] when the refresh fails.
    fn refresh(&self, ctx: &UpstreamContext<'_>) -> Result<RefreshReport, SignInError>;
}

/// Runs sign-in and refresh inside a box through the X0 launcher guard.
///
/// A release build with no real box refuses to run, and a test fake is
/// accepted only in debug/test builds.
pub struct BoxedUpstream {
    launcher: Arc<dyn BoxLauncher>,
    limits: BoxLimits,
}

impl BoxedUpstream {
    /// Builds a boxed upstream on one launcher.
    #[must_use]
    pub fn new(launcher: Arc<dyn BoxLauncher>, limits: BoxLimits) -> Self {
        Self { launcher, limits }
    }

    fn launch(&self, ctx: &UpstreamContext<'_>) -> Result<(), SignInError> {
        ctx.provider.prepare(ctx.home)?;
        let request = BoxLaunch::new(
            ctx.provider.agent(),
            ctx.work.to_path_buf(),
            ctx.home.to_path_buf(),
            self.limits.clone(),
        );
        launch_agent(self.launcher.as_ref(), &request)?;
        Ok(())
    }
}

impl SignInUpstream for BoxedUpstream {
    fn start_sign_in(&self, ctx: &UpstreamContext<'_>) -> Result<SignInStart, SignInError> {
        self.launch(ctx)?;
        Ok(SignInStart {
            url: ctx.provider.sign_in_url(),
        })
    }

    fn refresh(&self, ctx: &UpstreamContext<'_>) -> Result<RefreshReport, SignInError> {
        self.launch(ctx)?;
        match ctx.provider.probe(ctx.home)? {
            ProviderState::SignedIn {
                account,
                expires_at_ms,
            } => Ok(RefreshReport {
                account,
                expires_at_ms,
            }),
            ProviderState::SignedOut => Err(SignInError::Upstream(
                "the boxed refresh finished without a signed-in folder".into(),
            )),
        }
    }
}
