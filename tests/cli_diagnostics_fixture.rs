//! Byte pins for commander-shaped parse diagnostics.
//!
//! Every expected string below was captured from the real legacy CLI
//! (`bun ./src/bootstrap-entry.ts <argv>`, bun 1.4.0) under a clean HOME/cwd;
//! the rows correspond to `.loop/parity-loop/findings-cli.tsv` ids named in the
//! comments. clap agrees with commander on every accept/reject decision here,
//! so only the diagnostic bytes and the short-circuit order are asserted.
//!
//! The binary is spawned as a process so the assertion covers the whole path:
//! clap error -> `cli_args::commander_diagnostic` -> `main.rs`'s
//! `eprint!("{clap_error}")` -> stderr. No network or config is touched because
//! every row exits during parsing.

use std::process::{Command, Output};

fn rust(args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_claudex"))
        .current_dir(dir.path())
        .env("CLAUDEX_CONFIG_DIR", dir.path().join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.path().join("legacy-absent"))
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .env_remove("NODE_ENV")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("ANTHROPIC_API_KEY")
        .args(args)
        .output()
        .expect("the claudex binary runs")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// `(argv, legacy stderr)` for refusals that exit 1 with empty stdout.
const EXACT: &[(&[&str], &str)] = &[
    // cli-GEN-1: commander's unknown-option line, no clap tip/usage trailer.
    (
        &["--bogus", "-p", "hi"],
        "error: unknown option '--bogus'\n",
    ),
    // cli-GEN-2: lowercase metavariable + "argument missing". The
    // `--dump-system-prompt` form takes the fast path in `main.rs`; it must
    // reach the same commander mapping rather than the derive's raw clap
    // diagnostics (the re-audit's argv shape, which the bare form missed).
    (
        &["--agent"],
        "error: option '--agent <agent>' argument missing\n",
    ),
    (
        &["--dump-system-prompt", "--agent"],
        "error: option '--agent <agent>' argument missing\n",
    ),
    // Commander prints the whole flags string, so a declared short or long
    // alias leads (`probes/verify/cli/cli-058`, `cli-012`, `cli-033`).
    (
        &["--name"],
        "error: option '-n, --name <name>' argument missing\n",
    ),
    (
        &["--allowed-tools"],
        "error: option '--allowedTools, --allowed-tools <tools...>' argument missing\n",
    ),
    (
        &["--disallowed-tools"],
        "error: option '--disallowedTools, --disallowed-tools <tools...>' argument missing\n",
    ),
    (
        &["--model"],
        "error: option '--model <model>' argument missing\n",
    ),
    (
        &["--input-format"],
        "error: option '--input-format <format>' argument missing\n",
    ),
    (
        &["--effort"],
        "error: option '--effort <level>' argument missing\n",
    ),
    (
        &["--tools"],
        "error: option '--tools <tools...>' argument missing\n",
    ),
    (
        &["--add-dir"],
        "error: option '--add-dir <directories...>' argument missing\n",
    ),
    (
        &["--mcp-config"],
        "error: option '--mcp-config <configs...>' argument missing\n",
    ),
    // cli-048: choices sentence with the legacy metavariable.
    (
        &["--input-format", "bogus"],
        "error: option '--input-format <format>' argument 'bogus' is invalid. Allowed choices are text, stream-json.\n",
    ),
    (
        &["--output-format", "bogus"],
        "error: option '--output-format <format>' argument 'bogus' is invalid. Allowed choices are text, json, stream-json.\n",
    ),
    (
        &["--input-format=bogus"],
        "error: option '--input-format <format>' argument 'bogus' is invalid. Allowed choices are text, stream-json.\n",
    ),
    // cli-034: `--effort`'s custom parser wording (no trailing period).
    (
        &["--effort", "bogus"],
        "error: option '--effort <level>' argument 'bogus' is invalid. It must be one of: low, medium, high, max\n",
    ),
    (
        &["--effort=bogus"],
        "error: option '--effort <level>' argument 'bogus' is invalid. It must be one of: low, medium, high, max\n",
    ),
    // cli-089.
    (
        &["--thinking", "bogus"],
        "error: option '--thinking <mode>' argument 'bogus' is invalid. Allowed choices are enabled, adaptive, disabled.\n",
    ),
    // cli-087.
    (
        &["--teammate-mode", "bogus"],
        "error: option '--teammate-mode <mode>' argument 'bogus' is invalid. Allowed choices are auto, tmux, in-process.\n",
    ),
    (
        &["--permission-mode", "bogus"],
        "error: option '--permission-mode <mode>' argument 'bogus' is invalid. Allowed choices are acceptEdits, bypassPermissions, default, dontAsk, plan.\n",
    ),
    // cli-GEN-3: a boolean given `=value` is the whole unknown token.
    (
        &["--verbose=bogus", "-p", "hi"],
        "error: unknown option '--verbose=bogus'\n",
    ),
    // V-PARSER-VALUE: a REQUIRED value swallows the next token even when it is
    // option-shaped, and the value is then validated (commander@13.1.0
    // `parseOptions`: `option.required` shifts the next token unconditionally).
    (
        &["--input-format", "--bogus"],
        "error: option '--input-format <format>' argument '--bogus' is invalid. Allowed choices are text, stream-json.\n",
    ),
    (
        &["--effort", "--bogus"],
        "error: option '--effort <level>' argument '--bogus' is invalid. It must be one of: low, medium, high, max\n",
    ),
    // An OPTIONAL value only consumes a token that is not option-shaped, so
    // the flag stays an unknown option (commander's `option.optional` branch).
    (&["--debug", "--bogus"], "error: unknown option '--bogus'\n"),
    // cli-GEN-5.
    (
        &["hello", "there"],
        "error: too many arguments. Expected 1 argument but got 2.\n",
    ),
    // cli-117..121: the four GenericArgs verbs refuse the same way commander does.
    (
        &["setup-token", "--bogus"],
        "error: unknown option '--bogus'\n",
    ),
    (&["agents", "--bogus"], "error: unknown option '--bogus'\n"),
    (&["update", "--bogus"], "error: unknown option '--bogus'\n"),
    (&["install", "--bogus"], "error: unknown option '--bogus'\n"),
    // cli-GEN-4 ordering: the bad value is validated during commander's scan,
    // before the deferred help check and after an earlier --version.
    (
        &["--help", "--input-format", "bogus"],
        "error: option '--input-format <format>' argument 'bogus' is invalid. Allowed choices are text, stream-json.\n",
    ),
    (
        &["--input-format", "bogus", "--version"],
        "error: option '--input-format <format>' argument 'bogus' is invalid. Allowed choices are text, stream-json.\n",
    ),
    (
        &["--bogus", "--input-format", "bogus"],
        "error: option '--input-format <format>' argument 'bogus' is invalid. Allowed choices are text, stream-json.\n",
    ),
    // commander's suggestion trailer for a near-miss long flag.
    (
        &["--hello"],
        "error: unknown option '--hello'\n(Did you mean --help?)\n",
    ),
];

#[test]
fn parse_refusals_match_legacy_bytes() {
    for (argv, expected) in EXACT {
        let output = rust(argv);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{argv:?} must exit 1; stderr={:?}",
            stderr(&output)
        );
        assert!(
            output.stdout.is_empty(),
            "{argv:?} must keep stdout empty; got {:?}",
            stdout(&output)
        );
        assert_eq!(stderr(&output), *expected, "argv {argv:?}");
    }
}

