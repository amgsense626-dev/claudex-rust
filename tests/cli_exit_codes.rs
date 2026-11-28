//! Exit-code and output-stream parity for the CLI's reachable failure paths.
//!
//! Lane r99-exitcodes. Where `tests/cli_fixture.rs` pins the *bytes* of the
//! help / flag surface, this file pins the CONTRACT that a failure path must
//! keep: the numeric exit code and WHICH stream (`stdout` vs `stderr`) the
//! message lands on. Legacy is the spec, so every expectation here carries the
//! legacy oracle it was measured from.
//!
//! ## Oracle
//!
//! Legacy was run as
//! `bun run ./src/bootstrap-entry.ts <argv>` (bun 1.4.0) with an isolated
//! `CLAUDE_CONFIG_DIR` (scratch dir), `CLAUDE_CODE_GIT_BASH_PATH` set to a real
//! `bash.exe`, and a DEAD loopback provider (`ANTHROPIC_BASE_URL=CLAUDEX_BASE_URL=
//! http://127.0.0.1:9`) so nothing reached a provider. Exact commands and full
//! captured bytes: `.loop/r99-exitcodes/LANE-NOTE.md`.
//!
//! ## The one allowed byte difference
//!
//! Legacy's program name is `claudex-legacy` (`src/main.tsx:974`); this port's
//! is `claudex`. That token is normalised on the LEGACY side (never on both),
//! so a port printing some other name still fails. Every `expect_*` below that
//! compares bytes applies it through [`legacy_to_port`].
//!
//! ## What this file deliberately does NOT do
//!
//! * It does not assert the CONTENT of clap-class error text (`unknown option`,
//!   `invalid value`, …). Legacy emits commander's `error: <text>`, this port
//!   emits `claudex: error: <clap text>` plus a tip/usage trailer — a recorded
//!   text divergence (see the low-level `cli_usage_error_shape_*` tests and the
//!   LANE-NOTE hand-back). rc + stream ARE asserted, because those are the
//!   contract.
//! * It does not assert legacy's top-level `--help` bytes: that help body is a
//!   large known divergence that another lane owns. Only rc + stream are pinned.

use std::process::Command;

/// One process run's observable surface.
#[derive(Debug)]
struct Run {
    code: Option<i32>,
    out: String,
    err: String,
}

impl Run {
    fn stdout_is_empty(&self) -> bool {
        self.out.is_empty()
    }
    fn stderr_is_empty(&self) -> bool {
        self.err.is_empty()
    }
}

