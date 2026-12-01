//! Black-box coverage for the newest CLI capabilities, driven against the real
//! `claudex` binary.
//!
//! Every run gets a tempdir home: `CLAUDEX_CONFIG_DIR` pins the `~/.claudex`
//! chain, `CLAUDE_CONFIG_DIR` pins the legacy `~/.doge` chain, and
//! `HOME`/`USERPROFILE` pin the process home, so no real user settings leak in.
//! Assertions inspect process output and files under the tempdir only.

use std::process::{Command, Output};

/// Run the real binary against a hermetic tempdir with just enough provider
/// flags for startup to complete. The base URL deliberately has no listener:
/// these commands must exit before any request.
fn cli(dir: &std::path::Path, args: &[&str]) -> Output {
    std::fs::create_dir_all(dir.join("home")).unwrap();
    Command::new(env!("CARGO_BIN_EXE_claudex"))
        .current_dir(dir)
        .env("CLAUDEX_CONFIG_DIR", dir.join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy-doge"))
        .env("HOME", dir.join("home"))
        .env("USERPROFILE", dir.join("home"))
        .env("CLAUDEX_API_KEY", "fixture-key")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            "http://127.0.0.1:1",
            "--model",
            "fixture",
        ])
        .args(args)
        .output()
        .unwrap()
}

/// Run the real binary against the same hermetic tempdir, without provider
/// flags: service commands refuse the Rust-only `--provider`/`--api-format`/
/// `--base-url` switches at validation (`validation::validate_service_command`),
/// so a bare service-command fixture must not pass them. Session flags that
/// legacy declares ARE accepted alongside a service command.
fn cli_bare(dir: &std::path::Path, args: &[&str]) -> Output {
    std::fs::create_dir_all(dir.join("home")).unwrap();
    Command::new(env!("CARGO_BIN_EXE_claudex"))
        .current_dir(dir)
        .env("CLAUDEX_CONFIG_DIR", dir.join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy-doge"))
        .env("HOME", dir.join("home"))
        .env("USERPROFILE", dir.join("home"))
        .env("CLAUDEX_API_KEY", "fixture-key")
        .args(args)
        .output()
        .unwrap()
}

/// `sandbox-toggle.tsx:16-17` via `commands::sandbox_unsupported_platform_message`
/// (rust/commands.rs:5638-5644): every unsupported platform other than WSL1 --
/// Windows included -- gets this exact sentence.
const SANDBOX_UNSUPPORTED: &str =
    "Error: Sandboxing is currently only supported on macOS, Linux, and WSL2.";

#[test]
fn sandbox_reports_the_unsupported_platform_reason_and_writes_no_settings() {
    // rust/commands.rs:5667-5671 returns before the settings chain is read, so
    // both the report form and the exclude form exit without touching any
    // settings file (legacy sandbox-toggle.tsx:14-20). On a supported platform
    // `/sandbox exclude` reaches the settings write; its exact JSON shape
    // (`{"sandbox":{"excludedCommands":[...]}}`) is pinned by the unit tests in
    // commands.rs (`sandbox_text_in` with a macOS host) because this Windows
    // host gates before that path.
    let dir = tempfile::tempdir().unwrap();
    for args in [vec!["-p", "/sandbox"], vec!["-p", "/sandbox exclude cargo"]] {
        let output = cli(dir.path(), &args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(stdout.trim_end(), SANDBOX_UNSUPPORTED, "{args:?}");
        assert!(
            !dir.path().join(".claude/settings.local.json").exists(),
            "{args:?} must not write project settings"
        );
        assert!(
            !dir.path().join("config/settings.json").exists(),
            "{args:?} must not write user settings"
        );
    }
}

#[test]
fn doctor_reports_no_sandbox_section_with_sandbox_settings_absent() {
    // `sandbox_doctor_section` (rust/commands.rs:5735-5742) returns `None` on an
    // unsupported platform or with sandboxing not enabled in settings, so this
    // hermetic run must carry no Sandbox lines. Regression guard for the
    // platform gate that keeps the section off this host.
    let dir = tempfile::tempdir().unwrap();
    let output = cli(dir.path(), &["-p", "/doctor"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Claudex doctor: Rust CLI core is available."),
        "stdout={stdout:?}"
    );
    assert!(stdout.contains("core: available"), "stdout={stdout:?}");
    assert!(
        !stdout.to_lowercase().contains("sandbox"),
        "the hermetic doctor run must not report a sandbox section; stdout={stdout:?}"
    );
}

#[test]
fn empty_setting_sources_boot_with_policy_and_flag_only() {
    // `--setting-sources ''` (rust/main.rs:131-145) leaves only policy+flag in
    // the enabled set (rust/config.rs:618), so a project
    // `.claude/settings.local.json` contribution disappears while policy/flag
    // data stays. The control run proves the same file *is* read when the flag
    // is absent, so the negative run is not vacuous.
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join(".claude/settings.local.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(
        &settings,
        r#"{"autoMode":{"allow":["PROJECT_LOCAL_AUTOMODE_MARKER"]}}"#,
    )
    .unwrap();

    let with_defaults = cli_bare(dir.path(), &["auto-mode", "config"]);
    assert!(
        with_defaults.status.success(),
        "{}",
        String::from_utf8_lossy(&with_defaults.stderr)
    );
    let stdout = String::from_utf8_lossy(&with_defaults.stdout);
    assert!(
        stdout.contains("PROJECT_LOCAL_AUTOMODE_MARKER"),
        "the default source set must read the local layer; stdout={stdout:?}"
    );

    let empty = cli_bare(
        dir.path(),
        &["--setting-sources", "", "auto-mode", "config"],
    );
    assert!(
        empty.status.success(),
        "{}",
        String::from_utf8_lossy(&empty.stderr)
    );
    let stdout = String::from_utf8_lossy(&empty.stdout);
    assert!(
        !stdout.contains("PROJECT_LOCAL_AUTOMODE_MARKER"),
        "the local layer must not be read; stdout={stdout:?}"
    );
    assert!(
        stdout.contains("Read files, search the repository, and inspect logs"),
        "the default rules must survive the filtered read; stdout={stdout:?}"
    );

    // A plain piped boot with the same selection exits cleanly.
    let boot = cli(dir.path(), &["--setting-sources", "", "-p", "/pwd"]);
    assert!(
        boot.status.success(),
        "{}",
        String::from_utf8_lossy(&boot.stderr)
    );
}
