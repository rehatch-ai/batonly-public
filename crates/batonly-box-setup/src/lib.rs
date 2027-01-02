//! Owner setup once for boxed agents (Phase 3, slice X10).
//!
//! The owner sets sharing up one time: Batonly finds the installed agent,
//! the owner ticks one box accepting the approved sharing-step words, turns
//! on the skills friends may use (off by default; only switched-on skills are
//! copied), and completes the one-time sign-in. After that there is no work
//! per task: setup rechecks the recorded program without
//! reopening skills or sign-in while it remains eligible.
//!
//! **Sign-in stays in the sharing folder and box interfaces.** This crate
//! only reads the sign-in state and starts a sign-in through [`SignIn`]; it
//! never sees, reads, copies or stores a sign-in value. The same applies to
//! skills: [`SetupSkills`] lists them, changes a switch and builds the folder
//! holding only the switched-on skills.
//!
//! **Interfaces.** The agent finder, the shared X0 interfaces
//! (`batonly-sandbox::boxed`), the sharing sign-in folder (`batonly-box-signin`,
//! whose `BoxSignIn` implements the X0 `SignIn`) and the skills store
//! (`batonly-connector::box_skills`) are merged. [`SignInState`] and the names
//! of [`SignIn`] match X0's (`state`, `start`). This crate keeps the small
//! shapes behind [`AgentFinder`], [`SetupSkills`] and [`SignIn`] so the flow
//! and its tests stay independent; the desktop adapters wrap the merged
//! finder, skills store and `BoxSignIn`, keeping sign-in in the sharing folder
//! and inside the box.
//!
//! **No real box.** This crate never launches an agent. A build or machine
//! without a real box refuses sign-in with `no_real_box`; test fakes exist in
//! debug/test builds only.

#[cfg(any(test, debug_assertions))]
pub mod fake;
mod setup;

pub use setup::{
    AgentFinder, AgentKind, Blocker, Coded, CompletedView, FindError, FoundAgent,
    SETUP_RECORD_FILE, SETUP_RECORD_VERSION, SHARING_STEP_TICK, SHARING_STEP_WORDS,
    SHARING_STEP_WORDS_VERSION, SetupError, SetupOnce, SetupSkills, SetupView, SignIn, SignInError,
    SignInState, SignInView, SkillRow, SkillsError, sharing_acknowledged,
};
