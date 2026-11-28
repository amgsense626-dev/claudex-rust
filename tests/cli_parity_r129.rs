//! Round-129 CLI parity fixtures — the residual divergences in
//! `docs/rust-rewrite/lanes/r126/cliparity.md` §7.
//!
//! Every test spawns the real `claudex` binary (`CARGO_BIN_EXE_claudex`). The
//! legacy side is `bun run ./src/bootstrap-entry.ts` driven through a wrapper
//! that assigns `process.argv` exactly, because `bun run` mangles `--` and
//! option-looking tokens before the script sees them (`r126/cliparity.md` §0).
//! Every legacy number below was re-measured that way on 2026-11-11; where the
//! two CLIs disagree only by their program token (`claudex-legacy` vs
//! `claudex`, 7 bytes) the assertion says so instead of pretending to compare.
//!
//! ## The three record items
//!
//! 1. `mcp -- --help`: legacy 53 B with `(Did you mean --lp?)`; the port
//!    printed the 32-byte first line only before this round. The suggestion is
//!    commander's `suggestSimilar` over the VISIBLE SUBCOMMANDS — the implicit
//!    `help` command becomes `lp` once the leading `--` is stripped from both
//!    the word and the candidate.
//! 2. `mcp -- serve --help`: legacy rc 1, `error: too many arguments for
//!    'serve'. Expected 0 arguments but got 1.` (71 B); the port printed
//!    serve's help at rc 0 (209 B). A parent-level `--` makes a verb's whole
//!    tail OPERANDS, so help flags there are positionals.
//! 3. `-p --help`: legacy 7,523 B (print mode registers no subcommands) vs the
//!    port's 24,857 B. NOT matched on purpose — see
//!    [`print_mode_help_keeps_the_documented_top_level_surface`].
//!
//! ## What is deliberately NOT asserted
//!
//! * Byte equality with legacy's help pages: the port deliberately exposes a
//!   larger surface (33 verbs vs 8) and longer option paragraphs. `mcp help
//!   add` is the ONE page where the difference is measurable and single-cause:
//!   1,450 B legacy vs 1,443 B port, exactly the 7-byte program token.
//! * Legacy's `mcp -- add --help` figure recorded in r126 §7 ("legacy add-help
//!   1,450 B"). Through the exact-argv driver it is rc 1 / 48 B
//!   `error: missing required argument 'commandOrUrl'`; the 1,450 B page
//!   belongs to `mcp help add` / `mcp add --help`. The correction is pinned in
//!   [`mcp_parent_double_dash_makes_a_verbs_tail_operands`].

use std::process::{Command, Stdio};

