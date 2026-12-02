//! MCP (Model Context Protocol) implementation.
//!
//! This module implements the Model Context Protocol for tool integration,
//! supporting multiple transports (stdio, HTTP, SSE, WebSocket) and providing
//! a unified interface for external tool servers.
//!
//! # Module Structure
//!
//! This module is currently being refactored from a single 45K-line file into
//! a modular structure. The refactoring is incremental to maintain stability:
//!
//! ```text
//! mcp/
//! ├── mod.rs           (this file - public API and re-exports)
//! ├── legacy.rs        (original implementation, being extracted)
//! ├── error.rs         (TODO: error types)
//! ├── protocol.rs      (TODO: core protocol types and McpClient trait)
//! ├── utils.rs         (TODO: utilities and helpers)
//! ├── result.rs        (TODO: result processing and persistence)
//! ├── elicitation.rs   (TODO: elicitation system)
//! ├── registry.rs      (TODO: McpRegistry and connection management)
//! ├── transport/       (TODO: transport implementations)
//! ├── auth/            (TODO: OAuth and authentication)
//! └── config/          (TODO: configuration and policy)
//! ```
//!
//! # Backward Compatibility
//!
//! All public types are re-exported from this `mod.rs` to maintain existing
//! import paths. Code using `use crate::mcp::McpClient;` will continue to work
//! unchanged as types are moved into submodules.
//!
//! See `.work/mcp_refactor_plan.md` for the full refactoring plan.

#![allow(dead_code)]

// The legacy module contains the original 45K-line implementation.
// As refactoring progresses, code will be moved from here into specialized
// submodules, with this re-export maintaining backward compatibility.
mod legacy;

// Re-export everything from legacy for backward compatibility.
// As types move to new modules, we'll add their re-exports here.
pub use legacy::*;

// Future module structure (uncomment as modules are created):
// pub mod error;
// pub mod protocol;
// pub mod utils;
// pub mod result;
// pub mod elicitation;
// pub mod registry;
// pub mod transport;
// pub mod auth;
// pub mod config;
