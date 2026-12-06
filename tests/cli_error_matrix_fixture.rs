//! Error-surface regression pins for the ENABLED top-level commands.
//!
//! Lane W6. `docs/rust-rewrite/fast100/ERROR_MATRIX.md` records the full
//! 78-case matrix (rc / stdout / stderr for both legacy and the port). This
//! file pins the rows that were byte-identical but had no executable
//! assertion, plus the rc+stream contract for rows whose TEXT is a recorded
//! divergence.
//!
//! Oracle: legacy was run as
//! `bun run ./src/bootstrap-entry.ts <argv>` (bun 1.4.0) on 2026-11-16 from a
//! fresh temp cwd with an isolated `CLAUDE_CONFIG_DIR`, a dead loopback
//! provider (`ANTHROPIC_BASE_URL=http://127.0.0.1:9`), no credentials and
//! `stdin=/dev/null`. The raw captures are `E:/agent/tmp/r43/legacy_matrix.txt`
//! and `.../rust_matrix.txt` (outside the repo).
//!
//! Two classes:
//!
//! * [`EXACT`] — legacy and the port produce the same stderr bytes, so the
//!   whole message is asserted.
//! * [`CONTRACT`] — rc and stream agree but the wording differs (the port adds
//!   a `codeness: ` prefix or renders a usage line where legacy prints
//!   commander's sentence). Those rows assert the contract only; asserting the
//!   port's wording as "legacy's" would bless a known divergence.
//!
//! `DIFF` rows from the matrix are deliberately absent: they differ in rc or
//! stream, so a regression test would either pin the wrong behavior or start
//! red. The executable repro for each is the argv in ERROR_MATRIX.md §3-§5.

use serde_json::Value;
use std::process::{Command, Output};

/// One process run with an isolated config home. Mirrors `cli_exit_codes.rs`:
/// `CODENESS_CONFIG_DIR` pins writes into the temp dir and the two env vars that
/// change output shape are removed so the result does not depend on the shell.
fn rust(args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir.path())
        .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.path().join("legacy-absent"))
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .env_remove("NODE_ENV")
        .args(args)
        .output()
        .expect("the codeness binary runs")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

// ---------------------------------------------------------------------------
// EXACT: legacy-measured stderr bytes, compared in full.
//
// Each row carries the legacy source that produces the sentence. Commander's
// subcommand grammar supplies the `error: …` lines; the action bodies supply
// the rest.
// ---------------------------------------------------------------------------

