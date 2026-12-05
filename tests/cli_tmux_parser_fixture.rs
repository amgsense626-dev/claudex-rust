//! Black-box byte pins for `--tmux`'s rejection family.
//!
//! `--tmux` is declared BOOLEAN (`rust/cli_args.rs:1299-1300`, legacy
//! `src/main.tsx:3818`), so only the `--tmux=<value>` spellings are parser
//! (clap) rejections. `main.rs:341-347` prints a clap error BARE — no
//! `codeness:` prefix, no SGR — because commander's parser refusals start at
//! `error:` itself (`commander/lib/command.js:2095`), and
//! `cli_args::legacy_unknown_option_for_a_valued_tmux` reshapes clap's
//! TooManyValues into commander's `unknown option '<token>'` sentence.
//!
//! The bare flag and the flag plus a stray positional are NOT parser
//! rejections: clap accepts them (`classic` is the prompt operand), and the
//! request dies later at `validation::TmuxRefusal`, which `main.rs:318-326`
//! renders as `Error: {text}` — capital `E`, legacy's validation site
//! (`src/main.tsx:1176-1178`) — and paints red at colour level > 0.
//!
//! Measured on 2026-11-17 with the binary built into
//! `E:/agent/target-lane-tmux` (plain stderr on the left, `FORCE_COLOR=1` on
//! the right):
//!
//! ```text
//! --tmux            Error: --tmux requires --worktree\n
//!                   \x1b[31mError: --tmux requires --worktree\x1b[39m\n\x1b[31m\x1b[39m
//! --tmux=           error: unknown option '--tmux='\n          (same bytes)
//! --tmux=unknown    error: unknown option '--tmux=unknown'\n   (same bytes)
//! --tmux classic    Error: --tmux requires --worktree\n
//!                   \x1b[31mError: --tmux requires --worktree\x1b[39m\n\x1b[31m\x1b[39m
//! ```
//!
//! So the parser family is bare `error:` and stays uncoloured even under
//! `FORCE_COLOR=1`; the two runtime refusals carry the validation prefix and
//! ARE painted. Every case is rc 1 with empty stdout and names `--tmux`.
//!
//! Isolation mirrors `tests/cli_color_fixture.rs`: a temp cwd, config homes
//! inside it, stdin null, the colour ladder's own inputs and the provider
//! credentials removed so no assertion depends on the operator's shell and no
//! case can reach a session or a provider.

use std::process::Command;

