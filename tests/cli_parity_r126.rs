//! Round-126 CLI parity fixtures — the argv shapes recorded in
//! `docs/rust-rewrite/GATE_R124.md` §4 and `docs/rust-rewrite/lanes/r124/gate.md`.
//!
//! Every test spawns the real `claudex` binary (`CARGO_BIN_EXE_claudex`), never
//! the parser in-process, because two of the three divergences live between
//! clap's `try_parse_from` and `main()`'s error rendering.
//!
//! ## Oracle
//!
//! The legacy side is `bun run ./src/bootstrap-entry.ts` (bun 1.4.0) with an
//! isolated `CLAUDE_CONFIG_DIR` and stdin `/dev/null`. It was driven through a
//! wrapper that assigns `process.argv` exactly, because `bun run` has two
//! argument-handling behaviours that corrupt a naive oracle:
//!
//! * a `--` that is the FIRST token after the script is consumed by Bun
//!   (`bun run x.ts -- --help` delivers `["--help"]`), so the real `-- --help`
//!   shape needs the `-- --` spelling;
//! * option-looking tokens such as `-V`/`-p` are interpreted by Bun before the
//!   script sees them in some invocations.
//!
//! The bytes quoted beside each case were measured that way on 2026-11-11.
//! The historical help capture keeps legacy's program name (`claudex-legacy`).
//! `support/native_help.rs` applies the explicit native differences for comparison.
//!
//! ## The three recorded divergences
//!
//! 1. `--bogus --help` and friends: legacy prints the top-level help at rc 0
//!    because commander's deferred `_outputHelpIfRequested` runs before the
//!    unknown-option refusal; clap validates the whole argv first.
//! 2. Failed value parsers print their reason twice (`claudex: {error:#}`
//!    walks anyhow's source chain); legacy prints one diagnostic. A later round
//!    dropped the `claudex:` prefix, so the remaining gap in that line is
//!    clap's wording and its tip/usage trailer, not the prefix.
//! 3. `mcp -- --help` (rc 0/help in the port vs rc 1/unknown command in
//!    legacy), `mcp help --help` (32-byte error vs the parent page on stderr),
//!    and `--help --version` (help vs version).
//!
//! ## Oracle and deliberate omissions
//!
//! * The compact help page is compared byte-for-byte with the legacy capture
//!   after applying the declared native wording changes. The expanded
//!   clap page that adds the other 25 declared verbs moved to the hidden
//!   `--help-all`, so this file pins both surfaces instead of accepting the
//!   old 24,516 B superset on `--help`.
//! * Legacy's `--max-turns bogus` parser text: on this host legacy never
//!   reaches its parser — the run proceeds to startup and exits 1 at its
//!   Windows git-bash preflight (232 B stderr). With
//!   `CLAUDE_CODE_GIT_BASH_PATH` set it proceeds further and waits (rc 124
//!   under a 60 s timeout), so only "rc 1, one diagnostic" is comparable.
//! * `--max-budget-usd bogus` / `--task-budget bogus` byte equality: legacy's
//!   argParser throws a plain `Error`, so commander dumps a stack trace with a
//!   source excerpt (2,211 B / 1,250 B). The port prints clap's diagnostic
//!   once; rc and stream match.
//! * `mcp -- --help`'s suggestion line: legacy appends `(Did you mean --lp?)`
//!   (53 B total). The mcp grammar did not port commander's edit-distance
//!   suggestions when this fixture was written; round 129 added them, and the
//!   full 53-byte line is pinned in `tests/cli_parity_r129.rs`. The assertions
//!   here stay prefix-based because this file's subject is the refusal shape.

use std::process::{Command, Stdio};