/// `(argv, legacy stderr)`. Legacy and the port agree byte for byte on every
/// row, so the whole stream is the assertion.
const EXACT: &[(&[&str], &str)] = &[
    // commander unknown-option / arity errors (main.tsx command registration).
    // `agents --bogus` is NOT here: the port renders its own usage line for the
    // agents scanner (see CONTRACT), while legacy prints commander's sentence.
    (&["doctor", "--bogus"], "error: unknown option '--bogus'\n"),
    (
        &["doctor", "extra"],
        "error: too many arguments for 'doctor'. Expected 0 arguments but got 1.\n",
    ),
    (
        &["auth", "login", "--email"],
        "error: option '--email <email>' argument missing\n",
    ),
    // mcp option values (`services/mcp/utils.ts:306,318`).
    (
        &["mcp", "add", "foo", "bar", "--transport", "bogus"],
        "Invalid transport type: bogus. Must be one of: stdio, sse, http\n",
    ),
    (
        &["mcp", "add", "foo", "bar", "--scope", "bogus"],
        "Invalid scope: bogus. Must be one of: local, user, project, dynamic, enterprise, claudeai, managed\n",
    ),
    // The scope is validated before the server is looked up.
    (
        &["mcp", "remove", "nosuch", "--scope", "bogus"],
        "Invalid scope: bogus. Must be one of: local, user, project, dynamic, enterprise, claudeai, managed\n",
    ),
    // `cli/handlers/mcp.tsx:199` for the lookup, `services/mcp/config.ts:663`
    // for the JSON document. The doubled colon in the latter is legacy's own
    // text.
    (
        &["mcp", "get", "nosuchserver"],
        "No MCP server found with name: nosuchserver\n",
    ),
    (
        &["mcp", "add-json", "foo", "badjson"],
        "Invalid configuration: : Invalid input\n",
    ),
    (
        &["mcp", "add-json", "foo", "{}"],
        "Invalid configuration: : Invalid input\n",
    ),
    (
        &["mcp", "add-json"],
        "error: missing required argument 'name'\n",
    ),
    (&["mcp", "get"], "error: missing required argument 'name'\n"),
    // `-e` / `--header` value parsing (`src/utils/envUtils.ts:83`,
    // `src/services/mcp/utils.ts:332,341`): the sentences are legacy's own.
    (
        &["mcp", "add", "foo", "bar", "-e", "BAD"],
        "Invalid environment variable format: BAD, environment variables should be added as: -e KEY1=value1 -e KEY2=value2\n",
    ),
    (
        &["mcp", "add", "foo", "bar", "--header", "bad"],
        "Invalid header format: \"bad\". Expected format: \"Header-Name: value\"\n",
    ),
    (
        &["mcp", "add", "foo", "bar", "--header", ": v"],
        "Invalid header: \": v\". Header name cannot be empty.\n",
    ),
    // plugin grammar (main.tsx:4155-4273).
    (
        &["plugin", "install"],
        "error: missing required argument 'plugin'\n",
    ),
    (
        &["plugin", "validate"],
        "error: missing required argument 'path'\n",
    ),
    (
        &["plugin", "marketplace", "add"],
        "error: missing required argument 'source'\n",
    ),
    (
        &["plugin", "marketplace", "remove"],
        "error: missing required argument 'name'\n",
    ),
    // `--settings` JSON parse (`src/main.tsx:437-443`): safeParseJSON failing
    // prints this exact line. Reachable before any settings/config work.
    (
        &["-p", "--settings", "{\"a\":}", "hi"],
        "Error: Invalid JSON provided to --settings\n",
    ),
    // System prompt exclusivity (`src/main.tsx:1350-1354`, `:1371-1375`).
    (
        &[
            "-p",
            "--system-prompt",
            "a",
            "--system-prompt-file",
            "b",
            "hi",
        ],
        "Error: Cannot use both --system-prompt and --system-prompt-file. Please use only one.\n",
    ),
    (
        &[
            "-p",
            "--append-system-prompt",
            "a",
            "--append-system-prompt-file",
            "b",
            "hi",
        ],
        "Error: Cannot use both --append-system-prompt and --append-system-prompt-file. Please use only one.\n",
    ),
];

#[test]
fn enabled_command_usage_errors_are_legacy_exact() {
    for (args, legacy_stderr) in EXACT {
        let output = rust(args);
        assert_eq!(
            output.status.code(),
            Some(1),
            "`{}` rc; stderr={:?}",
            args.join(" "),
            stderr(&output)
        );
        assert!(
            stdout(&output).is_empty(),
            "`{}` must not write stdout: {:?}",
            args.join(" "),
            stdout(&output)
        );
        assert_eq!(
            stderr(&output),
            *legacy_stderr,
            "stderr bytes for `{}` must equal legacy's",
            args.join(" ")
        );
    }
}

// ---------------------------------------------------------------------------
// CONTRACT: rc=1, stderr only, message non-empty. The TEXT is a recorded
// divergence (ERROR_MATRIX §3, `TEXT` rows); rc + stream is what the port
// promises until the owning lane resolves the wording.
// ---------------------------------------------------------------------------

const CONTRACT: &[&[&str]] = &[
    // The agents scanner prints `codeness: usage: codeness agents … (got …)`
    // where legacy prints commander's `error: unknown option …`.
    &["agents", "--bogus"],
    // `--setting-sources` on the agents subcommand: legacy wraps the config
    // error (`main.tsx:489-495`), the port prints the inner sentence only.
    &["agents", "--setting-sources"],
    &["agents", "--setting-sources", "bogus"],
    &["agents", "extra"],
    // Usage-line wording differs (`codeness: usage: …` vs commander's sentence).
    &["install", "--bogus"],
    &["update", "--bogus"],
    &["update", "extra"],
    // Plugin action errors: legacy uses `× Failed to …` / bespoke sentences.
    &["plugin", "disable"],
    &["plugin", "disable", "--all", "foo"],
    &["plugin", "disable", "--scope", "bogus", "foo"],
    &["plugin", "enable", "nosuchplugin"],
    &["plugin", "uninstall", "nosuchplugin"],
    // setup-token advertises `--authorization-code`; the usage line differs.
    &["setup-token", "--bogus"],
    &["setup-token", "extra"],
];

