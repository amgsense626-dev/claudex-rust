//! LANE r83-doctor — `codeness doctor` against legacy's real commander grammar
//! and legacy's real diagnostic facts.
//!
//! ## What the brief claimed, and what was measurable
//!
//! The brief said `codeness doctor` prints one line and that the port invented a
//! `--details` flag with no legacy counterpart. Both were re-measured here
//! rather than inherited:
//!
//! * `grep -rn -- '--details' src/main.tsx src/commands/doctor/ src/screens/Doctor.tsx`
//!   is EMPTY, and `program.command('doctor')` (`src/main.tsx:4352-4360`) carries
//!   no `.option(...)` at all. The flag was invented, not ported. CONFIRMED.
//! * The one-line report was real (`.loop/r58-lanes/DOCTOR-EVIDENCE.md` records
//!   the 816-byte stdout at the same shape) and is what this lane replaced.
//!
//! ## The oracle for the grammar
//!
//! Every argv shape below was captured by driving the REAL commander 14.0.3 that
//! this checkout ships, with the program configured exactly as `src/main.tsx`
//! configures it for the parts that affect parsing (`configureHelp` with
//! `sortSubcommands`/`sortOptions`, `enablePositionalOptions()`,
//! `.argument('[prompt]', …)`, `.helpOption('-h, --help', …)`) and `exitOverride`
//! so `parse()` returns the code instead of exiting. Captures:
//! `.loop/r83-doctor/commander-probe.txt` (probe.mjs … probe8.mjs beside it).
//! The legacy CLI itself cannot be run on this host (it needs `bun install`, and
//! the 90-second `--help` hang is recorded in `RESUME_NEXT.md`), so the
//! declaration PLUS the library it calls is the oracle — same declaration, same
//! library version, same options as `node_modules/commander/package.json`.
//!
//! Three rules are non-obvious and each has a test:
//!
//! 1. HELP BEATS AN UNKNOWN OPTION AND AN EXCESS ARGUMENT. `_outputHelpIfRequested`
//!    (`command.js:2686-2694`) scans the unknown list BEFORE `checkForUnknownOptions`
//!    and `_processArguments` run (`command.js:1585-1599`). So `doctor --bogus -h`
//!    prints help at rc 0.
//! 2. THE SEPARATOR CHANGES THAT. `doctor -- --help` is ONE EXCESS ARGUMENT, rc 1 —
//!    `parseOptions` pushes everything behind `--` as operands (`command.js:1786-1790`),
//!    so the help word is never in the list the scan reads.
//! 3. A NEGATIVE NUMBER IS AN OPERAND. `negativeNumberArg` (`command.js:1763-1772`)
//!    matches `-1`, `-1.5`, `-1e+3`; `-1E3`, `-1x` and `-.` do not match the regex
//!    and are unknown options.

use std::path::Path;

/// The child environment: the same scrub `tests/cli_lane_r80.rs` performs, plus
/// the two variables that would otherwise change what the report SAYS
/// (`DISABLE_AUTOUPDATER` flips the auto-update line; `NODE_ENV=development`
/// flips the installation type). Clearing them is what makes the fact-line
/// assertions below deterministic rather than host-dependent.
fn binary() -> std::process::Command {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_codeness"));
    for name in [
        "CODENESS_MODEL",
        "ANTHROPIC_MODEL",
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_API_KEY",
        "DOGE_API_KEY",
        "CODENESS_API_KEY",
        "OPENAI_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "ANTHROPIC_AUTH_TOKEN",
        "DISABLE_AUTOUPDATER",
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
        "ENABLE_PID_BASED_VERSION_LOCKING",
        "XDG_STATE_HOME",
        "NODE_ENV",
        "CODENESS_MCP_CONFIG",
        "DISABLE_INSTALLATION_CHECKS",
        "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
        "CLAUDE_CODE_SIMPLE",
        "CLAUDE_CODE_REMOTE",
        "CLAUDE_CODE_REMOTE_MEMORY_DIR",
        "CLAUDE_COWORK_MEMORY_PATH_OVERRIDE",
        "CLAUDE_CODE_SETTING_SOURCES",
    ] {
        command.env_remove(name);
    }
    command
}

