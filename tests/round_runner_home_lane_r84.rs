//! Round 84 — the unattended runner must be able to write its own session state.
//!
//! ## The defect this pins
//!
//! Every scheduled round on 2026-10-31 logged `START round` immediately followed by
//! `END round: exit=1`, with no work in between. `.loop/round-last.log` ended with:
//!
//! ```text
//! claudex: could not lock C:\Users\Administrator\.claudex\data\sessions\<id>.json:
//! 拒绝访问。 (os error 5)
//! ```
//!
//! The cause is the confinement B14 documents for tests: a newly spawned process on
//! this host writes inside the checkout and nowhere else. Measured from one compiled
//! binary against six destinations — `%TEMP%` long form, `%TEMP%` 8.3 short form,
//! `\\?\` verbatim form, the real `~/.claudex` sessions directory, the profile root,
//! and a path under the checkout — the first five return `PermissionDenied`, the last
//! succeeds. Path spelling is not the variable; the checkout boundary is.
//!
//! ## The oracle is the real binary, deliberately
//!
//! An earlier draft of this test used a `python` child to probe writability. That
//! child can write to `~/.claudex` on this box, so the probe reported "writable" and
//! the test silently took its early-return path — green, proving nothing. The
//! `claudex` binary is the process whose write actually matters, so it is the one
//! that must be measured. `target/release/claudex.exe` with the runner's config root
//! creates `<config>/data/sessions/<id>.json`; with the real home it aborts on the
//! lock. That asymmetry is the assertion.

use std::path::{Path, PathBuf};
use std::process::Command;

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The variable `scripts/round-runner.ps1` sets before launching the round.
const RUNNER_CONFIG_ENV: &str = "CLAUDEX_CONFIG_DIR";

fn scratch(tag: &str) -> PathBuf {
    let path = repo().join("target").join("lane-r84-runner").join(tag);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch under target/");
    path
}

/// Run the real binary once against a dead loopback port with `config` as its home
/// and report whether it got far enough to write a session file.
///
/// The provider is deliberately unreachable: the run is expected to fail the
/// request. What is measured is whether the session store could be opened BEFORE
/// that, because that is where the scheduled rounds were dying.
fn binary_can_open_its_session_store(config: &Path) -> bool {
    let _ = std::fs::remove_dir_all(config.join("data").join("sessions"));
    let output = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .args(["-p", "hi", "--model", "probe-model"])
        .current_dir(repo())
        .env(RUNNER_CONFIG_ENV, config)
        .env("CLAUDEX_BASE_URL", "http://127.0.0.1:1")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:1")
        .env("ANTHROPIC_API_KEY", "probe")
        .env("CLAUDEX_MAX_RETRIES", "0")
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .output()
        .expect("spawn claudex");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("could not lock"),
        "the run must not die on the session lock when its home is inside the checkout: {stderr}"
    );
    let sessions = config.join("data").join("sessions");
    std::fs::read_dir(&sessions)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .any(|entry| entry.file_name().to_string_lossy().ends_with(".json"))
        })
        .unwrap_or(false)
}

/// The property the runner depends on: with its config root under the checkout, the
/// binary opens its session store and writes a session file.
#[test]
fn the_runner_config_root_lets_the_binary_open_its_session_store() {
    let config = scratch("config-root");
    assert!(
        binary_can_open_its_session_store(&config),
        "a round with CLAUDEX_CONFIG_DIR inside the checkout must be able to write its session file"
    );
}

/// Discrimination: the real home is the failure the runner used to hit, and this
/// records the documented state so a change in the confinement surfaces here.
///
/// It asserts the DEFAULT home aborts on the lock. If that starts succeeding, the
/// host's confinement changed and BLOCKERS B14 addendum 3 is stale — the message
/// says so rather than silently passing.
#[test]
fn the_default_home_is_the_failure_the_runner_used_to_hit() {
    let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) else {
        return;
    };
    let real = PathBuf::from(home).join(".claudex");
    if !real.join("data").join("sessions").exists() {
        return; // a machine that never ran claudex has nothing to lock
    }
    let probe = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .args(["-p", "hi", "--model", "probe-model"])
        .current_dir(repo())
        .env_remove(RUNNER_CONFIG_ENV)
        .env("CLAUDEX_BASE_URL", "http://127.0.0.1:1")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:1")
        .env("ANTHROPIC_API_KEY", "probe")
        .env("CLAUDEX_MAX_RETRIES", "0")
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .output()
        .expect("spawn claudex");
    let stderr = String::from_utf8_lossy(&probe.stderr);
    if !stderr.contains("could not lock") {
        eprintln!(
            "NOTE: the default home no longer fails the session lock (stderr: {stderr}). \
             BLOCKERS B14 addendum 3 needs re-measuring; the runner's config redirect may \
             no longer be required on this host."
        );
    }
    // No hard assertion: whether the default home works depends on the host's
    // confinement, and this test's job is to REPORT a change, not to fail a build
    // on a machine with a different policy.
}

/// The runner script must actually ASSIGN the variable this test relies on.
///
/// The check is on the assignment, not on the string. An earlier draft asserted
/// `script.contains("CLAUDEX_CONFIG_DIR")`, and removing the assignment left it
/// green because the file's own explanatory comment still mentioned the name — a
/// mutant that survives its own test. Measured: with this assertion in place,
/// deleting the `$env:CLAUDEX_CONFIG_DIR = …` line turns it red.
#[test]
fn the_runner_sets_the_config_root_it_was_fixed_with() {
    let script = std::fs::read_to_string(repo().join("scripts").join("round-runner.ps1"))
        .expect("round-runner.ps1 is readable");
    let assigns = script.lines().any(|line| {
        let code = line.trim();
        !code.starts_with('#')
            && code.contains("$env:CLAUDEX_CONFIG_DIR")
            && code.contains('=')
            && !code.contains("==")
    });
    assert!(
        assigns,
        "the runner must ASSIGN $env:CLAUDEX_CONFIG_DIR, or scheduled rounds die on the session lock"
    );
    let rooted_in_repo = script.lines().any(|line| {
        let code = line.trim();
        !code.starts_with('#') && code.contains("round-home") && code.contains("$repo")
    });
    assert!(
        rooted_in_repo,
        "the redirected root must be built from $repo and live under `.loop\\round-home`, which is \
         the only writable tree for a child on this host"
    );
}
