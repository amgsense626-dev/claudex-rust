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
//! references, or only reference modules already listed here — are
//! re-exported.
//!
//! ## Cycle status
//!
//! The original three cycles have been partially resolved:
//!
//! ```text
//! api ↔ config   BROKEN — ApiFormat and ProviderKind extracted into
//!                          `provider_types`; both sides now import from
//!                          there.  `provider_types` is a true leaf and
//!                          is exposed in this lib target.
//!
//! tools ↔ permissions  OPEN — PlanModeState (permissions→tools) and
//!                              ToolCall (tools→permissions) are tightly
//!                              coupled to both modules' logic; extracting
//!                              them without risk requires a larger refactor.
//!                              Skipped per task constraints.
//!
//! session ← api + config + tools + permissions
//!                              Still blocked by tools↔permissions.
//! ```
//!
//! # Adding more modules
//!
//! To promote a module from the binary to this library target:
//!
//! 1. Verify the module contains no `crate::` references (or only
//!    references to modules already listed below).
//! 2. Add `pub mod <name>;` here.
//! 3. Run `cargo check` — both targets must stay green.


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

/// Shared provider and format types (`ApiFormat`, `ProviderKind`).
///
/// Extracted from the api ↔ config cycle; both modules now import from here
/// instead of from each other.
pub mod provider_types;

// ── Core modules (exposed for integration tests and external tooling) ────────

/// CLI arguments parsing and options.
pub mod cli_args;

/// Bootstrap and version information.
pub mod bootstrap;

/// Authentication and credential management.
pub mod auth;

/// Internationalization support.
pub mod i18n;

/// Configuration and settings management.
pub mod config;

/// Doge config compatibility layer.
pub mod doge_config;

/// Retry logic and backoff strategies.
pub mod retry;

/// Hooks system for extensibility.
pub mod hooks;

/// File attachments and state caching.
pub mod attachments;

/// Model tiers and routing.
pub mod model_tiers;

/// Direct connect functionality.
pub mod direct_connect;

/// Plugin grammar and parsing.
pub mod plugin_grammar;

/// Plugin system.
pub mod plugins;

/// TTY and terminal operations.
pub mod tty;

/// Remote session management.
pub mod remote_session;

/// Collapsed read/search functionality.
pub mod collapse_read_search;

/// Image paste handling.
pub mod image_paste;

/// Slash command handling.
pub mod slash;

/// Git diff parsing and utilities.
pub mod git_diff;

/// Auto mode functionality.
pub mod auto_mode;

/// Skills management.
pub mod skills;

/// Model runtime configuration.
pub mod model_runtime;

/// Bridge initialization.
pub mod bridge_init;

/// Context breakdown utilities.
pub mod context_breakdown;

/// Tips system.
pub mod tips;

/// Statistics aggregation.
pub mod stats_aggregate;

/// Theme system.
pub mod themes;

/// Voice input handling.
pub mod voice;

/// Image resizing.
pub mod image_resizer;

/// Command registry.
pub mod command_registry;

/// Word generation utilities.
pub mod words;

/// Permission prompts.
pub mod permission_prompt;

/// Structured I/O.
pub mod structured_io;

/// JSON utilities.
pub mod json;

/// Remote settings synchronization.
pub mod remote_settings_sync;

/// Policy limits.
pub mod policy_limits;

/// Error logging.
pub mod error_log;

/// Plans management.
pub mod plans;

/// Swarm/team coordination.
pub mod swarm;

/// Agent lifecycle and execution.
pub mod agents;

/// File system operations.
pub mod fs_operations;

/// Command execution and registry.
pub mod commands;

/// Sandbox configuration and validation.
pub mod sandbox;

/// LSP diagnostics integration.
pub mod lsp_diagnostics;

/// Diagnostics and debugging utilities.
pub mod diagnostics;

/// Process lifecycle management.
pub mod lifecycle;

/// Session memory utilities.
pub mod session_memory;

/// Memory file detection.
pub mod memory_file_detection;

/// Tool execution loop.
pub mod tool_loop;

/// Permission management and authorization.
pub mod permissions;

/// Tools and tool execution framework.
pub mod tools;

/// MCP (Model Context Protocol) registry and server management.
pub mod mcp;

/// Command queue audit and operations.
pub mod command_queue;

/// Session-level attribution and authorship tracking.
pub mod commit_attribution;

/// API client and provider abstraction layer.
pub mod api;

/// Session transcript JSONL format and serialization.
pub mod session_jsonl;

/// Session storage and transcript management.
pub mod session;
