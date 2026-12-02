//! Compatibility module for integration fixtures that path-include `rust/pty.rs`.
//!
//! `rust/pty.rs` resolves its kill-on-close job object through
//! `crate::lifecycle::windows_process::JobHandle`. In the binary crate that
//! module is declared by `rust/lifecycle.rs`. Integration test targets are their
//! own crate roots and have no `lifecycle` module, so including `pty.rs`
//! directly fails before any fixture code runs.
//!
//! Fixtures mount this shim as `crate::lifecycle`, which points the include at
//! the same production `rust/windows_process.rs` source the binary uses:
//!
//! ```ignore
//! #[path = "support/pty_lifecycle.rs"]
//! mod lifecycle;
//! #[path = "../rust/pty.rs"]
//! mod pty;
//! ```
//!
//! Keeping the shim in `tests/support/` means it is not its own Cargo target,
//! and re-including the production module keeps one implementation rather than
//! a fixture-only copy that could drift from `pty.rs`.

#[allow(dead_code)]
#[path = "../../rust/windows_process.rs"]
pub(crate) mod windows_process;