/// V-PARSER-VALUE: commander's required-value rule. Legacy measurement
/// (`bun ./src/bootstrap-entry.ts`, clean HOME, bun 1.4.0): `--agent --version`,
/// `--agent --bogus`, `--agent -1` and `--model --version` all exit WITHOUT
/// printing the version label and without a parse refusal — the option-shaped
/// token is the option's value. clap rejects that token by default, so these
/// rows pin the accept/reject decision, not the session that follows.
#[test]
fn required_option_consumes_an_option_shaped_token() {
    for argv in [
        &["--agent", "--version"][..],
        &["--agent", "--bogus"][..],
        &["--agent", "-1"][..],
        &["--model", "--version"][..],
    ] {
        let output = rust(argv);
        let out = stdout(&output);
        let err = stderr(&output);
        assert!(
            !out.contains("(Claude Code)"),
            "{argv:?} must NOT trigger --version; stdout={out:?}"
        );
        for refusal in ["unknown option", "unexpected argument", "argument missing"] {
            assert!(
                !err.contains(refusal),
                "{argv:?} must parse (no {refusal:?}); stderr={err:?}"
            );
        }
    }
}

/// V-PARSER-VALUE, variadic half: the FIRST value of a variadic option is
/// unconditional, but the run then stops at the next option-shaped token
/// (commander's `activeVariadicOption` only takes `!maybeOption` tokens).
/// Legacy measured: `--tools Read --version` prints the version at rc 0.
#[test]
fn variadic_option_stops_at_a_later_option_shaped_token() {
    let output = rust(&["--tools", "Read", "--version"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), "0.1.0-legacy (Claude Code)\n");
    assert!(output.stderr.is_empty());
}

/// V-PARSER-VALUE, optional half: `--debug [filter]` leaves an option-shaped
/// token alone, so the version still wins (legacy measured rc 0, label).
#[test]
fn optional_value_leaves_an_option_shaped_token_alone() {
    let output = rust(&["--debug", "--version"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), "0.1.0-legacy (Claude Code)\n");
    assert!(output.stderr.is_empty());
}

#[test]
fn version_before_a_bad_value_wins() {
    // cli-GEN-4: `--version` is a registered commander option, so it exits
    // during the scan; a LATER bad value never runs.
    let output = rust(&["--version", "--input-format", "bogus"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), "0.1.0-legacy (Claude Code)\n");
    assert!(output.stderr.is_empty());
}

#[test]
fn help_after_a_leading_separator_prints_the_help_page() {
    // cli-042b: legacy prints the help page at rc 0 for `-- --help`.
    let output = rust(&["--", "--help"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert!(
        stdout(&output).starts_with("Usage:"),
        "expected a help page, got {:?}",
        stdout(&output)
    );
    // `-- -h`, and an option-shaped unknown before the flag, behave the same.
    for argv in [&["--", "-h"][..], &["--", "--bogus", "--help"][..]] {
        let output = rust(argv);
        assert_eq!(output.status.code(), Some(0), "{argv:?}");
        assert!(stdout(&output).starts_with("Usage:"), "{argv:?}");
    }
}
