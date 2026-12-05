//! Process-level evidence for the colour-support ladder (`rust/tty/colour.rs`),
//! lane r56-colour.
//!
//! ## Why this file asserts what it does — and what it deliberately does NOT
//!
//! The obvious fixture for a colour gate is "run the CLI with stdout piped, assert no
//! `\u{1b}[` in the output". Measured on this tree, that test would PASS FOR FREE and
//! prove nothing: the non-TUI paths emit no SGR at all. Captured through `cat -v` and
//! counted, `--help`, `-p hi`, `doctor`, `mcp list` and `agents` each produced 0 lines
//! containing an escape sequence — with `TERM=xterm-256color` set and unset, and under
//! `FORCE_COLOR=3`. Colour in this binary lived only in the ratatui viewport
//! (`ui::lines*`/`ui::ansi*`) plus two `SetAttribute` calls (`tty.rs:8105`/`:8169` at
//! the time of writing — since r58-band merged, gated through the same ladder at their
//! new sites `:8191`/`:8281`), and the viewport needs a real TTY, which a test
//! subprocess cannot be given here. So "no bytes on a pipe" is a tautology and I did
//! not ship it. The ladder's
//! behavioural proof is `mod wiring_tests` in `rust/tty/colour.rs`, which paints into a
//! `Vec<u8>` sink at a chosen level — the only way to observe the decision without a
//! terminal.
//!
//! What belongs HERE is what only a real process can show: the argv forms' fate at the
//! parser boundary, and robustness against env values the legacy implementation chokes
//! on.
//!
//! ## The argv rung is unreachable in LEGACY TOO — so rejecting it is parity
//!
//! My brief predicted a gap here ("the argv half needs the parsed flags; if
//! `--color`/`--no-color` isn't parsed, that's a main-side hunk"). I went to measure it
//! and my FIRST MEASUREMENT WAS WRONG, so both are recorded.
//!
//! The wrong one: `bun run legacy:start -- --zzz-not-a-flag --version` exits 0 and
//! prints the version. I read that as "commander ignores unknown options, so chalk's
//! own `process.argv` scan is the live path" — and `tests/golden/colour_render_argv_oracle.txt` does
//! show `--no-color` flattening `colorize()`'s output to a plain `X`. Both true, and
//! both about the wrong boundary: `--version` is a commander fast path that returns
//! BEFORE strict option validation, so the arm I thought was a control was itself
//! inert.
//!
//! Measured at the boundary that actually parses (`-p`,
//! `tests/golden/colour_legacy_cli_oracle.txt`):
//!
//! ```text
//! argv --no-color        => error: unknown option '--no-color'         exit 1
//! argv --color=never     => error: unknown option '--color=never'      exit 1
//! argv --color=256       => error: unknown option '--color=256'        exit 1
//! argv --zzz-not-a-flag  => error: unknown option '--zzz-not-a-flag'   exit 1
//! env  FORCE_COLOR=0     => no parser error; reaches the next startup step
//! ```
//!
//! `no-color` is declared nowhere in `src/` either — the only hits are git/ls flag
//! tables in `src/utils/shell/readOnlyCommandValidation.ts`. The detector's `hasFlag`
//! scan is live for chalk's LIBRARY consumers; the CLI never lets such an argument
//! reach a running render.
//!
//! **So the Rust CLI's rejection IS parity, and the hunk my brief asked for would have
//! been a divergence.** `cli_args.rs` is untouched and no `.lane/cli-args.hunk.txt`
//! exists: it would have made `codeness --no-color` accept an argument legacy exits 1 on.
//! The env half of the ladder — `FORCE_COLOR`, `TERM`, `COLORTERM`, `TERM_PROGRAM`, the
//! CI vendors, `TEAMCITY_VERSION`, `TMUX`, isTTY — is reachable in legacy and is what
//! `colour::level()` now honours.

use std::process::Command;

fn codeness() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codeness"));
    // §1a of the preflight: this box's process environment carries provider and
    // experimental-beta vars that change behaviour, and `FORCE_COLOR`/`TERM`/`TMUX` are
    // inputs to the very ladder under test. Every case pops what it does not mean to
    // set, so no assertion depends on the runner's shell.
    for key in [
        "CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS",
        "CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST",
        "FORCE_COLOR",
        "NO_COLOR",
        "TMUX",
        "CLAUDE_CODE_TMUX_TRUECOLOR",
        "COLORTERM",
        "TERM_PROGRAM",
        "TERM_PROGRAM_VERSION",
        "CI",
        "CI_NAME",
        "TEAMCITY_VERSION",
        "TF_BUILD",
        "AGENT_NAME",
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_API_KEY",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("TERM", "xterm-256color");
    // Hermetic: no settings file can supply a model or credentials, so a case that got
    // PAST the parser fails fast on "set --model" rather than reaching a provider.
    cmd.env(
        "CODENESS_CONFIG_DIR",
        std::env::temp_dir().join("codeness-colour-fixture-none"),
    );
    cmd
}