struct Observed {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Run one refusal in an isolated temp cwd.
///
/// `force_color: None` leaves `FORCE_COLOR` out of the environment entirely
/// (`FORCE_COLOR=""` is read as level 1 by `rust/tty/colour.rs:261-263`, so it
/// must be removed rather than blanked); `Some("1")` forces the level>0 arm.
fn run(force_color: Option<&str>, args: &[&str]) -> (Observed, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(dir.path())
        .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.path().join("legacy-config"))
        // Colour-ladder inputs: the CI vendor keys force level 1 before the
        // pipe rule, and an inherited `FORCE_COLOR` would defeat the plain case.
        .env_remove("FORCE_COLOR")
        .env_remove("NO_COLOR")
        .env_remove("TMUX")
        .env_remove("CLAUDE_CODE_TMUX_TRUECOLOR")
        .env_remove("COLORTERM")
        .env_remove("TERM")
        .env_remove("TERM_PROGRAM")
        .env_remove("TERM_PROGRAM_VERSION")
        .env_remove("CI")
        .env_remove("CI_NAME")
        .env_remove("TEAMCITY_VERSION")
        .env_remove("TF_BUILD")
        .env_remove("AGENT_NAME")
        // A regression that skipped the refusal must fail on a transport error,
        // not on a real provider.
        .env_remove("CODENESS_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("CODENESS_BASE_URL")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("NODE_ENV")
        .stdin(std::process::Stdio::null())
        .args(args);
    if let Some(value) = force_color {
        command.env("FORCE_COLOR", value);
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

/// The rc/stream/wording contract shared by all four cases, in both colour
/// modes.
///
/// `plain` and `forced` are the measured byte strings; `head` is the refusal
/// site's prefix (`error: ` for the parser family, `Error: ` for the validation
/// family) and `painted` says whether `FORCE_COLOR=1` adds SGR. Exact-byte
/// equality already implies both, but the explicit checks keep the intent
/// legible when a future rendering change makes the table stale.
fn assert_rejection(argv: &[&str], head: &str, painted: bool, plain: &str, forced: &str) {
    let (observed, _dir) = run(None, argv);
    assert_eq!(
        observed.code,
        Some(1),
        "{argv:?} must exit 1; stderr {:?}",
        observed.stderr
    );
    assert_eq!(
        observed.stdout, "",
        "{argv:?} must be stderr-only; stdout was {:?}",
        observed.stdout
    );
    assert_eq!(observed.stderr, plain, "{argv:?} plain stderr bytes");
    assert!(
        observed.stderr.starts_with(head),
        "{argv:?} must start at its refusal site's prefix {head:?}: {:?}",
        observed.stderr
    );
    assert!(
        !observed.stderr.starts_with("codeness:"),
        "{argv:?} is a refusal, not a run error: {:?}",
        observed.stderr
    );
    assert!(
        observed.stderr.contains("--tmux"),
        "{argv:?} must name the flag: {:?}",
        observed.stderr
    );

    let (forced_colour, _dir) = run(Some("1"), argv);
    assert_eq!(
        forced_colour.code,
        Some(1),
        "{argv:?} with FORCE_COLOR=1 must still exit 1"
    );
    assert_eq!(
        forced_colour.stdout, "",
        "{argv:?} with FORCE_COLOR=1 must stay stderr-only"
    );
    assert_eq!(
        forced_colour.stderr, forced,
        "{argv:?} FORCE_COLOR=1 stderr bytes"
    );
    assert_eq!(
        forced_colour.stderr.contains("\u{1b}["),
        painted,
        "{argv:?}: painted={painted}; stderr {:?}",
        forced_colour.stderr
    );
}

/// `--tmux=` — an empty value. clap reports TooManyValues naming the empty
/// value; `legacy_unknown_option_for_a_valued_tmux` reshapes the whole token
/// into commander's unknown-option sentence, so the trailing `=` survives.
#[test]
fn empty_valued_tmux_is_the_bare_parser_unknown_option() {
    assert_rejection(
        &["--tmux="],
        "error: ",
        false,
        "error: unknown option '--tmux='\n(Did you mean --tmux?)\n",
        "error: unknown option '--tmux='\n(Did you mean --tmux?)\n",
    );
}

/// commander's `suggestSimilar` appends `(Did you mean --tmux?)` for values of
/// at most two characters, and stops at three.
#[test]
fn valued_tmux_suggestion_stops_at_the_three_character_boundary() {
    assert_rejection(
        &["--tmux=x"],
        "error: ",
        false,
        "error: unknown option '--tmux=x'\n(Did you mean --tmux?)\n",
        "error: unknown option '--tmux=x'\n(Did you mean --tmux?)\n",
    );
    assert_rejection(
        &["--tmux=cla"],
        "error: ",
        false,
        "error: unknown option '--tmux=cla'\n",
        "error: unknown option '--tmux=cla'\n",
    );
}

/// `--tmux=unknown` — the same parser rejection with the value echoed back
/// (`--tmux` is boolean, so commander never accepts an attached value).
#[test]
fn illegally_valued_tmux_is_the_bare_parser_unknown_option() {
    assert_rejection(
        &["--tmux=unknown"],
        "error: ",
        false,
        "error: unknown option '--tmux=unknown'\n",
        "error: unknown option '--tmux=unknown'\n",
    );
}

/// Bare `--tmux` never reaches a parser rejection: the flag takes no value, so
/// clap accepts it and `validation::TmuxRefusal` refuses it for the missing
/// `--worktree` (`src/main.tsx:1176-1178`). That site uses capital `Error: `
/// — not the parser's `error:` — and `main.rs:318-326` paints it red at
/// colour level > 0, which `FORCE_COLOR=1` reproduces on a pipe.
#[test]
fn bare_tmux_is_the_validation_refusal_not_a_parser_error() {
    assert_rejection(
        &["--tmux"],
        "Error: ",
        true,
        "Error: --tmux requires --worktree\n",
        "\u{1b}[31mError: --tmux requires --worktree\u{1b}[39m\n\u{1b}[31m\u{1b}[39m",
    );
}

/// `--tmux classic` — `classic` is a prompt operand, not an option value, so
/// clap accepts the argv and the same validation refusal wins before any
/// session or provider work. A clap arity error here would mean `--tmux` had
/// grown a value, i.e. the `--tmux=classic` acceptance `cli_args.rs:1285-1298`
/// forbids.
#[test]
fn tmux_with_a_stray_positional_is_the_validation_refusal() {
    assert_rejection(
        &["--tmux", "classic"],
        "Error: ",
        true,
        "Error: --tmux requires --worktree\n",
        "\u{1b}[31mError: --tmux requires --worktree\u{1b}[39m\n\u{1b}[31m\u{1b}[39m",
    );
}