#[test]
fn enabled_command_text_divergences_keep_the_rc_and_stream_contract() {
    for args in CONTRACT {
        let output = rust(args);
        assert_eq!(
            output.status.code(),
            Some(1),
            "`{}` rc; stderr={:?}",
            args.join(" "),
            stderr(&output)
        );
        assert!(
            stdout(&output).is_empty(),
            "`{}` must not write stdout: {:?}",
            args.join(" "),
            stdout(&output)
        );
        assert!(
            !stderr(&output).is_empty(),
            "`{}` must write its message to stderr",
            args.join(" ")
        );
    }
}

/// Missing file paths: legacy resolves the flag value lexically and prints the
/// resolved path (`src/main.tsx:456-469`, `:1356-1389`). The path is
/// per-invocation, so these rows cannot live in the static [`EXACT`] table.
#[test]
fn missing_file_paths_use_the_legacy_sentences() {
    // A value that only starts with `{` is a path, not JSON.
    let settings = rust(&["-p", "--settings", "{", "hi"]);
    assert_eq!(settings.status.code(), Some(1), "{}", stderr(&settings));
    let text = stderr(&settings);
    assert!(
        text.starts_with("Error: Settings file not found: "),
        "stderr was {text:?}"
    );
    assert!(text.trim_end().ends_with('{'), "stderr was {text:?}");

    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing-system.txt");
    let base = rust(&[
        "-p",
        "--system-prompt-file",
        missing.to_str().unwrap(),
        "hi",
    ]);
    assert_eq!(base.status.code(), Some(1), "{}", stderr(&base));
    assert_eq!(
        stderr(&base),
        format!(
            "Error: System prompt file not found: {}\n",
            missing.display()
        )
    );

    let append = rust(&[
        "-p",
        "--append-system-prompt-file",
        missing.to_str().unwrap(),
        "hi",
    ]);
    assert_eq!(append.status.code(), Some(1), "{}", stderr(&append));
    assert_eq!(
        stderr(&append),
        format!(
            "Error: Append system prompt file not found: {}\n",
            missing.display()
        )
    );
}

// ---------------------------------------------------------------------------
// ERROR_MATRIX §4/§5: runtime/session and non-interactive refusals.
//
// These rows had a citation in the matrix but no executable assertion at the
// CLI boundary. Unlike the parser rows above they run AFTER the credential gate
// and, for §5, after the provider client exists — so they need a key that
// satisfies the gate plus a dead provider URL, otherwise a regression that
// skips the refusal reaches the real network. The dead URL is unreachable
// (`http://127.0.0.1:9`, discard port), so any such fallthrough fails fast
// instead of hanging.
// ---------------------------------------------------------------------------

/// Run the real binary from `dir` with credentials present and every provider
/// base URL pointed at a discard port. `extra_env` is applied last, so a case
/// can opt into a gated command (`DISABLE_LOGIN_COMMAND`).
fn rust_with_credentials(
    dir: &std::path::Path,
    extra_env: &[(&str, &str)],
    args: &[&str],
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("codeness-home"))
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy-home"))
        .env("HOME", dir.join("home"))
        .env("USERPROFILE", dir.join("home"))
        .env("CODENESS_API_KEY", "matrix-fixture-key")
        .env("CODENESS_BASE_URL", "http://127.0.0.1:9")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        // The compat/custom-endpoint route requires a model once it has a base
        // URL. These cases pin error/pre-provider surfaces, so give the route a
        // concrete id instead of stopping at model resolution first.
        //
        // The native name, not `ANTHROPIC_MODEL`: startup DELETES an inherited
        // `ANTHROPIC_MODEL` (`config::reset_persisted_provider_env`, porting
        // `managedEnv.ts:207-209`), so a value that must reach provider
        // resolution has to arrive on a name the reset does not own.
        // `CODENESS_MODEL` survives and ranks above it in the resolver anyway.
        .env("CODENESS_MODEL", "claude-sonnet-4-6")
        // Every case here pins an error or pre-provider surface. A resolved
        // model makes the run reach the dead loopback provider, and the default
        // ten-retry backoff would spend half a minute per case (the whole target
        // went from ~2 s to ~400 s). One attempt still produces the failure
        // these rows assert.
        .env("CLAUDE_CODE_MAX_RETRIES", "0")
        .env_remove("NODE_ENV")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN");
    for (key, value) in extra_env {
        command.env(key, value);
    }
    command
        .args(args)
        .output()
        .expect("the codeness binary runs")
}

