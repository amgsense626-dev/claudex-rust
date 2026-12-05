//! 24h Windows parity lane W4 (CLI/services) black-box fixtures.
//!
//! Scope: the CLI-surface closures this lane could land without touching
//! `main.rs` — the `--permission-mode` row the hidden `--help-all` page renders,
//! the help path of the verbs whose legacy fast path is gone from this restored
//! build, and the `--update` flag form bootstrap now rewrites into the real
//! `update` subcommand. Every case spawns the real `codeness` binary
//! (`CARGO_BIN_EXE_codeness`) in an isolated temp cwd/config home with stdin
//! `/dev/null`, so nothing reads the operator's `~/.codeness` or reaches a
//! provider.
//!
//! The `--tmux` cases pin legacy's three distinct answers to that bundle of
//! argv shapes: the boolean flag without a worktree (`src/main.tsx:1176-1178`),
//! the boolean flag with one (`src/main.tsx:1181-1183` and the entrypoint fast
//! path at `src/entrypoints/cli.tsx:249-274`), and the `--tmux=<value>`
//! spellings (`src/main.tsx:3818` declares a BOOLEAN option, so commander's
//! `--name=value` arm never matches and the whole token is unknown).
//!
//! The `--` separator cases split the same three answers: the entrypoint scan is
//! a position-blind `args.includes`, so a worktree/tmux literal behind the
//! separator still opens the fast path, while the action body only sees what
//! commander parsed. `tests/cli_parity_24h.rs`'s separator tests pin the fast
//! path; the action-body half (`--tmux -- -wfoo`) is decided in `main.rs` and is
//! documented there.
//!
//! Oracle (measured 2026-11-17, bun 1.4.0):
//!
//! * `bun run ./src/bootstrap-entry.ts --help` prints the 67-line legacy page;
//!   its `--permission-mode` row is
//!   `--permission-mode <mode>  Permission mode to use for the session
//!   (choices: "acceptEdits", "bypassPermissions", "default", "dontAsk", "plan")`
//!   (`src/main.tsx:994`, captured at `tests/golden/fast100/legacy_help.txt:43`).
//! * `feature()` is false for every gated fast path in this restore
//!   (`TEMPLATES`, `BYOC_ENVIRONMENT_RUNNER`, `SELF_HOSTED_RUNNER`, `DAEMON`,
//!   `BG_SESSIONS`, `CHICAGO_MCP`, `DUMP_SYSTEM_PROMPT`, `BRIDGE_MODE`,
//!   `TRANSCRIPT_CLASSIFIER`), and `new|template|environment-runner|
//!   self-hosted-runner|daemon --help` answers the same top-level page as a
//!   verb that does not exist — which is what
//!   [`gated_service_help_falls_back_to_the_top_level_page`] pins.
//! * `update --help` / `upgrade --help` print the registered commander command
//!   (`src/main.tsx:4368`), not the unknown-verb fallback.
//! * A standalone `--update`/`--upgrade` is rewritten into the `update`
//!   subcommand before classification (`src/entrypoints/cli.tsx:277-279`), so
//!   it runs the real update command instead of a service stub; with
//!   `NODE_ENV=development` that command takes its no-network branch
//!   (`src/cli/update.ts:109-116`) and is safe to assert black-box.
//!
//! The still-unimplemented `--claude-in-chrome-mcp` reachable service is
//! triaged with `file:line` evidence in `.loop/24h/W4-services.tsv`; it is
//! deliberately NOT asserted as working here, and no test in this file treats
//! an `unavailable` stub as parity.

use std::process::{Command, Stdio};

