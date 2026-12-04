//! Shared test-support for the `tests/` integration targets.
//!
//! Cargo compiles every top-level `tests/*.rs` as its own crate, and this
//! checkout declares a `[[bin]]` with no `[lib]`, so an integration target
//! cannot import from the bin crate. The single implementation therefore lives
//! once in `rust/test_support.rs` and is pulled in here verbatim: the bin's
//! unit tests reach it through `#[cfg(test)] mod test_support;`, and every
//! integration target reaches it with `mod support;`.
//!
//! A file directly under `tests/support/` is not itself a target (Cargo only
//! auto-discovers `.rs` files directly under `tests/`), so this directory is
//! invisible to the target list.
//!
//! `include!` splices the file's tokens into this module, so `support::root()`
//! and `support::unique_dir(...)` resolve to the definitions in
//! `rust/test_support.rs`.

include!(concat!(env!("CARGO_MANIFEST_DIR"), "/rust/test_support.rs"));

pub mod test_env;
pub use test_env::TestEnv;