/// §4 `--continue` 无会话. `rust/main.rs:17181-17199` bails with the
/// `with_context` sentence; `main` prefixes run errors with `codeness: `
/// (`main.rs:61-69`), the prefix the matrix distinguishes from the `Error: `
/// validation family. The directory is the run's cwd, so the assertion pins the
/// shape and the trailing cause rather than a machine-specific path.
#[test]
fn continue_without_a_session_is_refused_before_provider_setup() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let output = rust_with_credentials(&work, &[], &["-p", "--continue", "hi"]);

    assert_eq!(
        output.status.code(),
        Some(1),
        "`-p --continue` with no session must exit 1; stderr={:?}",
        stderr(&output)
    );
    assert!(
        stdout(&output).is_empty(),
        "the refusal must not write stdout: {:?}",
        stdout(&output)
    );
    let message = stderr(&output);
    assert_eq!(
        message.lines().count(),
        1,
        "one sentence, one line: {message:?}"
    );
    assert!(
        message.starts_with("codeness: --continue found no session in this working directory ("),
        "legacy's sentence must survive: {message:?}"
    );
    assert!(
        message.ends_with("): no legacy JSONL transcript was found for this working directory\n"),
        "the legacy-store cause must survive: {message:?}"
    );
    assert!(
        !message.contains("set CODENESS_API_KEY"),
        "the refusal must be the session lookup, not the credential gate: {message:?}"
    );
}

/// §4 互斥 session 选项: the startup-time refusals in `validation.rs:253-309`.
/// Every row is `Error: <legacy sentence>` on stderr with rc 1 and empty stdout
/// (`src/main.tsx:1824-1865`); validation runs before the credential gate, so
/// no key is supplied and a regression that moved a rule later would fail on
/// the credential text instead of passing.
const SESSION_EXCLUSIVITY: &[(&[&str], &str)] = &[
    (
        &["-p", "--continue", "--resume", "abc", "hi"],
        "Error: --continue and --resume cannot be combined\n",
    ),
    (
        &["-p", "--session-id", "new", "--resume", "old", "hi"],
        "Error: --session-id with --resume or --continue requires --fork-session\n",
    ),
    (
        &[
            "-p",
            "--resume",
            "old",
            "--rewind-to",
            "2",
            "--fork-session",
            "hi",
        ],
        "Error: --rewind-to and --fork-session cannot be combined: choose which history to modify\n",
    ),
];

#[test]
fn session_option_exclusivity_is_rejected_before_startup() {
    for (args, expected) in SESSION_EXCLUSIVITY {
        let output = rust(args);
        assert_eq!(
            output.status.code(),
            Some(1),
            "`{}` rc; stderr={:?}",
            args.join(" "),
            stderr(&output)
        );
        assert!(
            stdout(&output).is_empty(),
            "`{}` must not write stdout: {:?}",
            args.join(" "),
            stdout(&output)
        );
        assert_eq!(
            stderr(&output),
            *expected,
            "`{}` must print legacy's validation sentence",
            args.join(" ")
        );
    }
}