struct Observed {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Run the binary in an isolated temp cwd. Config roots are pinned to the temp
/// dir and credential-like variables are removed so no case can reach the
/// operator's home or a provider.
fn run(args: &[&str]) -> (Observed, tempfile::TempDir) {
    run_with_env(args, &[])
}

/// [`run`] plus extra environment variables, applied after the isolation
/// scrub so a case can opt into a legacy-visible build flag such as
/// `NODE_ENV=development`.
fn run_with_env(args: &[&str], envs: &[(&str, &str)]) -> (Observed, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(dir.path())
        .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.path().join("legacy-config"))
        .env_remove("CODENESS_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("CODENESS_BASE_URL")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("NODE_ENV")
        .stdin(Stdio::null())
        .args(args);
    for (name, value) in envs {
        command.env(name, value);
    }
    let output = command
        .output()
        .expect("the codeness binary under test runs");
    (
        Observed {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        },
        dir,
    )
}

/// Whitespace-flattened stdout: clap wraps the help text at the terminal width,
/// so the legacy row is only contiguous after the line breaks are removed.
fn flatten(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn help_all_renders_legacy_permission_mode_row() {
    let (page, _dir) = run(&["--help-all"]);
    assert_eq!(page.code, Some(0), "--help-all: stderr {:?}", page.stderr);
    let flat = flatten(&page.stdout);
    assert!(
        flat.contains("--permission-mode <mode>"),
        "the expanded page lost clap's lowercase placeholder: {flat}"
    );
    assert!(
        flat.contains(
            "Permission mode to use for the session (choices: \"acceptEdits\", \"bypassPermissions\", \"default\", \"dontAsk\", \"plan\")"
        ),
        "the expanded page lost legacy's description/choices: {flat}"
    );
    // `auto` is the port's internal classifier spelling. Legacy's CLI domain has
    // five values (`src/types/permissions.ts:16-38` adds `auto` only under the
    // false `TRANSCRIPT_CLASSIFIER` build feature), so the advertised page must
    // keep it out even though the parser still accepts it. Quoted choices only
    // appear on this row, so a quoted `"auto"` would be the leak.
    assert!(
        !flat.contains("\"auto\""),
        "auto must not be advertised as a permission mode: {flat}"
    );
}

#[test]
fn top_level_help_keeps_the_legacy_permission_mode_row() {
    let (page, _dir) = run(&["--help"]);
    assert_eq!(page.code, Some(0), "--help: stderr {:?}", page.stderr);
    assert!(
        page.stdout.contains(
            "--permission-mode <mode>                          Permission mode to use for the session (choices: \"acceptEdits\", \"bypassPermissions\", \"default\", \"dontAsk\", \"plan\")"
        ),
        "the static legacy page changed:\n{}",
        page.stdout
    );
    assert!(
        !page.stdout.contains("PERMISSION_MODE"),
        "clap's uppercase placeholder leaked into the static page"
    );
}

#[test]
fn permission_mode_auto_parses_but_needs_an_approval_engine() {
    let (run_auto, _dir) = run(&["--permission-mode", "auto", "-p", "hi"]);
    assert_eq!(
        run_auto.code,
        Some(1),
        "auto without bypass must fail before any provider work: {:?}",
        run_auto.stderr
    );
    assert!(
        run_auto
            .stderr
            .contains("permission mode auto requires an approval engine"),
        "stderr: {:?}",
        run_auto.stderr
    );
    // The parser still accepts the spelling for the internal spawn path
    // (`swarm/teammate.rs` pushes `--permission-mode auto`); only the resolver
    // refuses it.
    let (bad, _dir) = run(&["--permission-mode", "bogus", "-p", "hi"]);
    assert_eq!(bad.code, Some(1));
    assert!(
        bad.stderr
            .contains("invalid value 'bogus' for '--permission-mode"),
        "stderr: {:?}",
        bad.stderr
    );
}

#[test]
fn update_and_upgrade_help_share_the_registered_usage() {
    let (update, _dir) = run(&["update", "--help"]);
    let (upgrade, _dir) = run(&["upgrade", "--help"]);
    assert_eq!(update.code, Some(0), "update --help: {:?}", update.stderr);
    assert_eq!(
        upgrade.code,
        Some(0),
        "upgrade --help: {:?}",
        upgrade.stderr
    );
    for page in [&update.stdout, &upgrade.stdout] {
        assert!(
            page.contains("Usage: codeness update|upgrade [options]"),
            "page: {page}"
        );
        assert!(
            page.contains("Check for updates and install if available"),
            "page: {page}"
        );
    }
    assert_eq!(
        update.stdout, upgrade.stdout,
        "the clap alias must inherit the same help bytes"
    );
}

/// A bare `--update` is rewritten into the `update` subcommand before
/// classification, so it must reach `update_command`, not the old
/// `CodeNess update is unavailable in this build` fast-path stub.
/// `NODE_ENV=development` pins the no-network branch (`update.ts:109-116`), so
/// the case cannot hit a release feed or mutate the isolated config home.
#[test]
fn update_flag_reaches_the_update_command_instead_of_a_stub() {
    for flag in ["--update", "--upgrade"] {
        let (observed, _dir) = run_with_env(&[flag], &[("NODE_ENV", "development")]);
        assert_eq!(
            observed.code,
            Some(1),
            "{flag}: the development branch exits 1; stderr {:?}",
            observed.stderr
        );
        assert!(
            !observed.stderr.contains("unavailable in this build"),
            "{flag} still hits the service stub: {:?}",
            observed.stderr
        );
        assert!(
            observed
                .stdout
                .contains("Warning: Cannot update development build"),
            "{flag} did not reach the update command: {:?}",
            observed.stdout
        );
    }
}

#[test]
fn gated_service_help_falls_back_to_the_top_level_page() {
    let (top, _dir) = run(&["--help"]);
    assert_eq!(top.code, Some(0));
    for verb in [
        "new",
        "template",
        "environment-runner",
        "self-hosted-runner",
        "daemon",
    ] {
        let (page, _dir) = run(&[verb, "--help"]);
        assert_eq!(page.code, Some(0), "{verb} --help: {:?}", page.stderr);
        assert_eq!(
            page.stdout, top.stdout,
            "{verb} --help must answer the top-level page, as the runnable legacy build does"
        );
    }
}

/// A bare `--tmux` never enters legacy's entrypoint tmux fast path
/// (`src/entrypoints/cli.tsx:249` also requires a worktree flag), so commander's
/// action refuses it first: `src/main.tsx:1176-1178` writes this line to stderr
/// and exits 1. `chalk.red` emits no ANSI on a pipe, so the bytes are plain.
#[test]
fn tmux_without_worktree_prints_the_legacy_requirement_error() {
    let (observed, _dir) = run(&["--tmux"]);
    assert_eq!(observed.code, Some(1), "stderr {:?}", observed.stderr);
    assert_eq!(observed.stderr, "Error: --tmux requires --worktree\n");
    assert_eq!(observed.stdout, "", "the refusal is stderr-only");
}

/// With a worktree flag present legacy's entrypoint fast path wins the race and
/// answers through `exitWithError` (`src/utils/worktree.ts:1188`, printed by
/// `src/utils/process.ts:38-43`); `src/main.tsx:1181` carries the same text for
/// the action-body arm. All three worktree spellings legacy's fast path tests
/// (`cli.tsx:250`: `-w`, `--worktree`, `--worktree=<name>`) take that path.
#[test]
fn tmux_with_worktree_prints_the_legacy_windows_refusal() {
    for argv in [
        &["--tmux", "--worktree"][..],
        &["--tmux", "-w"][..],
        &["--tmux", "--worktree=topic"][..],
    ] {
        let (observed, _dir) = run(argv);
        assert_eq!(
            observed.code,
            Some(1),
            "{argv:?}: stderr {:?}",
            observed.stderr
        );
        assert_eq!(
            observed.stderr, "Error: --tmux is not supported on Windows\n",
            "{argv:?}"
        );
        assert_eq!(observed.stdout, "", "{argv:?}: the refusal is stderr-only");
    }
}

/// `--tmux` is declared BOOLEAN (`src/main.tsx:3818`); its help text only
/// advertises the `--tmux=classic` spelling. Commander accepts `--name=value`
/// solely for required/optional options (`commander/lib/command.js:1802-1808`),
/// so the whole token falls into the unknown bucket and is reported verbatim
/// (`:1812`, `:2095`): measured `error: unknown option '--tmux=classic'`, rc 1.
///
/// Without the bootstrap fix this port answered `Error: --tmux requires
/// --worktree` — it read the spelling as the flag plus a value.
///
/// RESIDUAL: commander prints the sentence alone, and this port's clap arm now
/// adds no program prefix either, so rc, stream and the
/// `error: unknown option '…'` line match byte for byte. Only clap's own
/// wording/usage trailer could differ, and this reshape carries no usage block.
#[test]
fn tmux_with_a_value_is_the_unknown_option_legacy_reports() {
    let (observed, _dir) = run(&["--tmux=classic"]);
    assert_eq!(observed.code, Some(1), "stderr {:?}", observed.stderr);
    assert_eq!(observed.stderr, "error: unknown option '--tmux=classic'\n");
    assert!(
        !observed.stderr.contains("--tmux requires --worktree"),
        "the valued spelling must not reach the worktree validation: {:?}",
        observed.stderr
    );
    assert_eq!(observed.stdout, "", "the refusal is stderr-only");

    // `--tmux=<other>` is not one of legacy's two literal tmux spellings
    // (`cli.tsx:249`), so it is unknown with or without a worktree.
    for argv in [&["--tmux=other"][..], &["--worktree", "--tmux=other"][..]] {
        let (observed, _dir) = run(argv);
        assert_eq!(
            observed.code,
            Some(1),
            "{argv:?}: stderr {:?}",
            observed.stderr
        );
        assert_eq!(
            observed.stderr, "error: unknown option '--tmux=other'\n",
            "{argv:?}"
        );
        assert_eq!(observed.stdout, "", "{argv:?}: the refusal is stderr-only");
    }
}

/// `--tmux=classic` is the one valued spelling legacy's entrypoint fast path
/// recognises (`cli.tsx:249`), so next to a worktree flag it must keep the
/// Windows refusal instead of becoming a parser error.
#[test]
fn tmux_classic_with_a_worktree_flag_keeps_the_windows_refusal() {
    for argv in [
        &["--worktree", "--tmux=classic"][..],
        &["--tmux=classic", "-w"][..],
        &["--worktree=topic", "--tmux=classic"][..],
    ] {
        let (observed, _dir) = run(argv);
        assert_eq!(
            observed.code,
            Some(1),
            "{argv:?}: stderr {:?}",
            observed.stderr
        );
        assert_eq!(
            observed.stderr, "Error: --tmux is not supported on Windows\n",
            "{argv:?}"
        );
        assert_eq!(observed.stdout, "", "{argv:?}: the refusal is stderr-only");
    }
}

/// The entrypoint fast-path scan is a position-blind `args.includes`
/// (`src/entrypoints/cli.tsx:249-250`): a `--worktree`/`--tmux` literal behind
/// the `--` separator still opens the tmux worktree path, so all four shapes
/// answer through `src/utils/worktree.ts:1188`. Measured with bun 1.4.0 on
/// `src/bootstrap-entry.ts` — same bytes, rc 1, stderr only.
///
/// This pins the scan against a separator-aware truncation: truncating at the
/// first `--` would hand `--tmux -- --worktree` and `--worktree -- --tmux` to
/// the parser, which runs worktree setup instead of refusing.
///
/// The one shape where legacy does NOT print this text is `--tmux -- -wfoo`:
/// `-wfoo` is none of the three literals, so the action body answers
/// `Error: --tmux requires --worktree` instead. That shape is blocked here
/// because the choice between the two refusals is made in `main.rs` from the
/// raw token list (`main.rs`'s `has_worktree_flag` counts a `-w<name>`
/// operand behind `--`), not in `bootstrap::classify`.
#[test]
fn tmux_fast_path_answers_from_behind_the_separator() {
    for argv in [
        &["--tmux", "--", "--worktree"][..],
        &["--tmux", "--", "--worktree=topic"][..],
        &["--worktree", "--", "--tmux"][..],
        &["--tmux=classic", "--", "--worktree"][..],
    ] {
        let (observed, _dir) = run(argv);
        assert_eq!(
            observed.code,
            Some(1),
            "{argv:?}: stderr {:?}",
            observed.stderr
        );
        assert_eq!(
            observed.stderr, "Error: --tmux is not supported on Windows\n",
            "{argv:?}"
        );
        assert_eq!(observed.stdout, "", "{argv:?}: the refusal is stderr-only");
    }
}

/// The other half of the separator rule. Behind `--` a `--tmux=<value>` token
/// is an operand, so commander never refuses it as an unknown option and the
/// bare `--tmux` before the separator still reaches the action body's
/// `requires --worktree` refusal (measured with bun 1.4.0 on
/// `src/bootstrap-entry.ts`). Before the bootstrap fix the valued token behind
/// the separator suppressed that arm, the run fell through to `Main`, and the
/// parser answered `--tmux is unavailable in the Rust CLI` instead.
#[test]
fn tmux_value_behind_the_separator_keeps_the_requirement_error() {
    let (observed, _dir) = run(&["--tmux", "--", "--tmux=classic"]);
    assert_eq!(observed.code, Some(1), "stderr {:?}", observed.stderr);
    assert_eq!(observed.stderr, "Error: --tmux requires --worktree\n");
    assert_eq!(observed.stdout, "", "the refusal is stderr-only");
}
