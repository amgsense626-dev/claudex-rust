// Windows' default executable stack is 1 MiB. The interactive TUI's startup
// path (config/plugin discovery + terminal setup) occasionally exceeds it in
// debug builds, which surfaced as a flaky `thread 'main' has overflowed its
// stack` in `tui_pty_acceptance` (1 of 30 tests, varying by run). Relinking
// the binary with a 16 MiB main-thread stack made two consecutive full PTY
// runs 30/30; the same flag is safe for release builds and does not change
// behaviour.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if os != "windows" {
        return;
    }
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if env == "msvc" {
        println!("cargo:rustc-link-arg-bins=/STACK:16777216");
    } else {
        println!("cargo:rustc-link-arg-bins=-Wl,--stack,16777216");
    }
}
