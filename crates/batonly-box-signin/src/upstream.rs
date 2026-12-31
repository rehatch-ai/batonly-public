//! Pluggable execution boundary for one-time sign-in and refresh.
//!
//! The default [`BoxedUpstream`] runs the agent inside a box through the
//! shared [`batonly_sandbox::boxed::BoxLauncher`] interface. A future
//! subscription mode can plug a different upstream that talks to its own
//! subscription flow; the manager's folder, lock and state rules do not
//! change.

use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use batonly_sandbox::boxed::{BoxLauncher, BoxLimits};
use serde::{Deserialize, Serialize};

use crate::{ProviderState, SignInError, SignInProvider, SignInStart};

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

/// Runs sign-in and refresh inside a box through the shared box launcher.
///
/// A build with no real box refuses to run, and a test fake is accepted only
/// in debug/test builds by the shared box crate.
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
        let agent = ctx.provider.agent();
        let friend_folder = ctx.work.to_path_buf();
        let settings_home = ctx.home.to_path_buf();
        let future = self
            .launcher
            .launch(&agent, &friend_folder, &settings_home, self.limits);
        block_on(future)?.map_err(SignInError::from)?;
        Ok(())
    }
}

fn block_on<F: Future>(future: F) -> Result<F::Output, SignInError> {
    let mut cx = Context::from_waker(Waker::noop());
    let mut future = std::pin::pin!(future);
    if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
        return Ok(output);
    }
    if tokio::runtime::Handle::try_current().is_ok() {
        return Err(SignInError::Upstream(
            "the box launcher did not finish immediately inside an async runtime".into(),
        ));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| SignInError::Upstream(format!("box runtime failed: {e}")))?;
    Ok(runtime.block_on(future))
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