struct Observed {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Observed {
    fn stdout_bytes(&self) -> usize {
        self.stdout.len()
    }
}

/// Run the real binary in an isolated temp cwd with an isolated config home and
/// no credential-like environment, so no case can reach a provider or the
/// developer's `~/.claudex`. stdin is `/dev/null` so nothing blocks on a TTY.
fn run(args: &[&str]) -> (Observed, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir");
    let observed = run_in(dir.path(), args);
    (observed, dir)
}

fn run_in(cwd: &std::path::Path, args: &[&str]) -> Observed {
    let output = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .current_dir(cwd)
        .env("CLAUDEX_CONFIG_DIR", cwd.join("config"))
        .env("CLAUDE_CONFIG_DIR", cwd.join("legacy-config"))
        .env_remove("CLAUDEX_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("CLAUDEX_BASE_URL")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("NODE_ENV")
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .env_remove("CLAUDE_CODE_DISABLE_LEGACY_MODEL_REMAP")
        .stdin(Stdio::null())
        .args(args)
        .output()
        .expect("the claudex binary under test runs");
    Observed {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

#[path = "support/native_help.rs"]
mod native_help;

fn assert_top_level_help_page(page: &Observed, context: &str) {
    assert_eq!(page.code, Some(0), "{context}: expected rc 0");
    assert!(
        page.stderr.is_empty(),
        "{context}: stderr was {:?}",
        page.stderr
    );
    let expected = native_help::top_level();
    assert_eq!(
        page.stdout, expected,
        "{context}: undeclared difference from the captured top-level help"
    );
}

// ---------------------------------------------------------------------------
// 1. A help request before/after an unrecognised token
// ---------------------------------------------------------------------------

/// Legacy (rc / stdout / stderr), measured:
///
/// ```text
/// --bogus --help        0 / 8,491 B top-level help / empty
/// --no-chrome --help    0 / 8,491 B top-level help / empty
/// -V --help             0 / 8,491 B top-level help / empty
/// hello there --help    0 / 8,491 B top-level help / empty
/// --help --bogus        0 / 8,491 B top-level help / empty
/// --help mcp            0 / 8,491 B top-level help / empty
/// --tools Read mcp --help 0 / 8,491 B top-level help / empty
/// ```
///
/// Commander's `_outputHelpIfRequested` runs after `parseOptions` and before
/// the action, so these never reach the unknown-option/too-many-arguments
/// refusal. Every one must print legacy's static top-level page — byte for
/// byte, which is what catches both the old 24,516 B clap superset and the
/// 6,430-byte short-help regression.
#[test]
fn help_request_wins_over_an_unrecognised_token() {
    let (control, _dir) = run(&["--help"]);
    assert_top_level_help_page(&control, "control --help");

    for argv in [
        vec!["--bogus", "--help"],
        vec!["--no-chrome", "--help"],
        vec!["-V", "--help"],
        vec!["-p", "hi", "--help"],
        vec!["hello", "there", "--help"],
        vec!["--help", "--bogus"],
        // A help flag is itself an unrecognised commander option, so a later
        // word cannot select a subcommand: legacy prints the TOP-LEVEL page.
        vec!["--help", "mcp"],
        // The variadic swallows `Read` and `mcp`; the later `--help` is the
        // top-level request, not mcp's (`--tools <tools...>` greed).
        vec!["--tools", "Read", "mcp", "--help"],
    ] {
        let (observed, _dir) = run(&argv);
        let context = format!("{argv:?}");
        assert_top_level_help_page(&observed, &context);
        assert_eq!(
            observed.stdout, control.stdout,
            "{context}: page differs from the plain `--help` page"
        );
        assert_eq!(
            observed.stdout_bytes(),
            control.stdout_bytes(),
            "{context}: page length differs from `--help`"
        );
    }
}

// ---------------------------------------------------------------------------
// 2. Failed value parsers print one diagnostic
// ---------------------------------------------------------------------------

/// Legacy (rc / stderr bytes / shape), measured:
///
/// ```text
/// --permission-mode bogus   1 / 146 / one commander line
/// --thinking bogus          1 / 112 / one commander line
/// --effort bogus            1 / 104 / one commander line
/// --max-budget-usd bogus    1 / 2,211 / thrown-Error stack trace
/// --task-budget bogus       1 / 1,250 / thrown-Error stack trace
/// --max-turns bogus         1 / 232 / Windows git-bash startup preflight
/// ```
///
/// The shared contract is rc 1, empty stdout, and ONE diagnostic that starts at
/// `error:` — commander's refusal carries no program prefix, and this port's
/// clap arm no longer adds one. Before this round the port's generic arm printed
/// clap's text and then appended the value parser's reason again
/// (`claudex: {error:#}` over anyhow's chain). The REMAINING divergence inside
/// the line is the wording (`invalid value … for …` vs commander's
/// `option '…' argument '…' is invalid`) and clap's tip/usage trailer.
#[test]
fn failed_value_parsers_print_their_reason_once() {
    let cases: &[(&str, &str)] = &[
        (
            "--permission-mode",
            "Allowed choices are acceptEdits, bypassPermissions, default, dontAsk, plan.",
        ),
        (
            "--thinking",
            "Allowed choices are enabled, adaptive, disabled",
        ),
        (
            "--effort",
            "It must be one of: low, medium, high, max, none, auto",
        ),
        (
            "--max-budget-usd",
            "must be a positive number greater than 0",
        ),
        ("--task-budget", "must be a positive integer"),
        ("--max-turns", "invalid digit found in string"),
    ];
    for (flag, reason) in cases {
        let (observed, _dir) = run(&[flag, "bogus"]);
        let context = format!("{flag} bogus");
        assert_eq!(observed.code, Some(1), "{context}: expected rc 1");
        assert!(
            observed.stdout.is_empty(),
            "{context}: stdout must be empty, got {:?}",
            observed.stdout
        );
        assert!(
            observed.stderr.starts_with("error:"),
            "{context}: stderr is not the bare commander-style refusal: {:?}",
            observed.stderr
        );
        assert_eq!(
            observed.stderr.matches(reason).count(),
            1,
            "{context}: reason must appear exactly once, stderr={:?}",
            observed.stderr
        );
        assert!(
            !observed.stderr.contains(&format!(": {reason}\n: ")),
            "{context}: duplicated tail is back: {:?}",
            observed.stderr
        );
    }
}

// ---------------------------------------------------------------------------
// 3. `mcp -- <token>`
// ---------------------------------------------------------------------------

/// Legacy (rc / stdout / stderr), measured:
///
/// ```text
/// mcp -- --help     1 / empty / "error: unknown command '--help'\n(Did you mean --lp?)" (53 B)
/// mcp -- -h         1 / empty / "error: unknown command '-h'\n" (28 B)
/// mcp -- --bogus    1 / empty / "error: unknown command '--bogus'\n" (33 B)
/// mcp -- --version  1 / empty / "error: unknown command '--version'\n" (35 B)
/// mcp -- help       0 / 1,790 B parent help / empty
/// ```
///
/// Commander's `parseOptions` turns everything after `--` into an operand, so
/// a dash-headed token there is an unknown COMMAND. clap consumes the
/// separator, and the mcp grammar's documented help-anywhere rule answered
/// `--help` with the parent page at rc 0 (GATE_R124 §4.3). Round 129 ported the
/// suggestion line, so the real 53-byte message now ends with
/// `(Did you mean --lp?)`; the prefix assertions below still pin the refusal
/// shape, and `tests/cli_parity_r129.rs` pins the whole line.
#[test]
fn mcp_after_double_dash_rejects_help_as_an_unknown_command() {
    let (mcp_help, _dir) = run(&["mcp", "--help"]);
    assert_eq!(mcp_help.code, Some(0), "control mcp --help");
    assert!(!mcp_help.stdout.is_empty(), "control mcp --help is empty");

    for (argv, expected) in [
        (
            vec!["mcp", "--", "--help"],
            "error: unknown command '--help'\n",
        ),
        (vec!["mcp", "--", "-h"], "error: unknown command '-h'\n"),
        (
            vec!["mcp", "--", "--bogus"],
            "error: unknown command '--bogus'\n",
        ),
        (
            vec!["mcp", "--", "--version"],
            "error: unknown command '--version'\n",
        ),
    ] {
        let (observed, _dir) = run(&argv);
        let context = format!("{argv:?}");
        assert_eq!(observed.code, Some(1), "{context}: expected rc 1");
        assert!(
            observed.stdout.is_empty(),
            "{context}: help leaked to stdout: {:?}",
            observed.stdout
        );
        assert!(
            observed.stderr.starts_with(expected),
            "{context}: stderr={:?}",
            observed.stderr
        );
    }

    // Control: a non-dash operand after `--` is ordinary dispatch, not a
    // refusal. `mcp -- help` prints the parent page at rc 0 in both CLIs.
    let (help_after_dash, _dir) = run(&["mcp", "--", "help"]);
    assert_eq!(help_after_dash.code, Some(0));
    assert_eq!(help_after_dash.stdout, mcp_help.stdout);
    assert!(help_after_dash.stderr.is_empty());
}

/// Control for the parent-level restriction: `mcp add … -- python …` uses
/// `--` as the STDIO SEPARATOR inside the add verb, not as a parent operand
/// list. Legacy never treats `python` as an mcp command. An earlier draft of
/// the parent rule did exactly that and `tests/cli_fixture.rs::
/// mcp_stdio_add_and_remove_update_explicit_config` caught it, so this pins
/// the boundary at the same argv shape.
#[test]
fn mcp_verb_double_dash_is_not_a_parent_operand_list() {
    let dir = tempfile::tempdir().expect("temp dir");
    let config = dir.path().join("mcp.json");
    let config_arg = config.to_str().expect("temp path is UTF-8");
    let observed = run_in(
        dir.path(),
        &[
            "mcp", "add", config_arg, "fixture", "--", "python", "-c", "pass",
        ],
    );
    assert_eq!(
        observed.code,
        Some(0),
        "mcp add with a verb-level -- must succeed, stderr={:?}",
        observed.stderr
    );
    let saved = std::fs::read_to_string(&config).expect("mcp add wrote its config");
    assert!(
        saved.contains("python"),
        "the stdio command was not recorded: {saved}"
    );
}

// ---------------------------------------------------------------------------
// 4. `mcp help <unknown>` reprints the parent page on stderr
// ---------------------------------------------------------------------------

/// Legacy (rc / stdout / stderr), measured:
///
/// ```text
/// mcp help --help   1 / empty / parent help, 1,790 B (claudex-legacy name)
/// mcp help bogus    1 / empty / parent help
/// mcp help help     1 / empty / parent help
/// mcp help -h       1 / empty / parent help
/// mcp help ""       0 / parent help, 1,790 B / empty
/// mcp help          0 / parent help, 1,790 B / empty
/// mcp help add      0 / add's help, 1,450 B / empty
/// ```
///
/// `_dispatchHelpCommand` falls back to `_dispatchSubcommand(target, [], …)`;
/// an unknown target makes `_dispatchSubcommand` call `this.help({error:true})`
/// (`commander@13.1.0/lib/command.js:1362-1376`, `:1337-1338`). The port's mcp
/// grammar answered with its own 32-byte `unknown command` line instead.
///
/// Round 129 ported the suggestion line (the full 53-byte stderr is pinned in
/// `tests/cli_parity_r129.rs`), so the prefix assertions below remain valid
/// but are no longer the whole message.
#[test]
fn mcp_help_unknown_target_reprints_the_parent_page_on_stderr() {
    let (mcp_help, _dir) = run(&["mcp", "--help"]);
    assert_eq!(mcp_help.code, Some(0));

    for target in ["--help", "bogus", "help", "-h"] {
        let (observed, _dir) = run(&["mcp", "help", target]);
        let context = format!("mcp help {target}");
        assert_eq!(observed.code, Some(1), "{context}: expected rc 1");
        assert!(
            observed.stdout.is_empty(),
            "{context}: page must go to stderr, stdout={:?}",
            observed.stdout
        );
        assert_eq!(
            observed.stderr, mcp_help.stdout,
            "{context}: stderr is not the parent page"
        );
    }

    // Empty target: commander's falsy check prints the page on stdout, rc 0.
    let (empty_target, _dir) = run(&["mcp", "help", ""]);
    assert_eq!(empty_target.code, Some(0));
    assert_eq!(empty_target.stdout, mcp_help.stdout);
    assert!(empty_target.stderr.is_empty());

    // Known verb: the verb's own page on stdout at rc 0.
    let (known, _dir) = run(&["mcp", "help", "add"]);
    assert_eq!(known.code, Some(0));
    assert!(known.stderr.is_empty());
    assert!(
        known.stdout.contains("Add an MCP server"),
        "mcp help add printed the wrong page: {:?}",
        known.stdout
    );
    assert_ne!(known.stdout, mcp_help.stdout);
}

// ---------------------------------------------------------------------------
// 5. `--help --version`
// ---------------------------------------------------------------------------

/// Legacy (rc / stdout / stderr), measured:
///
/// ```text
/// --help --version   0 / "0.1.0-legacy (Claude Code)\n" (27 B) / empty
/// --version --help   0 / same / empty
/// -h --version       0 / same / empty
/// --help             0 / 8,491 B help / empty
/// ```
///
/// `--version` is a registered commander option, so `parseOptions` exits on it
/// while scanning; the help request is only honoured afterwards. clap's help
/// token otherwise wins. GATE_R124 §4.3 recorded this as a help-vs-version
/// order divergence.
#[test]
fn help_then_version_prints_the_version() {
    let (version, _dir) = run(&["--version", "--help"]);
    assert_eq!(version.code, Some(0));
    assert!(version.stderr.is_empty());
    assert!(
        version.stdout.ends_with("(Claude Code)\n"),
        "unexpected version line: {:?}",
        version.stdout
    );
    assert!(!version.stdout.contains("Usage:"));

    for argv in [
        vec!["--help", "--version"],
        vec!["--version", "--help"],
        vec!["-h", "--version"],
    ] {
        let (observed, _dir) = run(&argv);
        let context = format!("{argv:?}");
        assert_eq!(observed.code, Some(0), "{context}: expected rc 0");
        assert!(
            observed.stderr.is_empty(),
            "{context}: stderr {:?}",
            observed.stderr
        );
        assert_eq!(
            observed.stdout, version.stdout,
            "{context}: should print the version line, not help"
        );
    }

    let (help, _dir) = run(&["--help"]);
    assert!(
        help.stdout.contains("Usage:"),
        "control --help stopped printing help"
    );
}

/// `-h` and `--help` are the same legacy page on the top level; the port must
/// not keep clap's short/long split for these two spellings.
#[test]
fn short_help_prints_the_same_legacy_page() {
    let (short, _dir) = run(&["-h"]);
    let (long, _dir) = run(&["--help"]);
    assert_top_level_help_page(&short, "-h");
    assert_eq!(short.stdout, long.stdout, "-h and --help disagree");
}

/// The expanded page keeps the pre-existing clap long-help sentence, which only
/// `--help-all` carries now that `--help` is legacy's static page.
const EXPANDED_HELP_ANCHOR: &str = "`trailing_var_arg` is deliberately NOT set";

/// `--help-all` is the hidden escape hatch for the 33-command superset. The
/// ordinary spellings must NOT render this page any more: a top-level `--help`
/// is legacy's 8-command page, and `--help-all` is the only way to ask for the
/// extension surface.
#[test]
fn help_all_is_the_expanded_clap_page() {
    let (page, _dir) = run(&["--help-all"]);
    assert_eq!(page.code, Some(0), "--help-all: expected rc 0");
    assert!(
        page.stderr.is_empty(),
        "--help-all: stderr {:?}",
        page.stderr
    );
    assert!(
        page.stdout.contains(EXPANDED_HELP_ANCHOR),
        "--help-all is not clap's long page"
    );
    assert_ne!(
        page.stdout,
        native_help::top_level(),
        "--help-all must not degrade to the legacy page"
    );
    let (legacy, _dir) = run(&["--help"]);
    assert!(
        !legacy.stdout.contains("--help-all"),
        "the hidden --help-all spelling must not be advertised"
    );

    let section = page
        .stdout
        .split("Commands:")
        .nth(1)
        .expect("--help-all prints a Commands: section")
        .split("\nArguments:")
        .next()
        .expect("the Commands: section ends at Arguments:");
    let names: Vec<&str> = section
        .lines()
        .filter_map(|line| line.strip_prefix("  "))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    assert_eq!(
        names.len(),
        33,
        "--help-all lost the disclosed 33-command surface: {names:?}"
    );
}

/// The subcommand-first shape keeps its own page; the early top-level
/// interception must key on the empty clap path, not on the mere presence of a
/// help flag.
#[test]
fn mcp_help_keeps_its_own_page() {
    let (page, _dir) = run(&["mcp", "--help"]);
    assert_eq!(page.code, Some(0), "mcp --help: expected rc 0");
    assert!(
        page.stderr.is_empty(),
        "mcp --help: stderr {:?}",
        page.stderr
    );
    assert!(
        page.stdout
            .contains("Usage: claudex mcp [options] [command]"),
        "mcp --help printed the wrong page: {:?}",
        page.stdout
    );
    assert_ne!(
        page.stdout,
        native_help::top_level(),
        "mcp --help leaked to the top-level page"
    );
}

/// `-V` is legacy's zero-import version fast path, but it is not the registered
/// version option (`--version`/`-v`). A help flag anywhere before a subcommand
/// therefore wins: legacy prints the top-level page, not the version line.
/// The registered `--version` rule stays in
/// [`help_then_version_prints_the_version`].
#[test]
fn help_wins_over_the_version_fast_path() {
    let (version, _dir) = run(&["-V"]);
    assert_eq!(version.code, Some(0));
    assert!(
        version.stdout.ends_with("(Claudex Legacy)\n"),
        "control -V: {:?}",
        version.stdout
    );

    for argv in [vec!["-V", "--help"], vec!["-V", "-h"]] {
        let (page, _dir) = run(&argv);
        assert_top_level_help_page(&page, &format!("{argv:?}"));
    }
}

// ---------------------------------------------------------------------------
// 6. `--` semantics of the help scan
// ---------------------------------------------------------------------------

/// Legacy (rc / stdout / stderr), measured:
///
/// ```text
/// hello there -- --help    1 / empty / too many arguments (58 B)
/// --no-chrome -- --help    1 / empty / startup preflight (232 B on this host)
/// -- --help                1 / empty / startup preflight (232 B on this host)
/// --bogus -- --help        0 / 8,491 B help / empty
/// -V -- --help             0 / 8,491 B help / empty
/// ```
///
/// The asymmetry is commander's: with no prior unknown token, `--` puts the
/// rest in `operands`, so `--help` there is just text; after an unrecognised
/// option, `dest` is already the `unknown` bucket, so `--` and the rest stay
/// there and `_outputHelpIfRequested` still finds the help flag. The port must
/// not print a help page for the first three shapes.
#[test]
fn double_dash_bounds_the_help_scan_unless_an_unknown_token_came_first() {
    let (help, _dir) = run(&["--help"]);

    for argv in [
        vec!["hello", "there", "--", "--help"],
        vec!["--no-chrome", "--", "--help"],
        vec!["--", "--help"],
    ] {
        let (observed, _dir) = run(&argv);
        let context = format!("{argv:?}");
        assert_eq!(observed.code, Some(1), "{context}: expected rc 1");
        assert!(
            observed.stdout.is_empty(),
            "{context}: help must not print, stdout={:?}",
            observed.stdout
        );
    }

    for argv in [vec!["--bogus", "--", "--help"], vec!["-V", "--", "--help"]] {
        let (observed, _dir) = run(&argv);
        let context = format!("{argv:?}");
        assert_top_level_help_page(&observed, &context);
        assert_eq!(
            observed.stdout, help.stdout,
            "{context}: unknown-bucket help differs from `--help`"
        );
    }
}

// ---------------------------------------------------------------------------
// 7. Control: the last parked spelling graduated
// ---------------------------------------------------------------------------

/// `--sdk-url` graduated in round 143: `cli_args.rs` declares it (hidden) and
/// `main.rs::run_sdk_remote` consumes it. At the process boundary the old
/// rejection must be GONE — no anonymous unknown-argument line and no stale
/// named park — and the run must move past the parser to its credential gate.
/// The live transport half is `tests/sdk_url_fixture.rs`'s loopback socket.
#[test]
fn unported_legacy_flags_are_still_rejected_at_the_parser() {
    for argv in [
        vec!["--sdk-url", "http://127.0.0.1:9"],
        vec!["-p", "hi", "--sdk-url", "http://127.0.0.1:9"],
    ] {
        let (observed, _dir) = run(&argv);
        let context = format!("{argv:?}");
        assert_eq!(observed.code, Some(1), "{context}: expected rc 1");
        assert!(
            observed.stdout.is_empty(),
            "{context}: stdout must be empty, got {:?}",
            observed.stdout
        );
        assert!(
            !observed.stderr.contains("unexpected argument"),
            "{context}: clap still rejects the graduated flag: {:?}",
            observed.stderr
        );
        assert!(
            !observed.stderr.contains("is parked"),
            "{context}: a stale park still owns the flag: {:?}",
            observed.stderr
        );
        assert!(
            observed.stderr.contains("API_KEY"),
            "{context}: the run did not reach the credential gate, so the flag never parsed: {:?}",
            observed.stderr
        );
    }
}
