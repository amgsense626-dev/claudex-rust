//! Focused perf/diagnostics test harness.
//!
//! The package is a binary-only crate, so its module unit tests normally force
//! the entire `rust/main.rs` test cfg to compile. Mounting `rust/perf/mod.rs`
//! here lets the performance suite run on its own and keeps these tests
//! reproducible even while unrelated modules are being changed.

#![allow(dead_code)]

// With `hot-path-probes` enabled (every `--all-features` lane), `perf/mod.rs`
// also mounts `hot_paths`, which imports `crate::api`/`crate::compact`/… —
// modules this standalone test crate does not have, so the target failed to
// compile and took the whole `--all-features` test build down with it. The
// probes themselves only compile from the `codeness` bin root
// (`cargo test --bin codeness --features hot-path-probes perf::hot_paths`);
// here they are simply absent.
#[cfg(not(feature = "hot-path-probes"))]
#[path = "../rust/perf/mod.rs"]
mod perf;
