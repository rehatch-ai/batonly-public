//! The ACP runtime family (Claude Code, and later Codex).
//!
//! For now this holds only finding the owner's installed Claude Code and
//! reading its version; the ACP wire client and profile come in their own
//! slices.

pub mod find;
