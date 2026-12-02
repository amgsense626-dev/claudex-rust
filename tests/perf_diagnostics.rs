//! Focused perf/diagnostics test harness.
//!
//! The package is a binary-only crate, so its module unit tests normally force
//! the entire `rust/main.rs` test cfg to compile. Mounting `rust/perf/mod.rs`
//! here lets the performance suite run on its own and keeps these tests
//! reproducible even while unrelated modules are being changed.

#![allow(dead_code)]

#[path = "../rust/perf/mod.rs"]
mod perf;
