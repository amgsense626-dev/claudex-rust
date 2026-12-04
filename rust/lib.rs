//! Claudex library target.
//!
//! # What is exposed here
//!
//! This crate has a single binary (`claudex`) whose entry point is
//! `rust/main.rs`.  This `lib.rs` establishes a companion library target
//! so that external crates (integration tests, tooling, future workspace
//! members) can link against stable, well-bounded modules without
//! depending on the binary's `main` function.
//!
//! Only **leaf modules** — modules that carry no `crate::` intra-crate
//! references — are re-exported here.  The primary cluster requested in
//! the original task (api / session / permissions / tools) cannot be
//! lifted as-is because of three hard dependency cycles:
//!
//! ```text
//! api      ←→ config     (api: `use crate::config::{ApiFormat, Settings}`
//!                          config: `use crate::api::ProviderKind`)
//! tools    ←→ permissions (tools/mod.rs: `use crate::permissions::{…}`
//!                          permissions.rs: `use crate::tools::{…}`)
//! session  ←  api + config + tools + session_jsonl + commit_attribution
//! ```
//!
//! Breaking these cycles is a follow-up refactor (extract shared types
//! into a `claudex-types` crate, or introduce a thin facade struct so
//! the import direction becomes one-way).  This commit records the
//! boundary that *is* safe to draw today and ships a compilable `[lib]`
//! target so the crate infrastructure exists for that follow-up.
//!
//! # Adding more modules
//!
//! To promote a module from the binary to this library target:
//!
//! 1. Verify the module contains no `crate::` references (or only
//!    references to modules already listed below).
//! 2. Add `pub mod <name>;` here.
//! 3. Run `cargo check` — both targets must stay green.

#![allow(dead_code)]

#[cfg(not(target_os = "windows"))]
compile_error!("Claudex is Windows-only; macOS/Linux builds are unsupported.");

// ── Leaf modules (no intra-crate `crate::` references) ───────────────────────

/// Attributed text helpers (commit/PR authorship lines, header rendering).
pub mod attribution;

/// Lock-free and parking-lot-based concurrency primitives shared across
/// the codebase.
pub mod concurrency_utils;

/// Custom API provider storage (credential and endpoint persistence).
pub mod custom_api_storage;

/// Text formatting utilities (truncation, padding, ANSI-safe widths).
pub mod format;

/// Atomic file-write helpers (`WriteOptions`, `write_atomic`).
pub mod fs_atomic;

/// Security utilities (constant-time comparison, credential hygiene).
pub mod security;

/// Timestamp formatting and parsing helpers.
pub mod timestamps;