/// `--fork-session` is legacy's plain boolean and has no dependency check
/// (`src/main.tsx:982`); the port removed its earlier Rust-only refusal. A row
/// in [`SESSION_EXCLUSIVITY`] would re-bless that divergence, so this pins the
/// current behaviour: parsing reaches startup instead of a validation error.
#[test]
fn fork_session_without_resume_is_not_rejected_by_validation() {
    let output = rust(&["-p", "--fork-session", "hi"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        !stderr(&output).contains("--fork-session requires --resume or --continue"),
        "the removed Rust-only refusal came back: {}",
        stderr(&output)
    );
}

/// §5 非交互 slash 拒绝. A headless `-p` run advertises and DISPATCHES only the
/// fourteen commands in `slash::HEADLESS_SLASH_COMMANDS`; every other
/// command-shaped prompt — `/login`, `/mobile`, `/status`, … — takes the
/// unknown-skill path (`result: "Unknown skill: <name>"`, rc 0), probed against
/// legacy's `src/bootstrap-entry.ts` on 2026-11-24 (`rust/main.rs:3257`,
/// `rust/slash.rs:30`). The gate/arity refusals for `/login` and `/mobile` are
/// dispatch-level behaviour, covered by `slash::tests` and `commands::tests`
/// against the dispatcher directly; a `-p` run never reaches them, so this test
/// pins the surface boundary instead of a handler sentence it cannot produce.
///
/// Control: `/mobile` (no argument, which dispatch would serve locally) takes the
/// same unknown-skill path, proving the reduced headless surface — not a broken
/// dispatcher — is what answers these prompts.
#[test]
fn non_interactive_slash_refusals_name_their_cause() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    for (label, extra_env, prompt) in [
        (
            "gated /login",
            &[("DISABLE_LOGIN_COMMAND", "1")][..],
            "/login",
        ),
        ("/mobile android", &[][..], "/mobile android"),
        ("bare /mobile", &[][..], "/mobile"),
    ] {
        let output = rust_with_credentials(&work, extra_env, &["-p", prompt]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{label}: a command outside the headless surface exits 0; stdout={:?} stderr={:?}",
            stdout(&output),
            stderr(&output)
        );
        let name = prompt
            .trim_start_matches('/')
            .split_whitespace()
            .next()
            .unwrap();
        assert_eq!(
            stdout(&output).trim(),
            format!("Unknown skill: {name}"),
            "{label}: the headless surface must answer with legacy's unknown-skill line"
        );
        assert_eq!(
            stderr(&output).trim(),
            "",
            "{label}: an unknown skill is not an error on stderr"
        );
    }
}

/// `--session-id` parity (`src/main.tsx:1291-1305`): must be a UUID, and a
/// UUID that already has a session file is refused before provider setup.
/// `--settings ""` is ignored by legacy (`if (settingsFile)`), not rejected.
#[test]
fn session_id_and_empty_settings_follow_legacy_validation() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    let invalid = rust_with_credentials(&work, &[], &["--session-id", "not-a-uuid", "-p", "hi"]);
    assert_eq!(invalid.status.code(), Some(1));
    assert_eq!(
        stderr(&invalid),
        "Error: Invalid session ID. Must be a valid UUID.\n"
    );

    let id = "11111111-1111-1111-1111-111111111111";
    let _first = rust_with_credentials(&work, &[], &["--session-id", id, "-p", "hi"]);
    let existing = rust_with_credentials(&work, &[], &["--session-id", id, "-p", "hi"]);
    assert_eq!(existing.status.code(), Some(1));
    assert_eq!(
        stderr(&existing),
        "Error: Session ID 11111111-1111-1111-1111-111111111111 is already in use.\n"
    );

    let empty_settings = rust_with_credentials(&work, &[], &["--settings", "", "-p", "hi"]);
    assert_eq!(empty_settings.status.code(), Some(1));
    assert!(
        !stderr(&empty_settings).contains("--settings must be a file path or a JSON object"),
        "empty --settings must be ignored, not rejected: {:?}",
        stderr(&empty_settings)
    );
}

/// ERROR_MATRIX row 10: a provider failure under
/// `-p --output-format stream-json --verbose` still writes exactly ONE result
/// envelope to stdout (`src/cli/print.ts:2428-2436`, `:4845-4855`) and exits 1.
/// The envelope's fields are the CONTRACT; the transport failure text on
/// stderr stays legacy's formatAPIError rendering.
#[test]
fn stream_json_provider_failure_writes_one_error_envelope() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let output = rust_with_credentials(
        &work,
        // The envelope shape is retry-independent; pinning retries to 0 keeps
        // the dead-provider refusal from spending the 10-retry backoff budget.
        &[("CLAUDE_CODE_MAX_RETRIES", "0")],
        &[
            "-p",
            "--verbose",
            "--output-format",
            "stream-json",
            "--no-session-persistence",
            "hi",
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "a provider failure exits 1; stderr={:?}",
        stderr(&output)
    );
    let lines: Vec<Value> = stdout(&output)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("stdout line is not JSON ({error}): {line:?}"))
        })
        .collect();
    let results: Vec<&Value> = lines
        .iter()
        .filter(|value| value["type"] == "result")
        .collect();
    assert_eq!(
        results.len(),
        1,
        "exactly one result envelope; stdout lines were {lines:#?}"
    );
    let result = results[0];
    assert_eq!(result["subtype"], "error_during_execution");
    assert_eq!(result["is_error"], true);
    assert_eq!(result["num_turns"], 0);
}