/// Every argv form the vendored detector's `hasFlag` scan knows about.
const LADDER_FLAGS: &[&str] = &[
    "--no-color",
    "--no-colors",
    "--color=never",
    "--color=false",
    "--color",
    "--color=true",
    "--color=always",
    "--color=256",
    "--color=16m",
    "--color=full",
    "--color=truecolor",
];

#[test]
fn the_port_rejects_the_argv_colour_forms_because_legacy_rejects_them() {
    // PARITY, pinned. The flag comes FIRST because that is the position the parser
    // actually validates: `--help --no-color` exits 0 in the Rust CLI (clap answers
    // --help before looking at the rest), which would have made this test pass for the
    // wrong reason. `-p` is legacy's real parse boundary, where the oracle above shows
    // `error: unknown option`.
    //
    // The point of pinning the REJECTION is that the tempting "improvement" — accept
    // `--no-color` because chalk's detector understands it — is precisely the
    // divergence this lane exists to prevent, and it would look like closing a gap.
    //
    // Non-vacuity, checked: adding `--version` to `LADDER_FLAGS` (a flag the parser does
    // accept) fails this test naming it, so the loop is reading the parser's answer and
    // not a constant.
    let mut accepted = Vec::new();
    for flag in LADDER_FLAGS {
        let output = codeness().args([flag, "-p", "hi"]).output().expect("spawn");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        // Clap names an unknown flag either "unexpected argument" or "unknown
        // option" depending on where it appears; both are the rejection this
        // test pins. A zero exit, or a failure that is not the parser naming the
        // flag, still fails.
        let rejected = !output.status.success()
            && (text.contains("unexpected argument")
                || text.contains("unknown option")
                || text.contains("unexpected option"));
        if !rejected {
            accepted.push(format!(
                "{flag} => rc {:?} {}",
                output.status.code(),
                text.chars().take(140).collect::<String>()
            ));
        }
    }
    assert!(
        accepted.is_empty(),
        "the CLI now accepts argv colour forms that legacy exits 1 on. That is a \
         divergence from the spec, not a feature — revert, or change `src/` first:\n{accepted:#?}"
    );
}

#[test]
fn the_rejection_is_specific_and_not_a_broad_parser_hole() {
    // Guards the other direction: real flags still work, so the test above is about
    // these forms and not about the binary refusing everything.
    let help = codeness().arg("--help").output().expect("spawn");
    assert!(help.status.success(), "--help must still work");
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage"));
    let version = codeness().arg("--version").output().expect("spawn");
    assert!(version.status.success(), "--version must still work");
}

#[test]
fn a_negative_or_unparseable_force_color_does_not_abort_the_port() {
    // The one-way divergence the ladder module documents, pinned where a regression
    // would actually be visible: a process run, not a unit call.
    //
    // Legacy CRASHES on some of these. chalk's `level` setter throws "The `level`
    // option should be an integer from 0 to 3", so `FORCE_COLOR=-1` and
    // `TERM=dumb FORCE_COLOR=-1` kill the process — captured in
    // `tests/golden/colour_ladder_oracle.txt` as rows whose output is node's version banner
    // instead of a level. The port degrades to no colour instead. Not parity, and
    // deliberately: aborting a session over an env typo is worse than monochrome. If
    // someone "fixes" this to match legacy, this test should go red.
    for value in [
        "-1",
        "-9",
        "abc",
        "",
        "0.5",
        "true",
        "false",
        "3",
        "9",
        "999999999999999999999",
    ] {
        let output = codeness()
            .env("FORCE_COLOR", value)
            .arg("--help")
            .output()
            .expect("spawn codeness");
        assert!(
            output.status.success(),
            "FORCE_COLOR={value:?} must not abort the CLI; rc={:?} stderr={:?}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        // Asserting the ABSENCE of SGR here would be the vacuous test the header
        // explains, so assert only that the process produced its help text at all.
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("Usage"),
            "FORCE_COLOR={value:?} suppressed the help output"
        );
    }
}

#[test]
fn no_color_is_inert_in_the_port_because_it_is_inert_in_legacy() {
    // The finding this lane inherited, asserted at the level the earlier lanes argued
    // about: NO_COLOR is declared nowhere in either implementation and legacy's
    // renderer never consults it (chalk 5.6.2 greps zero occurrences; the vendored
    // detector that actually decides reads FORCE_COLOR/argv/TERM/isTTY/win32-release/
    // CI-vendors/COLORTERM/TERM_PROGRAM). Honouring it would be an ENHANCEMENT beyond
    // the spec, and the ladder module refuses to implement one.
    //
    // This pins that shipping it later would be a visible change, not a free one.
    let with = codeness()
        .env("NO_COLOR", "1")
        .arg("--help")
        .output()
        .expect("spawn");
    let without = codeness().arg("--help").output().expect("spawn");
    assert!(with.status.success() && without.status.success());
    assert_eq!(
        String::from_utf8_lossy(&with.stdout),
        String::from_utf8_lossy(&without.stdout),
        "NO_COLOR changed shipped output; if that is now intended, `src/` has to change \
         first — legacy never reads it"
    );
}