/// Run the real binary in a throwaway cwd under `target/`.
///
/// The scratch directory is under `target/` for the reason
/// `tests/cli_lane_r80.rs:70-82` records at length: `%TEMP%` writes are denied
/// for a cwd-scoped process on this host (`PermissionDenied`, os error 5), so a
/// `tempfile::tempdir()` fixture here would fail for a reason that has nothing to
/// do with `doctor`. `target/` is inside the checkout and writable.
fn run_with(dir: &Path, env: &[(&str, &str)], argv: &[&str]) -> (Option<i32>, String, String) {
    let mut command = binary();
    command.current_dir(dir).args(argv);
    // Hermetic config chain. Without this the user's real `~/.doge/settings.json`
    // wins: on this host it carries `{"env":{"DISABLE_AUTOUPDATER":"1"}}`, and
    // `apply_safe_settings_env` (main.rs:264) applies it to the process the
    // report then reads — measured, the auto-update line said "disabled
    // (DISABLE_AUTOUPDATER set)" for a run whose own environment had that
    // variable removed. That is correct product behaviour and a broken fixture.
    command
        .env("CODENESS_CONFIG_DIR", dir.join("codeness-home"))
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy-home"))
        .env("HOME", dir.join("home"))
        .env("USERPROFILE", dir.join("home"));
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.output().expect("spawn codeness");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// A per-thread scratch cwd, cleared first so a previous case cannot leave a
/// settings file behind for the next one to read.
fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-r83-doctor-scratch")
        .join(format!(
            "{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch cwd under target/");
    dir
}

fn run(argv: &[&str]) -> (Option<i32>, String, String) {
    let dir = scratch("run");
    run_with(&dir, &[], argv)
}

// ---------------------------------------------------------------------------
// 1. The grammar: legacy's commander, shape by shape.
// ---------------------------------------------------------------------------

/// THE HEADLINE. Each row is `(argv, rc, stdout is HELP / RUN / empty, stderr)`.
///
/// `stderr` is asserted by SUBSTRING, not equality, for the error rows, because
/// the interesting half is the sentence commander emits; the exact bytes are
/// asserted separately in [`error_bytes_are_commander_verbatim`].
#[test]
fn doctor_grammar_matches_the_commander_capture() {
    enum Out {
        Empty,
        Help,
        Run,
    }
    let cases: &[(&[&str], i32, Out, Option<&str>)] = &[
        // Bare runs, with or without a trailing separator.
        (&["doctor"], 0, Out::Run, None),
        (&["doctor", "--"], 0, Out::Run, None),
        // The invented flag is gone: it is now commander's unknown-option error.
        (
            &["doctor", "--details"],
            1,
            Out::Empty,
            Some("unknown option '--details'"),
        ),
        // A bare word is a positional, and `doctor` takes none.
        (
            &["doctor", "details"],
            1,
            Out::Empty,
            Some("too many arguments for 'doctor'. Expected 0 arguments but got 1."),
        ),
        (
            &["doctor", "help"],
            1,
            Out::Empty,
            Some("too many arguments for 'doctor'. Expected 0 arguments but got 1."),
        ),
        (&["doctor", "extra"], 1, Out::Empty, Some("got 1.")),
        (&["doctor", "extra", "more"], 1, Out::Empty, Some("got 2.")),
        // Help wins over a sibling unknown option AND over a positional.
        (&["doctor", "--help"], 0, Out::Help, None),
        (&["doctor", "-h"], 0, Out::Help, None),
        (&["doctor", "--details", "--help"], 0, Out::Help, None),
        (&["doctor", "extra", "-h"], 0, Out::Help, None),
        (&["doctor", "--bogus", "-h"], 0, Out::Help, None),
        // ... but the SEPARATOR moves those words out of the scanned list.
        (&["doctor", "--", "--help"], 1, Out::Empty, Some("got 1.")),
        (&["doctor", "--", "-h"], 1, Out::Empty, Some("got 1.")),
        (
            &["doctor", "--", "--details"],
            1,
            Out::Empty,
            Some("got 1."),
        ),
        (&["doctor", "--", "extra"], 1, Out::Empty, Some("got 1.")),
        (
            &["doctor", "--", "extra", "extra"],
            1,
            Out::Empty,
            Some("got 2."),
        ),
        // An unknown option BEFORE the separator puts the separator's tail in the
        // unknown list, so help is scannable again.
        (&["doctor", "--bogus", "--", "--help"], 0, Out::Help, None),
        (
            &["doctor", "--bogus", "--", "x"],
            1,
            Out::Empty,
            Some("unknown option '--bogus'"),
        ),
        // The separator is only the FIRST one; a second is an ordinary operand.
        (
            &["doctor", "--", "--", "--help"],
            1,
            Out::Empty,
            Some("got 2."),
        ),
        // A bare `-` is not an option.
        (&["doctor", "-"], 1, Out::Empty, Some("got 1.")),
        // `-flag=value` is reported WHOLE (only value-taking options bind it).
        (
            &["doctor", "--help=1"],
            1,
            Out::Empty,
            Some("unknown option '--help=1'"),
        ),
        // Short flags are never suggested; a `--` misspelling of the one option is.
        (
            &["doctor", "-H"],
            1,
            Out::Empty,
            Some("unknown option '-H'"),
        ),
        (
            &["doctor", "-hx"],
            1,
            Out::Empty,
            Some("unknown option '-hx'"),
        ),
        (
            &["doctor", "--bogus"],
            1,
            Out::Empty,
            Some("unknown option '--bogus'"),
        ),
        (
            &["doctor", "--h"],
            1,
            Out::Empty,
            Some("unknown option '--h'"),
        ),
        // Negative numbers are OPERANDS (`negativeNumberArg`), not options.
        (&["doctor", "-1"], 1, Out::Empty, Some("got 1.")),
        (&["doctor", "-1.5"], 1, Out::Empty, Some("got 1.")),
        (&["doctor", "-1e3"], 1, Out::Empty, Some("got 1.")),
        (&["doctor", "-1e+3"], 1, Out::Empty, Some("got 1.")),
        (&["doctor", "-0.5"], 1, Out::Empty, Some("got 1.")),
        // ... but a capital E or a trailing letter breaks the regex.
        (
            &["doctor", "-1E3"],
            1,
            Out::Empty,
            Some("unknown option '-1E3'"),
        ),
        (
            &["doctor", "-."],
            1,
            Out::Empty,
            Some("unknown option '-.'"),
        ),
    ];
    let mut failures = Vec::new();
    for (argv, want_rc, want_out, want_err) in cases {
        let (code, stdout, stderr) = run(argv);
        let out_ok = match want_out {
            Out::Empty => stdout.is_empty(),
            Out::Help => stdout.starts_with("Usage: codeness doctor [options]\n"),
            Out::Run => stdout.starts_with("CodeNess doctor: Rust CLI core is available."),
        };
        let err_ok = match want_err {
            None => stderr.is_empty(),
            Some(fragment) => stderr.contains(fragment),
        };
        if code != Some(*want_rc) || !out_ok || !err_ok {
            failures.push(format!(
                "{argv:?}: rc={code:?} (want {want_rc}), stdout={stdout:?}, stderr={stderr:?}"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} doctor argv shapes diverged from commander:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

/// The exact bytes, for the shapes where the sentence IS the contract.
///
/// Each `stderr` string below is a capture from the real commander, not a
/// paraphrase. `(Did you mean --help?)` is the only suggestion `doctor` can ever
/// make — it exposes exactly one option — and the suggestion line is glued to the
/// error line with a single `\n` and no trailing blank line.
#[test]
fn error_bytes_are_commander_verbatim() {
    let cases: &[(&[&str], &str)] = &[
        (
            &["doctor", "--details"],
            "error: unknown option '--details'\n",
        ),
        (&["doctor", "--bogus"], "error: unknown option '--bogus'\n"),
        (
            &["doctor", "--hepl"],
            "error: unknown option '--hepl'\n(Did you mean --help?)\n",
        ),
        (
            &["doctor", "--hel"],
            "error: unknown option '--hel'\n(Did you mean --help?)\n",
        ),
        (
            &["doctor", "--help=1"],
            "error: unknown option '--help=1'\n(Did you mean --help?)\n",
        ),
        (&["doctor", "-H"], "error: unknown option '-H'\n"),
        (
            &["doctor", "extra"],
            "error: too many arguments for 'doctor'. Expected 0 arguments but got 1.\n",
        ),
        (
            &["doctor", "extra", "more"],
            "error: too many arguments for 'doctor'. Expected 0 arguments but got 2.\n",
        ),
    ];
    for (argv, want) in cases {
        let (code, stdout, stderr) = run(argv);
        assert_eq!(code, Some(1), "{argv:?} exit code");
        assert!(stdout.is_empty(), "{argv:?} wrote to stdout: {stdout:?}");
        assert_eq!(&stderr, want, "{argv:?} stderr bytes");
    }
}

/// The suggestion is only ever about `--help`, and the ancestor flag list is NOT
/// consulted.
///
/// This is the subtle half of `unknownOption` (`command.js:2075-2093`): the
/// candidate walk is `do { … } while (command && !command._enablePositionalOptions)`,
/// and `doctor` inherits `_enablePositionalOptions` from the program
/// (`src/main.tsx:908`), so the walk stops before reaching the program's ~60
/// global flags. Measured against commander with those flags registered:
/// `doctor --verbos`, `doctor --print` and `doctor --model` all answer with NO
/// suggestion. A port that collected the global options would suggest `--verbose`
/// here, which is what this test forbids.
#[test]
fn suggestions_only_ever_name_help_never_a_global_flag() {
    for flag in ["--verbos", "--print", "--model", "--deb", "--debug"] {
        let (code, _, stderr) = run(&["doctor", flag]);
        assert_eq!(code, Some(1), "{flag} exit code");
        assert!(
            !stderr.contains("Did you mean"),
            "`doctor {flag}` offered a suggestion. The ancestor walk stops at \
             `_enablePositionalOptions`, so no global flag is a candidate; \
             commander measured no suggestion for this token. stderr={stderr:?}"
        );
    }
    // Non-vacuity: the SAME pool does produce a suggestion for a near-miss of
    // help, so "never suggests" is not being asserted of a broken mechanism.
    let (_, _, stderr) = run(&["doctor", "--hepl"]);
    assert!(
        stderr.contains("(Did you mean --help?)"),
        "the suggestion mechanism is dead: {stderr:?}"
    );
}

/// `doctor --help` is the legacy block, byte for byte — including after a
/// sibling flag or a positional, which commander scans past.
#[test]
fn help_bytes_are_unchanged_by_the_grammar_port() {
    const DOCTOR_HELP: &str = concat!(
        "Usage: codeness doctor [options]\n",
        "\n",
        "Check the health of your Claude Code auto-updater. Note: The workspace trust\n",
        "dialog is skipped and stdio servers from .mcp.json are spawned for health\n",
        "checks. Only use this command in directories you trust.\n",
        "\n",
        "Options:\n",
        "  -h, --help  Display help for command\n",
    );
    for argv in [
        &["doctor", "--help"][..],
        &["doctor", "-h"],
        &["doctor", "--help", "extra"],
        &["doctor", "--details", "--help"],
        &["doctor", "extra", "--help"],
    ] {
        let (code, stdout, stderr) = run(argv);
        assert_eq!(code, Some(0), "{argv:?} exit code");
        assert_eq!(stdout, DOCTOR_HELP, "{argv:?} help bytes");
        assert!(stderr.is_empty(), "{argv:?} stderr: {stderr:?}");
    }
}

// ---------------------------------------------------------------------------
// 2. The report: the real facts, and the explicit named-unavailable lines.
// ---------------------------------------------------------------------------

/// Every fact line legacy's `Diagnostics` and `Updates` panes carry, on the bare
/// verb. The prefix is the same heading-and-`└` shape the sandbox section already
/// uses (`sandbox_doctor_section`), so the two sections read as one report.
#[test]
fn the_report_carries_the_diagnostic_facts() {
    let dir = scratch("facts");
    let (code, stdout, stderr) = run_with(&dir, &[], &["doctor"]);
    assert_eq!(code, Some(0), "`doctor` exit code; stderr={stderr:?}");
    assert!(
        stderr.is_empty(),
        "a clean `doctor` wrote to stderr: {stderr:?}"
    );

    let version = codeness_version();
    for expected in [
        "CodeNess doctor: Rust CLI core is available.",
        // `newest_capabilities_fixture.rs:107` pins this exact line, and it is
        // also the only line the OLD report had; both survive the rewrite.
        "core: available",
        "Diagnostics",
        "\u{2514} Currently running: ",
        "\u{2514} Path: ",
        "\u{2514} Invoked: ",
        "\u{2514} Config install method: ",
        // Plain spellings, kept from the previous report on purpose so the
        // path-normalisation in `tests/doctor_settings_errors_fixture.rs` still
        // covers them; see `doctor_report`'s comment.
        "working directory: ",
        "config directory: ",
        "legacy: ",
        "\u{2514} Search: ",
        "\u{2514} Provider credentials: ",
        "Updates",
        "\u{2514} Auto-updates: ",
        "\u{2514} Auto-update channel: ",
        "\u{2514} Dist tags: ",
        "\u{2514} Version locks: ",
    ] {
        assert!(
            stdout.contains(expected),
            "the report is missing {expected:?}:\n{stdout}"
        );
    }
    // The version is the one `--version` reports, not `CARGO_PKG_VERSION`: the
    // brief asked for `bootstrap::legacy_version()` and legacy's screen shows
    // `MACRO.VERSION`, which is the same literal.
    assert!(
        stdout.contains(&format!("({version})")),
        "the report must carry legacy's version {version:?}:\n{stdout}"
    );
    // The cwd is the scratch directory this run was spawned in, so the line is a
    // measurement and not a constant.
    assert!(
        stdout.contains(&dir.display().to_string()),
        "the report's working directory is not this run's cwd:\n{stdout}"
    );
    // `CODENESS_CONFIG_DIR` is unset here, so the config line names the RESOLVED
    // home rather than the literal `"<default ~/.codeness>"` placeholder the old
    // report printed. A placeholder would satisfy "contains Config directory",
    // which is exactly the fake this assertion forbids.
    assert!(
        !stdout.contains("<default ~/.codeness>"),
        "the config directory is a placeholder, not the resolved path:\n{stdout}"
    );
    // No credential is set (the spawn scrubbed all four families), so the report
    // must say so rather than silently omitting the line.
    assert!(
        stdout.contains(
            "Provider credentials: anthropic=missing, openai=missing, codeness=missing, \
             oauth_bearer=missing"
        ),
        "the credential line must report absence explicitly:\n{stdout}"
    );
}

fn codeness_version() -> String {
    let (code, stdout, _) = run(&["--version"]);
    assert_eq!(code, Some(0), "`--version` exit code");
    // `codeness <version> (Claude Code)` — take the first token.
    stdout
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// The credential line TRACKS the environment in both directions.
///
/// Without this control, `credential_state` could return a constant and every
/// assertion above would still pass. Both arms are driven through the real
/// binary, so the env read happens where it really happens.
#[test]
fn the_credential_line_tracks_the_environment_in_both_directions() {
    let dir = scratch("creds");
    let (_, absent, _) = run_with(&dir, &[], &["doctor"]);
    assert!(
        absent.contains("anthropic=missing"),
        "control arm: nothing was configured, so anthropic must be missing:\n{absent}"
    );

    let (_, present, _) = run_with(
        &dir,
        &[
            ("ANTHROPIC_API_KEY", "fixture-anthropic"),
            ("OPENAI_API_KEY", "fixture-openai"),
        ],
        &["doctor"],
    );
    assert!(
        present.contains("anthropic=configured, openai=configured"),
        "the credential line did not follow the environment:\n{present}"
    );
    // And the SECRET is never echoed. This is a report about presence, and a
    // regression that printed the key would be a credential leak.
    assert!(
        !present.contains("fixture-anthropic") && !present.contains("fixture-openai"),
        "the credential line leaked a key:\n{present}"
    );
}

/// The two facts this build cannot compute are NAMED, not omitted and not faked.
///
/// Legacy fetches npm/GCS dist tags over the network (`src/utils/autoUpdater.ts`,
/// `getNpmDistTags`/`getGcsDistTags`) and lists version locks only when
/// `isPidBasedLockingEnabled()` — whose fallthrough is a GrowthBook value this
/// build never queries. Both therefore have to appear as an explicit
/// `unavailable (<reason>)`, which is this project's named-bail style.
#[test]
fn unobtainable_facts_are_named_unavailable_rather_than_omitted() {
    let dir = scratch("unavailable");
    let (_, stdout, _) = run_with(&dir, &[], &["doctor"]);
    let dist = stdout
        .lines()
        .find(|line| line.contains("Dist tags:"))
        .unwrap_or_else(|| panic!("no Dist tags line:\n{stdout}"));
    assert!(
        dist.contains("unavailable ("),
        "the dist-tag line must name the gap, not claim or omit it: {dist:?}"
    );
    assert!(
        dist.contains("network"),
        "the dist-tag gap must give its reason: {dist:?}"
    );
    let locks = stdout
        .lines()
        .find(|line| line.contains("Version locks:"))
        .unwrap_or_else(|| panic!("no Version locks line:\n{stdout}"));
    assert!(
        locks.contains("unavailable ("),
        "the version-lock line must name the gap, not claim or omit it: {locks:?}"
    );
    assert!(
        !locks.contains("no active"),
        "with the feature off, an empty listing would read as 'none exist': {locks:?}"
    );
}

/// The auto-update line follows `getAutoUpdaterDisabledReason`, which is ported
/// (`config.rs:6203`) — so this asserts the port is WIRED here, not that the
/// reason logic works (its own tests cover that).
#[test]
fn the_auto_update_line_reports_the_real_reason() {
    let dir = scratch("updates");
    let (_, clean, _) = run_with(&dir, &[], &["doctor"]);
    let line = clean
        .lines()
        .find(|line| line.contains("Auto-updates:"))
        .unwrap_or_else(|| panic!("no Auto-updates line:\n{clean}"));
    assert_eq!(
        line, "\u{2514} Auto-updates: enabled",
        "with nothing disabling it the updater is enabled"
    );

    let (_, disabled, _) = run_with(&dir, &[("DISABLE_AUTOUPDATER", "1")], &["doctor"]);
    let line = disabled
        .lines()
        .find(|line| line.contains("Auto-updates:"))
        .unwrap_or_else(|| panic!("no Auto-updates line:\n{disabled}"));
    assert!(
        line.contains("disabled (DISABLE_AUTOUPDATER set)"),
        "the reason must come from the ported resolver, not a constant: {line:?}"
    );
}

/// `NODE_ENV=development` is the ONE input of `getCurrentInstallationType` this
/// binary shares with legacy (`doctorDiagnostic.ts:95-97`), so it must move the
/// installation type.
#[test]
fn the_installation_type_follows_the_one_shared_input() {
    let dir = scratch("insttype");
    let (_, dev, _) = run_with(&dir, &[("NODE_ENV", "development")], &["doctor"]);
    let line = dev
        .lines()
        .find(|line| line.contains("Currently running:"))
        .unwrap_or_else(|| panic!("no Currently running line:\n{dev}"));
    assert!(
        line.contains("Currently running: development ("),
        "NODE_ENV=development must report `development` (doctorDiagnostic.ts:95): {line:?}"
    );

    let (_, normal, _) = run_with(&dir, &[], &["doctor"]);
    let line = normal
        .lines()
        .find(|line| line.contains("Currently running:"))
        .unwrap_or_else(|| panic!("no Currently running line:\n{normal}"));
    assert!(
        !line.contains("development"),
        "without NODE_ENV=development the type must be the measured one: {line:?}"
    );
}

/// The invented flag's BEHAVIOUR is gone in every spelling.
///
/// This is the assertion the brief asked for by name: `doctor` must behave
/// identically with and without the token, and an unknown token must behave as
/// commander's error — never as a second, richer report.
#[test]
fn the_invented_details_flag_has_no_behaviour_left() {
    let dir = scratch("details");
    let (bare_code, _bare_out, bare_err) = run_with(&dir, &[], &["doctor"]);
    assert_eq!(bare_code, Some(0));
    assert!(bare_err.is_empty(), "{bare_err:?}");

    for argv in [
        &["doctor", "--details"][..],
        &["doctor", "details"],
        &["doctor", "--details", "--details"],
    ] {
        let (code, stdout, stderr) = run(argv);
        assert_eq!(code, Some(1), "{argv:?} must be an error, not a report");
        assert!(stdout.is_empty(), "{argv:?} printed a report: {stdout:?}");
        assert!(
            !stderr.contains("core: available"),
            "{argv:?} reached the report: {stderr:?}"
        );
    }
    // The user-visible outcome: the bare run produces a report and the invented
    // flag produces an error, so the two are no longer interchangeable — which is
    // exactly what the flag used to buy.
    let (flag_code, flag_stdout, flag_stderr) = run(&["doctor", "--details"]);
    assert_ne!(flag_code, bare_code);
    assert!(flag_stdout.is_empty() && !flag_stderr.is_empty());
}

/// The report shape does not drift with argv: `doctor` and `doctor --` are the
/// same command to commander, so they must be the same bytes here.
///
/// Only the cwd could differ, and both runs share one scratch directory.
#[test]
fn the_trailing_separator_does_not_change_the_report() {
    let dir = scratch("separator");
    let (bare_code, bare, bare_err) = run_with(&dir, &[], &["doctor"]);
    let (dash_code, dashed, dashed_err) = run_with(&dir, &[], &["doctor", "--"]);
    assert_eq!(bare_code, Some(0));
    assert_eq!(dash_code, Some(0));
    assert!(bare_err.is_empty(), "{bare_err:?}");
    assert!(dashed_err.is_empty(), "{dashed_err:?}");
    assert_eq!(
        bare, dashed,
        "`doctor` and `doctor --` must be identical; commander treats them as one"
    );
}

// ---------------------------------------------------------------------------
// 3. The two existing pins that touch this surface must keep holding.
// ---------------------------------------------------------------------------

/// `tests/cli_subcommand_help_fixture.rs` pins `doctor --help` and
/// `doctor --help extra`; `tests/newest_capabilities_fixture.rs` pins the
/// `/doctor` slash line. Neither is edited by this lane, so the two ranges they
/// depend on are re-asserted here at the binary boundary — if this lane broke
/// them, the failure names this lane rather than looking like a fixture drift.
#[test]
fn the_neighbouring_fixtures_pins_still_hold() {
    // cli_subcommand_help_fixture: `bare \`doctor\` must still run` at rc 0 and
    // must not print a help block.
    let (code, stdout, _) = run(&["doctor"]);
    assert_eq!(code, Some(0));
    assert!(
        !stdout.starts_with("Usage: codeness doctor"),
        "bare doctor printed help instead of running"
    );
    // cli_subcommand_help_fixture: `doctor --help extra` is still help.
    let (code, stdout, _) = run(&["doctor", "--help", "extra"]);
    assert_eq!(code, Some(0));
    assert!(stdout.starts_with("Usage: codeness doctor [options]\n"));
    // newest_capabilities_fixture: the `/doctor` slash command goes through
    // `commands::doctor_details`, which is now the same report. Asserted through
    // the CLI verb here because the slash path needs a provider-backed session;
    // the line `core: available` is the one that fixture pins and it is present.
    let (_, stdout, _) = run(&["doctor"]);
    assert!(stdout.contains("core: available"), "{stdout:?}");
}

// ---------------------------------------------------------------------------
// 4. The r131 health rows: memory/instruction and installation health.
//
// Each test moves a real file or config value and asserts the printed row
// moves. Nothing here asserts a fixed "available" sentence.
// ---------------------------------------------------------------------------

/// The line whose value starts with `prefix`, trimmed of the report's `└ `
/// gutter. Panics with the whole report when the row is absent.
fn doctor_line<'a>(stdout: &'a str, prefix: &str) -> &'a str {
    stdout
        .lines()
        .map(|line| line.trim_start_matches('\u{2514}').trim_start())
        .find(|line| line.starts_with(prefix))
        .unwrap_or_else(|| panic!("no {prefix:?} row in:\n{stdout}"))
}

/// Legacy's large-memory warning is state-driven: `getLargeMemoryFiles`
/// (`src/utils/claudemd.ts:1132-1134`) filters on
/// `MAX_MEMORY_CHARACTER_COUNT = 40000` (`:92`). The Rust row must appear only
/// while such a file exists, and disappear when it is removed.
#[test]
fn doctor_memory_row_follows_real_instruction_files() {
    let dir = scratch("memory-health");

    // The scratch cwd lives under `target/`, so the ancestor walk also sees the
    // checkout's own CLAUDE.md. Read the pre-state and assert a delta rather
    // than a host-dependent absolute count.
    let (code, clean, _) = run_with(&dir, &[], &["doctor"]);
    assert_eq!(code, Some(0), "{clean}");
    let project_count = |stdout: &str| -> usize {
        doctor_line(stdout, "Instructions:")
            .split("project ")
            .nth(1)
            .and_then(|rest| {
                rest.split(|character: char| !character.is_ascii_digit())
                    .next()
            })
            .expect("project count in the Instructions row")
            .parse()
            .expect("numeric project count")
    };
    let before = project_count(&clean);

    let instruction = dir.join("CLAUDE.md");
    std::fs::write(&instruction, "x".repeat(40_001)).expect("large CLAUDE.md");
    let (code, stdout, _) = run_with(&dir, &[], &["doctor"]);
    assert_eq!(code, Some(0), "{stdout}");
    let instructions = doctor_line(&stdout, "Instructions:");
    assert_eq!(
        project_count(&stdout),
        before + 1,
        "the scratch CLAUDE.md was not added to the count: {instructions:?}"
    );
    let large = doctor_line(&stdout, "Large instruction files:");
    assert!(large.contains("1 over 40000 chars"), "{large}");
    assert!(large.contains("CLAUDE.md"), "{large}");
    assert!(large.contains("40001 chars"), "{large}");

    std::fs::remove_file(&instruction).unwrap();
    let (code, stdout, _) = run_with(&dir, &[], &["doctor"]);
    assert_eq!(code, Some(0), "{stdout}");
    assert!(
        doctor_line(&stdout, "Large instruction files:").contains("none"),
        "the warning survived the file's removal; it is not derived from state"
    );
}

/// A plugin whose manifest cannot load is a real discovery diagnostic. Before
/// the fix the report had no plugin row at all; the count must follow the
/// report, not a constant.
#[test]
fn doctor_plugin_row_follows_the_discovery_report() {
    let dir = scratch("plugin-health");
    let manifest = dir.join(".codeness/plugins/broken/.claude-plugin/plugin.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).expect("plugin dir");
    std::fs::write(&manifest, "{not a manifest").expect("broken manifest");

    let (code, stdout, _) = run_with(&dir, &[], &["doctor"]);
    assert_eq!(code, Some(0), "{stdout}");
    let plugins = doctor_line(&stdout, "Plugins:");
    assert!(plugins.contains("0 loaded"), "{plugins}");
    assert!(plugins.contains("1 error(s)"), "{plugins}");
    assert!(plugins.contains("plugin.json"), "{plugins}");

    std::fs::write(&manifest, r#"{"name":"good"}"#).expect("valid manifest");
    let (code, stdout, _) = run_with(&dir, &[], &["doctor"]);
    assert_eq!(code, Some(0), "{stdout}");
    let plugins = doctor_line(&stdout, "Plugins:");
    assert!(plugins.contains("1 loaded"), "{plugins}");
    assert!(plugins.contains("0 error(s)"), "{plugins}");
}

/// A malformed `.mcp.json` is a config error this process can see without a
/// live registry. The row must name it instead of reporting a clean MCP setup;
/// a valid user-scope declaration must then be counted.
#[test]
fn doctor_mcp_row_follows_declared_configs() {
    let dir = scratch("mcp-health");
    let project = dir.join(".mcp.json");
    std::fs::write(&project, r#"{"mcpServers":{"bad":{"type":"stdio"}}}"#).expect("bad mcp");

    let (code, stdout, _) = run_with(&dir, &[], &["doctor"]);
    assert_eq!(code, Some(0), "{stdout}");
    let mcp = doctor_line(&stdout, "MCP servers:");
    assert!(mcp.contains("0 configured"), "{mcp}");
    assert!(mcp.contains("1 config error(s)"), "{mcp}");
    assert!(mcp.contains(".mcp.json"), "{mcp}");

    std::fs::remove_file(&project).unwrap();
    std::fs::create_dir_all(dir.join("codeness-home")).unwrap();
    std::fs::write(
        dir.join("codeness-home/mcp.json"),
        r#"{"mcpServers":{"ok":{"type":"stdio","command":"echo"}}}"#,
    )
    .expect("user mcp");
    let (code, stdout, _) = run_with(&dir, &[], &["doctor"]);
    assert_eq!(code, Some(0), "{stdout}");
    let mcp = doctor_line(&stdout, "MCP servers:");
    assert!(mcp.contains("1 configured"), "{mcp}");
    assert!(mcp.contains("1 startup config + 0 plugin"), "{mcp}");
    assert!(!mcp.contains("config error(s)"), "{mcp}");
    assert!(
        mcp.contains("live connection state not probed here"),
        "the row must not claim connection health it did not measure: {mcp}"
    );
}

/// `config.installMethod` vs the running installation is legacy's
/// `detectConfigurationIssues` mismatch arm
/// (`src/utils/doctorDiagnostic.ts:441-454`). The row must flip with the
/// config document, and a matching value must clear it.
#[test]
fn doctor_install_method_row_follows_the_config() {
    let dir = scratch("install-health");
    std::fs::create_dir_all(dir.join("codeness-home")).unwrap();
    std::fs::write(
        dir.join("codeness-home/config.json"),
        r#"{"installMethod":"npm-global"}"#,
    )
    .expect("config");

    let (code, stdout, _) = run_with(&dir, &[], &["doctor"]);
    assert_eq!(code, Some(0), "{stdout}");
    let method = doctor_line(&stdout, "Install method:");
    assert!(method.starts_with("Install method: mismatch:"), "{method}");
    assert!(method.contains("npm-global"), "{method}");

    std::fs::write(
        dir.join("codeness-home/config.json"),
        r#"{"installMethod":"native"}"#,
    )
    .expect("config");
    let (code, stdout, _) = run_with(&dir, &[], &["doctor"]);
    assert_eq!(code, Some(0), "{stdout}");
    assert!(
        doctor_line(&stdout, "Install method:").contains("ok (config install method: native)"),
        "a matching install method still warns"
    );
}

/// The two producers this build does not have are named in the report, so a
/// user can tell "nothing is wrong" from "this was not checked".
#[test]
fn doctor_names_the_installation_health_probes_it_cannot_run() {
    let (code, stdout, _) = run(&["doctor"]);
    assert_eq!(code, Some(0), "{stdout}");
    assert!(
        doctor_line(&stdout, "Install check:").contains("not probed here"),
        "checkInstall has no Rust port and must say so"
    );
    assert!(
        doctor_line(&stdout, "MCP servers:").contains("live connection state not probed here"),
        "the CLI doctor has no session MCP registry and must say so"
    );
}