/// Run the real port binary with an isolated config home. `CLAUDEX_CONFIG_DIR`
/// pins every write into the temp dir, and the two host env vars that change
/// output shape are removed (the recorded session-env distortion) so the result
/// does not depend on the developer's shell.
fn rust(args: &[&str]) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .current_dir(dir.path())
        .env("CLAUDEX_CONFIG_DIR", dir.path().join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.path().join("legacy-absent"))
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .env_remove("NODE_ENV")
        .args(args)
        .output()
        .expect("the claudex binary runs");
    Run {
        code: output.status.code(),
        out: String::from_utf8_lossy(&output.stdout).into_owned(),
        err: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// The only permitted byte difference: legacy's program token.
fn legacy_to_port(text: &str) -> String {
    text.replace("claudex-legacy", "claudex")
}

// ---------------------------------------------------------------------------
// Legacy-measured exact stderr bodies. Each constant is legacy's captured bytes
// (`.loop/r99-exitcodes/`), program token normalised at comparison time.
// ---------------------------------------------------------------------------

/// `-p --replay-user-messages` (`src/main.tsx:1844-1851`, `console.error`).
const LEGACY_REPLAY: &str = "Error: --replay-user-messages requires both --input-format=stream-json and --output-format=stream-json.\n";
/// `--input-format stream-json` with text output (`src/main.tsx:1829-1833`).
const LEGACY_INPUT_ONLY: &str =
    "Error: --input-format=stream-json requires output-format=stream-json.\n";
/// `--setting-sources nosuch` (`src/main.tsx:489-495`).
const LEGACY_SETTING_SOURCES: &str = "Error processing --setting-sources: Invalid setting source: nosuch. Valid options are: user, project, local\n";
/// `mcp add` / `mcp remove` with no name — commander's missing-argument error.
const LEGACY_MCP_MISSING_NAME: &str = "error: missing required argument 'name'\n";
/// `mcp add foo` — the second positional is also required.
const LEGACY_MCP_MISSING_URL: &str = "error: missing required argument 'commandOrUrl'\n";
/// `plugin enable` with no plugin.
const LEGACY_PLUGIN_MISSING_PLUGIN: &str = "error: missing required argument 'plugin'\n";
/// `plugin list extra` — a verb that takes no positional.
const LEGACY_PLUGIN_TOO_MANY: &str =
    "error: too many arguments for 'list'. Expected 0 arguments but got 1.\n";
/// An unknown verb under a verb-owning parent (`mcp`/`auth`/`plugin`).
const LEGACY_UNKNOWN_COMMAND: &str = "error: unknown command 'badverb'\n";

// ---------------------------------------------------------------------------
// The failure paths that reach just the parser / validation layer.
//
// For each: legacy rc, legacy stream, and — when the port matches byte for byte
// after program-name normalisation — the legacy body to compare against.
// ---------------------------------------------------------------------------

/// `(args, legacy_rc, legacy_body_or_None)`. `None` means the port's TEXT is a
/// recorded divergence and only rc + stream are asserted (see file header).
const PARSER_CASES: &[(&[&str], i32, Option<&str>)] = &[
    // Validation class (main.tsx) — byte-identical.
    (
        &["--replay-user-messages", "-p", "hi"],
        1,
        Some(LEGACY_REPLAY),
    ),
    (
        &["--input-format", "stream-json", "-p", "hi"],
        1,
        Some(LEGACY_INPUT_ONLY),
    ),
    (
        &["--setting-sources", "nosuch", "-p", "hi"],
        1,
        Some(LEGACY_SETTING_SOURCES),
    ),
    // Commander value validation (`src/main.tsx:994-1005`): `argParser`
    // lowercases and whitelists effort, `.choices` whitelists thinking. The
    // port's clap sentence has different punctuation, so rc/stream is the
    // contract (ERROR_MATRIX row 8).
    (&["--effort", "auto", "-p", "hi"], 1, None),
    (&["--thinking", "bogus", "-p", "hi"], 1, None),
    // Subcommand grammar class (commander) — byte-identical.
    (&["mcp", "add"], 1, Some(LEGACY_MCP_MISSING_NAME)),
    (&["mcp", "remove"], 1, Some(LEGACY_MCP_MISSING_NAME)),
    (&["mcp", "add", "foo"], 1, Some(LEGACY_MCP_MISSING_URL)),
    (&["plugin", "enable"], 1, Some(LEGACY_PLUGIN_MISSING_PLUGIN)),
    (
        &["plugin", "list", "extra"],
        1,
        Some(LEGACY_PLUGIN_TOO_MANY),
    ),
    (&["mcp", "badverb"], 1, Some(LEGACY_UNKNOWN_COMMAND)),
    (&["auth", "badverb"], 1, Some(LEGACY_UNKNOWN_COMMAND)),
    (&["plugin", "badverb"], 1, Some(LEGACY_UNKNOWN_COMMAND)),
    (
        &["auth", "--bogus"],
        1,
        Some("error: unknown option '--bogus'\n"),
    ),
    // clap-class errors — rc + stream match, TEXT is a recorded divergence.
    (&["--nosuchflag"], 1, None),
    (&["--model"], 1, None),
    (&["--add-dir"], 1, None),
    (&["--permission-mode", "nosuchmode", "-p", "hi"], 1, None),
    (&["--permission-mode", "accept-edits", "-p", "hi"], 1, None),
    (&["--output-format", "nosuchfmt", "-p", "hi"], 1, None),
    (&["--input-format", "nosuchfmt", "-p", "hi"], 1, None),
];

#[test]
fn failure_paths_exit_one_on_stderr() {
    for (args, legacy_rc, _legacy_body) in PARSER_CASES {
        let run = rust(args);
        assert_eq!(
            run.code,
            Some(*legacy_rc),
            "rc for `{}` must equal legacy's {legacy_rc}: stderr={:?}",
            args.join(" "),
            run.err
        );
        assert!(
            run.stdout_is_empty(),
            "`{}`: a failure path must not write stdout: {:?}",
            args.join(" "),
            run.out
        );
        assert!(
            !run.stderr_is_empty(),
            "`{}`: a failure path must write its message to stderr",
            args.join(" ")
        );
    }
}

#[test]
fn byte_exact_failure_bodies_match_legacy() {
    for (args, _rc, legacy_body) in PARSER_CASES {
        let Some(legacy_body) = legacy_body else {
            continue;
        };
        let run = rust(args);
        assert_eq!(
            run.err,
            legacy_to_port(legacy_body),
            "stderr bytes for `{}` must equal legacy's (program token normalised)",
            args.join(" ")
        );
    }
}

// ---------------------------------------------------------------------------
// --help / --version: rc 0, ALL output on stdout, stderr silent, on the root
// and on a subcommand. Measured identically for legacy and the port.
// ---------------------------------------------------------------------------

#[test]
fn root_help_and_version_are_stdout_rc_zero() {
    for args in [&["--help"][..], &["-h"], &["--version"], &["-v"]] {
        let run = rust(args);
        assert_eq!(run.code, Some(0), "`{}` rc", args.join(" "));
        assert!(
            !run.stdout_is_empty(),
            "`{}` must print to stdout: {:?}",
            args.join(" "),
            run.err
        );
        assert!(
            run.stderr_is_empty(),
            "`{}` must keep stderr silent: {:?}",
            args.join(" "),
            run.err
        );
    }
}

#[test]
fn version_line_is_legacy_exact_for_a_bare_version_run() {
    // The zero-import fast path (`bootstrap::classify`) prints legacy's own
    // `(Claudex Legacy)` label; a bare run is byte-identical to legacy.
    let run = rust(&["--version"]);
    assert_eq!(run.out, "0.1.0-legacy (Claudex Legacy)\n");
    assert_eq!(run.code, Some(0));
}

#[test]
fn subcommand_help_is_stdout_rc_zero_and_matches_legacy_body() {
    // `agents --help` / `agents -h`: legacy's commander help block, rc 0,
    // stdout. The body is byte-identical after the program token is normalised
    // (a `-h` alias and a trailing token do not change it). The oracle is
    // inline — NOT an `include_str!` fixture — because this checkout has
    // `core.autocrlf=true`, which would check a text fixture out with CRLF and
    // break a byte comparison; explicit `\n` escapes are edge-safe.
    let legacy_body = "Usage: claudex-legacy agents [options]\n\
         \n\
         List configured agents\n\
         \n\
         Options:\n\
         \x20 -h, --help                   Display help for command\n\
         \x20 --setting-sources <sources>  Comma-separated list of setting sources to load\n\
         \x20                              (user, project, local).\n";
    for args in [
        &["agents", "--help"][..],
        &["agents", "-h"],
        &["agents", "--help", "extra"],
    ] {
        let run = rust(args);
        assert_eq!(run.code, Some(0), "`{}` rc", args.join(" "));
        assert!(run.stderr_is_empty(), "`{}` stderr silent", args.join(" "));
        assert_eq!(
            run.out,
            legacy_to_port(legacy_body),
            "`{}` stdout body",
            args.join(" ")
        );
    }
}

/// `-p --help` also short-circuits to help: rc 0, stdout. (The BODY is the
/// root help, whose bytes are another lane's concern; rc + stream are pinned
/// here.)
#[test]
fn print_with_help_still_prints_help_on_stdout() {
    let run = rust(&["-p", "--help"]);
    assert_eq!(run.code, Some(0));
    assert!(!run.stdout_is_empty());
    assert!(run.stderr_is_empty());
}

// ---------------------------------------------------------------------------
// A verb-owning parent called bare prints its own verb table to STDERR with
// rc 1 (commander's "no subcommand" path). Measured identical for legacy and
// the port after program-name normalisation.
// ---------------------------------------------------------------------------

#[test]
fn bare_parent_verb_table_is_stderr_rc_one() {
    // `mcp` and `plugin` register their own verbs; calling them with no verb is
    // a usage error -> stderr, rc 1 (NOT help-on-stdout).
    for verb in ["mcp", "plugin"] {
        let run = rust(&[verb]);
        assert_eq!(run.code, Some(1), "`{verb}` rc");
        assert!(
            run.stdout_is_empty(),
            "`{verb}` must not print to stdout: {:?}",
            run.out
        );
        assert!(
            run.err.starts_with("Usage: claudex "),
            "`{verb}` must print its verb table to stderr: {:?}",
            run.err
        );
    }
}

// ---------------------------------------------------------------------------
// The stream-json gate: `-p --output-format stream-json` without `--verbose`
// must exit 1 on stderr with legacy's exact sentence (`src/cli/print.ts:787`).
// Legacy's TUI startup hangs in this environment (see LANE-NOTE), so only the
// PORT is asserted here; the sentence is legacy's from source.
// ---------------------------------------------------------------------------

#[test]
fn print_stream_json_requires_verbose_on_stderr() {
    let run = rust(&["-p", "--output-format", "stream-json"]);
    assert_eq!(run.code, Some(1));
    assert!(run.stdout_is_empty());
    assert_eq!(
        run.err,
        "Error: When using --print, --output-format=stream-json requires --verbose\n"
    );
    // With --verbose the gate opens and the run proceeds past validation; with
    // no credentials it then stops at the credential gate, so its stderr must
    // NOT contain the validation sentence (which would mean the gate did not
    // open). Both runs exit 1, so rc alone cannot distinguish them.
    let ok = rust(&["-p", "--output-format", "stream-json", "--verbose"]);
    assert!(
        !ok.err.contains("requires --verbose"),
        "with --verbose the stream-json gate must open; stderr was {:?}",
        ok.err
    );
}

// ---------------------------------------------------------------------------
// A run that reaches provider resolution with no credentials fails rc 1 on
// stderr with the port's credential hint. Legacy's equivalent path hangs in
// this environment, so this pins the PORT's contract only (rc + stream), not
// legacy's bytes.
// ---------------------------------------------------------------------------

#[test]
fn credentialless_print_run_fails_on_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .current_dir(dir.path())
        .env("CLAUDEX_CONFIG_DIR", dir.path().join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.path().join("legacy-absent"))
        .env("CLAUDEX_BASE_URL", "http://127.0.0.1:9")
        .env_remove("CLAUDEX_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .env_remove("NODE_ENV")
        .args(["-p", "hi"])
        .output()
        .expect("claudex runs");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(
        !output.stderr.is_empty(),
        "the credential hint must go to stderr"
    );
}