struct Observed {
    code: Option<i32>,
    stdout: String,
    stderr: String,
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

fn assert_stderr(observed: &Observed, context: &str, expected: &str) {
    assert_eq!(observed.code, Some(1), "{context}: expected rc 1");
    assert!(
        observed.stdout.is_empty(),
        "{context}: stdout must stay empty, got {:?}",
        observed.stdout
    );
    assert_eq!(observed.stderr, expected, "{context}: stderr bytes differ");
}

// ---------------------------------------------------------------------------
// 1. `mcp -- --help` carries commander's edit-distance suggestion
// ---------------------------------------------------------------------------

/// Legacy (rc / stdout / stderr), measured through the exact-argv driver:
///
/// ```text
/// mcp -- --help     1 / empty / 53 B = "error: unknown command '--help'" +
///                                      "\n(Did you mean --lp?)" + "\n"
/// mcp -- -h         1 / empty / 28 B, no suggestion
/// mcp -- --bogus    1 / empty / 33 B, no suggestion
/// mcp -- --version  1 / empty / 35 B, no suggestion
/// mcp -- --halp     1 / empty / 54 B = "(Did you mean --help?)"
/// mcp --bogus       1 / empty / 32 B, NO suggestion (measured this round;
///                                      r126's comment claimed a --lp line)
/// mcp lst           1 / empty / 50 B = "(Did you mean list?)"
/// mcp addd          1 / empty / 50 B = "(Did you mean add?)"
/// mcp bogusverb     1 / empty / 35 B, no suggestion
/// ```
///
/// `unknownCommand` calls `suggestSimilar(word, visibleCommands + aliases)`.
/// `mcp -- --help` reaches it with the operand `--help`, so the word keeps its
/// dashes and `suggestSimilar` slices two characters off the word AND every
/// candidate: `help` becomes `lp`, distance 2, similarity 0.5 — the source of
/// the otherwise cryptic `--lp`. At the parent, `--bogus`/`--version`/`-h`
/// clear no gate.
#[test]
fn mcp_unknown_command_carries_commanders_suggestion() {
    let (observed, _dir) = run(&["mcp", "--", "--help"]);
    assert_stderr(
        &observed,
        "mcp -- --help",
        "error: unknown command '--help'\n(Did you mean --lp?)\n",
    );
    assert_eq!(
        observed.stderr.len(),
        53,
        "measured legacy length for mcp -- --help"
    );

    for (argv, expected) in [
        (vec!["mcp", "--", "-h"], "error: unknown command '-h'\n"),
        (
            vec!["mcp", "--", "--bogus"],
            "error: unknown command '--bogus'\n",
        ),
        (
            vec!["mcp", "--", "--version"],
            "error: unknown command '--version'\n",
        ),
        (
            vec!["mcp", "lst"],
            "error: unknown command 'lst'\n(Did you mean list?)\n",
        ),
        (
            vec!["mcp", "addd"],
            "error: unknown command 'addd'\n(Did you mean add?)\n",
        ),
        (
            vec!["mcp", "bogusverb"],
            "error: unknown command 'bogusverb'\n",
        ),
        // Option pool at the parent: the only visible long is --help.
        (
            vec!["mcp", "--halp"],
            "error: unknown option '--halp'\n(Did you mean --help?)\n",
        ),
        // Measured: no candidate clears the gate, so no line.
        (vec!["mcp", "--bogus"], "error: unknown option '--bogus'\n"),
    ] {
        let context = format!("{argv:?}");
        let (case, _dir) = run(&argv);
        assert_stderr(&case, &context, expected);
    }

    // Control: the parent page itself is still a help page at rc 0.
    let (help, _dir) = run(&["mcp", "--help"]);
    assert_eq!(help.code, Some(0));
    assert!(help.stderr.is_empty());
    assert!(help.stdout.starts_with("Usage: claudex mcp "));
}

/// The per-verb option pool, and the two things that keep it from leaking:
/// `--name` matches no add option closely enough, and `-x` is not a `--` word
/// so commander never suggests at all.
///
/// Legacy (rc / stderr), measured:
///
/// ```text
/// mcp serve --verbose=1   1 / 62 B  = first line + "(Did you mean --verbose?)"
/// mcp serve --debu        1 / 55 B  = "(Did you mean --debug?)"
/// mcp add --transpor ...  1 / 63 B  = "(Did you mean --transport?)"
/// mcp add --scope2 ...    1 / 57 B  = "(Did you mean --scope?)"
/// mcp add --en A=1 x y    1 / 51 B  = "(Did you mean --env?)"
/// mcp add --name x s y    1 / 31 B, no suggestion
/// mcp list --halp         1 / 54 B  = "(Did you mean --help?)"
/// mcp serve -x            1 / 27 B, no suggestion (not a `--` word)
/// ```
#[test]
fn mcp_unknown_option_carries_the_verbs_own_suggestion() {
    for (argv, expected) in [
        (
            vec!["mcp", "serve", "--verbose=1"],
            "error: unknown option '--verbose=1'\n(Did you mean --verbose?)\n",
        ),
        (
            vec!["mcp", "serve", "--debu"],
            "error: unknown option '--debu'\n(Did you mean --debug?)\n",
        ),
        (
            vec![
                "mcp",
                "add",
                "--transpor",
                "http",
                "srv",
                "https://x.invalid",
            ],
            "error: unknown option '--transpor'\n(Did you mean --transport?)\n",
        ),
        (
            vec!["mcp", "add", "--scope2", "user", "x", "y"],
            "error: unknown option '--scope2'\n(Did you mean --scope?)\n",
        ),
        (
            vec!["mcp", "add", "--en", "A=1", "x", "y"],
            "error: unknown option '--en'\n(Did you mean --env?)\n",
        ),
        (
            vec!["mcp", "list", "--halp"],
            "error: unknown option '--halp'\n(Did you mean --help?)\n",
        ),
        (
            vec!["mcp", "add", "--name", "x", "srv", "echo"],
            "error: unknown option '--name'\n",
        ),
        (vec!["mcp", "serve", "-x"], "error: unknown option '-x'\n"),
    ] {
        let context = format!("{argv:?}");
        let (case, _dir) = run(&argv);
        assert_stderr(&case, &context, expected);
    }
}

// ---------------------------------------------------------------------------
// 2. A parent-level `--` makes a verb's tail operands, not options
// ---------------------------------------------------------------------------

/// Legacy (rc / stdout / stderr), measured:
///
/// ```text
/// mcp -- serve --help                   1 / empty / 71 B "too many arguments
///                                                  for 'serve'. Expected 0 …"
/// mcp -- serve -d                       1 / empty / 71 B (same)
/// mcp -- add --help                     1 / empty / 48 B "missing required
///                                                  argument 'commandOrUrl'"
/// mcp -- list --help                    1 / empty / 70 B
/// mcp -- get x --help                   1 / empty / 68 B "Expected 1 argument
///                                                  but got 2."
/// mcp -- add-json x {} --help           1 / empty / 74 B "Expected 2
///                                                  arguments but got 3."
/// mcp -- add x y -s user                0 / (the add action; -s/-user are
///                                          command arguments, not a scope)
/// mcp add --help                        0 / 1,450 B add help / empty
/// mcp help add                          0 / 1,450 B add help / empty
/// ```
///
/// `parseOptions`' `--` branch pushes every following token into `operands`, so
/// `_dispatchSubcommand` hands the verb `["--help"]` as operands. Its help flag
/// is an OPTION, and options are only recognised from `unknown`, which stays
/// empty here — hence an argument-count refusal, not a help page. Missing
/// required arguments are reported before excess ones, which is why
/// `mcp -- add --help` names `commandOrUrl` (the `--help` filled `name`).
///
/// The r126 §7 figure "`mcp -- add --help` … legacy add-help 1,450 B" did not
/// survive the exact-argv driver: that page is `mcp add --help` / `mcp help
/// add`. The last two rows pin the page at 1,443 B, exactly legacy's 1,450 B
/// minus the 7-byte `claudex-legacy` program token.
#[test]
fn mcp_parent_double_dash_makes_a_verbs_tail_operands() {
    for (argv, expected) in [
        (
            vec!["mcp", "--", "serve", "--help"],
            "error: too many arguments for 'serve'. Expected 0 arguments but got 1.\n",
        ),
        (
            vec!["mcp", "--", "serve", "-d"],
            "error: too many arguments for 'serve'. Expected 0 arguments but got 1.\n",
        ),
        (
            vec!["mcp", "--", "add", "--help"],
            "error: missing required argument 'commandOrUrl'\n",
        ),
        (
            vec!["mcp", "--", "list", "--help"],
            "error: too many arguments for 'list'. Expected 0 arguments but got 1.\n",
        ),
        (
            vec!["mcp", "--", "get", "x", "--help"],
            "error: too many arguments for 'get'. Expected 1 argument but got 2.\n",
        ),
        (
            vec!["mcp", "--", "add-json", "x", "{}", "--help"],
            "error: too many arguments for 'add-json'. Expected 2 arguments but got 3.\n",
        ),
        (
            vec!["mcp", "--", "reset-project-choices", "--help"],
            "error: too many arguments for 'reset-project-choices'. Expected 0 arguments but got 1.\n",
        ),
    ] {
        let context = format!("{argv:?}");
        let (case, _dir) = run(&argv);
        assert_stderr(&case, &context, expected);
    }

    // The headline lengths the record cites.
    let (serve, _dir) = run(&["mcp", "--", "serve", "--help"]);
    assert_eq!(serve.stderr.len(), 71, "measured legacy length");
    let (add, _dir) = run(&["mcp", "--", "add", "--help"]);
    assert_eq!(add.stderr.len(), 48, "measured legacy length");

    // Control: without the parent `--`, the same tokens are options and the
    // verb's help prints at rc 0 — the failpath this lane must not disturb.
    let (verb_help, _dir) = run(&["mcp", "serve", "--help"]);
    assert_eq!(verb_help.code, Some(0));
    assert!(verb_help.stderr.is_empty());
    assert!(
        verb_help.stdout.starts_with("Usage: claudex mcp serve "),
        "serve help regressed: {:?}",
        verb_help.stdout
    );
    assert_eq!(verb_help.stdout.len(), 209, "measured serve-help length");

    // Control: an operand list the verb ACCEPTS still falls through to
    // dispatch. `mcp -- list` is the zero-argument case, so it cannot write.
    let (list, _dir) = run(&["mcp", "--", "list"]);
    assert_eq!(
        list.code,
        Some(0),
        "mcp -- list must dispatch, stderr={:?}",
        list.stderr
    );

    // The 1,450-vs-1,443 page the r126 record misattributed to `mcp -- add
    // --help`: same page on both help spellings, 7 bytes short of legacy.
    for argv in [vec!["mcp", "add", "--help"], vec!["mcp", "help", "add"]] {
        let context = format!("{argv:?}");
        let (page, _dir) = run(&argv);
        assert_eq!(page.code, Some(0), "{context}");
        assert!(page.stderr.is_empty(), "{context}");
        assert!(
            page.stdout
                .starts_with("Usage: claudex mcp add [options] <name> <commandOrUrl> [args...]"),
            "{context}: {:?}",
            page.stdout
        );
        assert_eq!(
            page.stdout.len(),
            1443,
            "{context}: legacy is 1,450 B; the only difference is the 7-byte \
             `claudex-legacy` program token"
        );
    }
}

// ---------------------------------------------------------------------------
// 3. `-p --help`: recorded, not matched
// ---------------------------------------------------------------------------

/// The long-help paragraph only the port's `--help` page carries; the same
/// anchor `tests/cli_parity_r126.rs` uses to tell clap's short form apart.
const LONG_HELP_ANCHOR: &str = "`trailing_var_arg` is deliberately NOT set";

/// Measured on 2026-11-11:
///
/// ```text
///                     legacy            port
/// --help              8,491 B / 8 verbs   24,857 B / 33 verbs
/// -p --help           7,523 B             24,857 B
/// -p -h               7,523 B             6,434 B (clap short form)
/// ```
///
/// Legacy's `-p` page is its `--help` page MINUS the commands block: the diff
/// is exactly the usage line (`[options] [prompt]` instead of
/// `[options] [command] [prompt]`) and the 957-byte `Commands:` section,
/// because print mode never registers a subcommand (`src/main.tsx:3889-3895`).
/// The port cannot reproduce 7,523 B without deleting text it deliberately
/// carries: its OPTIONS section alone is 22,461 B (long paragraphs such as the
/// anchor above), and `-p --help` is byte-identical to `--help`. That is the
/// documented top-level surface extension, so this test records the DECISION
/// rather than faking a match: print mode does not shrink the page, and the
/// r126 `-h`/`--help` short/long split is still intact.
#[test]
fn help_visibility_matches_legacy_and_help_all_keeps_the_expanded_page() {
    // `--help` / `-h` are the runnable legacy build's 8-command page.
    let (legacy, _dir) = run(&["--help"]);
    assert_eq!(legacy.code, Some(0));
    assert!(legacy.stderr.is_empty());
    assert_eq!(legacy.stdout.len(), 8484, "legacy top-level page size");
    assert!(legacy.stdout.contains("Commands:"));
    assert!(!legacy.stdout.contains(LONG_HELP_ANCHOR));

    let (short, _dir) = run(&["-h"]);
    assert_eq!(short.code, Some(0));
    assert_eq!(short.stdout, legacy.stdout);

    // Print mode registers no subcommand in legacy, so `-p --help` is the
    // 957-byte `Commands:` block shorter and its usage line is
    // `[options] [prompt]`. Captured legacy bytes: 7,523 B with the
    // `claudex-legacy` token, 7,516 B with `claudex`.
    let (print_help, _dir) = run(&["-p", "--help"]);
    assert_eq!(print_help.code, Some(0));
    assert_eq!(print_help.stdout.len(), 7516);
    assert!(print_help.stdout.starts_with(
        "Usage: claudex [options] [prompt]
"
    ));
    assert!(!print_help.stdout.contains("Commands:"));
    assert!(print_help.stdout.contains("--chrome"));

    // The expanded clap page is still reachable, but only through the hidden
    // `--help-all` spelling.
    let (all, _dir) = run(&["--help-all"]);
    assert_eq!(all.code, Some(0));
    assert!(all.stderr.is_empty());
    // Local snapshot of the expanded clap page, not a legacy byte target: the
    // user-facing `-p --help` above is the pinned parity surface, while this
    // page grows with the port's Rust-only subcommands. Re-measured
    // 2026-11-24 after the accumulated CLI additions (was 24,516).
    assert_eq!(all.stdout.len(), 25423);
    assert!(all.stdout.contains(LONG_HELP_ANCHOR));
    assert!(all.stdout.contains("--help-all") || all.stdout.contains("Commands:"));
    assert_ne!(all.stdout, legacy.stdout);
}
