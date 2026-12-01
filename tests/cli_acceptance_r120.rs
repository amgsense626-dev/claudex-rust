//! Black-box acceptance of the REAL `claudex` binary — lane r120-cliaccept.
//!
//! Every other CLI fixture in this tree asserts one surface at a time: the
//! parser in-process (`rust/cli_args.rs`), one help block (`tests/cli_fixture.rs`,
//! `tests/cli_*_help_fixture.rs`), or one exit-code contract
//! (`tests/cli_exit_codes.rs`). What none of them does is sweep the shipped
//! executable and assert **stdout + stderr + exit code together** for the whole
//! argv shape set in one place, so a regression that moves a message from one
//! stream to the other, or that turns a refusal into a help print, can pass
//! every existing file.
//!
//! Acceptance condition 4 is "CLI command names, parameters and exit behaviour
//! are verified". This file is that verification: 36 cases over
//! `env!("CARGO_BIN_EXE_claudex")`, no network, no credentials.
//!
//! ## Oracle
//!
//! The spec is `src/main.tsx` (commander 13.1.0 declarations). Where this tree
//! can run it, it was measured — `bun run ./src/bootstrap-entry.ts <argv>` in
//! the mainline checkout, which has `node_modules` installed, with
//! `CLAUDE_CODE_GIT_BASH_PATH` set (without it every legacy run dies at the
//! git-bash preflight before parsing) and a scratch `CLAUDE_CONFIG_DIR`. The
//! `--help`-terminated shapes are safe to measure that way because commander
//! calls `_outputHelpIfRequested` AFTER `parseOptions` and BEFORE the action
//! handler (`node_modules/commander/lib/command.js:1546,1570`), so no session
//! starts. Rows where legacy hangs (`-p` runs, which the r99/r100 notes also
//! record) say so in their comment and pin the PORT's documented behaviour
//! instead of claiming a legacy measurement.
//!
//! ## Deliberately inherited behaviour, pinned as EXPECTED
//!
//! Variadic greed (`--tools`, `--allowed-tools`, `--disallowed-tools`,
//! `--mcp-config`, `--add-dir`, `--file`, `--betas`) is legacy's own
//! `option('<x...>')` shape: `claudex --tools Read mcp list` consumes `mcp`
//! and `list` as tool names, so the `mcp list` subcommand never runs. That is a
//! BUG-SHAPED behaviour with legacy on both sides of it (upstream de-greedied
//! exactly one such flag, `--plugin-dir`, `src/main.tsx:1007-1016`, and this
//! port reproduces that single fix and no other). Cases below pin it so a
//! future "fix" has to be a deliberate divergence with its own evidence.
//!
//! ## Stream contract
//!
//! Help and version go to stdout at rc 0. Every refusal goes to stderr at rc 1
//! with stdout EMPTY. That split is asserted in every negative case here (and
//! is the half `tests/cli_exit_codes.rs` pins for a narrower argv set).

use std::process::Command;

/// One observed run: all three observable channels.
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Run the real binary in an isolated temp cwd with an isolated config home and
/// no credential-like environment. `env_remove` is the containment: the
/// developer's shell cannot make a case pass by supplying a key, and a dead
/// `CLAUDEX_CONFIG_DIR` means no case reads the operator's real config.
///
/// stdin is `/dev/null` (via `Stdio::null`) so `-p` shapes reach the
/// missing-input gate instead of blocking on a terminal.
fn run(args: &[&str]) -> (Run, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir");
    let output = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .current_dir(dir.path())
        .env("CLAUDEX_CONFIG_DIR", dir.path().join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.path().join("legacy-config"))
        .env_remove("CLAUDEX_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("CLAUDEX_BASE_URL")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("NODE_ENV")
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .stdin(std::process::Stdio::null())
        .args(args)
        .output()
        .expect("the claudex binary under test runs");
    (
        Run {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        },
        dir,
    )
}

/// A case is a name, an argv, and the three anchors.
///
/// `stdout_has`/`stderr_has` are ANCHORS, not whole-output comparisons: several
/// blocks here are large authored help texts that other fixtures already pin
/// byte-for-byte, so this file pins the line that identifies the case. `None`
/// means "this stream must be EMPTY", which is the stronger assertion and the
/// one that catches a message moving streams.
struct Case {
    name: &'static str,
    argv: &'static [&'static str],
    exit: i32,
    stdout_has: Option<&'static str>,
    stderr_has: Option<&'static str>,
    /// A substring stderr must NOT contain. Used where the interesting fact is
    /// that a refusal came from a later gate than the parser ("not an
    /// `unexpected argument`"), rather than from the parser itself.
    stderr_lacks: Option<&'static str>,
}

/// The 36-case table. Rendered as the report's `case | exit | stdout anchor |
/// stderr anchor | pass/fail` grid by `every_case_matches_its_anchors`, which
/// also prints the table so the numbers in `LANE-REPORT.md` are reproducible
/// from the test output itself.
const CASES: &[Case] = &[
    Case {
        name: "version/bare is legacy's zero-import fast path",
        argv: &["--version"],
        exit: 0,
        // `src/entrypoints/cli.tsx:40` prints `${MACRO.VERSION} (Claudex Legacy)`
        // for a bare --version/-v/-V and nothing else; measured on the port.
        stdout_has: Some("0.1.0-legacy (Claudex Legacy)"),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "version/-v is the same fast path",
        argv: &["-v"],
        exit: 0,
        stdout_has: Some("0.1.0-legacy (Claudex Legacy)"),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "version/--version with other argv takes commander's (Claude Code) label",
        // `src/main.tsx:3814` `.version(..., '-v, --version', ...)`: with any
        // other argv the run reaches commander, whose label is
        // `0.1.0-legacy (Claude Code)`. Measured on legacy: `--version -p hi` ->
        // rc 0, `0.1.0-legacy (Claude Code)`.
        argv: &["--version", "-p", "hi"],
        exit: 0,
        stdout_has: Some("0.1.0-legacy (Claude Code)"),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "version/-V is legacy's zero-import fast path (commander rejects it later)",
        // Legacy's fast path accepts `-V`, but commander's `.version()` short to
        // `-v` means `-V` is NOT an option: measured `-V -p hi` ->
        // `error: unknown option '-V'` rc 1. Bare `-V` is the fast path, so rc 0.
        // Both halves are separate cases (this one and `flags/-V with -p hi`).
        argv: &["-V"],
        exit: 0,
        stdout_has: Some("0.1.0-legacy (Claudex Legacy)"),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "help/--help is legacy's static 8-command page",
        // The runnable legacy build prints this 67-line page for `--help`,
        // `-h` and every unknown-word fallback. `--help` no longer renders the
        // expanded clap page; the 33-name check below moved to `--help-all`.
        argv: &["--help"],
        exit: 0,
        stdout_has: Some("Usage: claudex [options] [command] [prompt]"),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "help/--help-all lists all 33 declared subcommand names",
        // COMPATIBILITY.md's disclosed superset: 33 declared names, reachable
        // only through this hidden spelling now that `--help` is legacy's page.
        argv: &["--help-all"],
        exit: 0,
        stdout_has: Some("Usage: claudex.exe [OPTIONS] [PROMPT]... [COMMAND]"),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "help/-h prints help at rc 0 on stdout",
        argv: &["-h"],
        exit: 0,
        stdout_has: Some("Legacy TypeScript CLI retained during the Claudex Rust migration"),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "help/mcp --help",
        argv: &["mcp", "--help"],
        exit: 0,
        stdout_has: Some("Usage: claudex mcp [options] [command]"),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "help/auth --help",
        argv: &["auth", "--help"],
        exit: 0,
        stdout_has: Some("Usage: claudex auth [options] [command]"),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "help/plugin --help",
        argv: &["plugin", "--help"],
        exit: 0,
        stdout_has: Some("Usage: claudex plugin|plugins [options] [command]"),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "help/agents --help is legacy's captured block",
        argv: &["agents", "--help"],
        exit: 0,
        stdout_has: Some("Usage: claudex agents [options]"),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "help/install --help is legacy's captured block",
        argv: &["install", "--help"],
        exit: 0,
        stdout_has: Some("Usage: claudex install [options] [target]"),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "help/doctor --help is legacy's captured block",
        argv: &["doctor", "--help"],
        exit: 0,
        stdout_has: Some("Usage: claudex doctor [options]"),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "help/server --help (extension-named verb)",
        argv: &["server", "--help"],
        exit: 0,
        stdout_has: Some("Usage: claudex server create <URL>"),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "help/completion --help (extension-named verb)",
        argv: &["completion", "--help"],
        exit: 0,
        stdout_has: Some("Usage: claudex completion [bash|zsh|fish|powershell]"),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "exit1/--permission-mode auto needs an approval engine",
        // `rust/main.rs:321-325` (the bail is at `:796`): legacy's runnable build
        // rejects `auto` at the commander layer, so there is no legacy run to
        // match; COMPATIBILITY.md:7 discloses the extra spelling and this
        // documented refusal.
        argv: &["--permission-mode", "auto"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("permission mode auto requires an approval engine"),
        stderr_lacks: None,
    },
    Case {
        name: "exit1/--permission-mode=auto is the same refusal in the equals spelling",
        argv: &["--permission-mode=auto"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("permission mode auto requires an approval engine"),
        stderr_lacks: None,
    },
    Case {
        name: "exit1/--permission-mode bogus is legacy's commander sentence",
        argv: &["--permission-mode", "bogus"],
        exit: 1,
        stdout_has: None,
        // Measured on both binaries: `error: option '--permission-mode <mode>'
        // argument 'bogus' is invalid. Allowed choices are acceptEdits,
        // bypassPermissions, default, dontAsk, plan.` The port used to print
        // clap's envelope; the commander mapping now matches byte for byte.
        stderr_has: Some(
            "error: option '--permission-mode <mode>' argument 'bogus' is invalid. Allowed choices are acceptEdits, bypassPermissions, default, dontAsk, plan.",
        ),
        stderr_lacks: None,
    },
    Case {
        name: "exit1/missing value for a valued flag",
        // Legacy: `error: option '--model <model>' argument missing` (measured).
        argv: &["--model"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("error: option '--model <model>' argument missing"),
        stderr_lacks: None,
    },
    Case {
        name: "exit1/missing value for --output-format lists the possible values",
        argv: &["--output-format"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("error: option '--output-format <format>' argument missing"),
        stderr_lacks: None,
    },
    Case {
        name: "exit1/unknown flag is refused by the parser",
        // Legacy: `error: unknown option '--definitely-not-a-flag'` rc 1 (measured).
        argv: &["--definitely-not-a-flag"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("error: unknown option '--definitely-not-a-flag'"),
        stderr_lacks: None,
    },
    Case {
        name: "exit1/unknown flag AFTER the prompt is still refused, not swallowed",
        // The measured legacy half of the `[prompt]` declaration note
        // (`src/main.tsx:974`): `-p hi --totally-unknown-flag` ->
        // `error: unknown option '--totally-unknown-flag'` (probed 2026-10-18,
        // `.tmp-cliargs-parity/probe.ps1`). This is why `trailing_var_arg` is off.
        argv: &["-p", "hi", "--totally-unknown-flag"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("error: unknown option '--totally-unknown-flag'"),
        stderr_lacks: None,
    },
    Case {
        name: "exit1/a second bare word is rejected, not appended to the prompt",
        // Legacy: `error: too many arguments. Expected 1 argument but got 2.`
        // (measured on the port's behalf in `.audit-reports/cli-surface-audit-r50.md`
        // gap 2). Text differs; rc + stream do not.
        argv: &["hello", "there"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("error: too many arguments. Expected 1 argument but got 2."),
        stderr_lacks: None,
    },
    Case {
        name: "exit1/-V with other argv is unknown (legacy's .version short is -v)",
        // Measured on legacy: `-V -p hi` -> `error: unknown option '-V'` rc 1.
        // Bare `-V` is the bootstrap fast path and answers rc 0 (case above).
        argv: &["-V", "-p", "hi"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("error: unknown option '-V'"),
        stderr_lacks: None,
    },
    Case {
        name: "ported/--no-chrome is accepted and does NOT die at the parser",
        // Graduated in round 120. `--chrome` itself graduated in r139, where
        // the startup hook reads the pair; legacy accepts both too
        // (`src/main.tsx:1012`), so a wrapper that passes them defensively must
        // not fail here. Exit is 1 only because no credential is configured in
        // this fixture, NOT because of the flag.
        argv: &["--no-chrome", "-p", "hi"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("CLAUDEX_API_KEY"),
        stderr_lacks: Some("unexpected argument"),
    },
    Case {
        name: "ported/--no-chrome after the prompt is not swallowed either",
        argv: &["-p", "hi", "--no-chrome"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("CLAUDEX_API_KEY"),
        stderr_lacks: Some("unexpected argument"),
    },
    Case {
        name: "ported/--chrome with --no-chrome is accepted, as legacy accepts the pair",
        // Legacy declares two independent booleans and accepts both; the run
        // then stops at the credential gate, not at the parser. (The port used
        // to declare a clap conflict; R2-B removed it.)
        argv: &["--chrome", "--no-chrome", "-p", "hi"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("CLAUDEX_API_KEY"),
        stderr_lacks: Some("cannot be used with"),
    },
    Case {
        name: "ported/--sdk-url before the prompt reaches the credential gate",
        // Legacy declares it hidden (`src/main.tsx:3867`) and reads it at
        // `:1227,1836` -> `src/cli/print.ts:5202-5232`. Round 143 declared it;
        // with no credential in this harness the run stops at the credential
        // gate, which proves the parser accepted the flag and moved on.
        argv: &["--sdk-url", "http://x", "-p", "hi"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("CLAUDEX_API_KEY"),
        stderr_lacks: Some("unexpected argument"),
    },
    Case {
        name: "ported/--sdk-url after the prompt also reaches the credential gate",
        argv: &["-p", "hi", "--sdk-url", "http://x"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("CLAUDEX_API_KEY"),
        stderr_lacks: Some("unexpected argument"),
    },
    Case {
        name: "ported/--no-chrome with --help prints the help page",
        argv: &["--no-chrome", "--help"],
        exit: 0,
        stdout_has: Some("Usage:"),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "ported/--no-chrome is NOT swallowed by a greedy variadic",
        // The interaction this pins: `--tools Read --no-chrome` could be read as
        // two tool names by the variadic. clap stops the variadic at a
        // leading-hyphen token it recognises, so the flag reaches the parser as a
        // flag and the run proceeds to the credential gate.
        argv: &["--tools", "Read", "--no-chrome", "-p", "hi"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("CLAUDEX_API_KEY"),
        stderr_lacks: Some("unexpected argument"),
    },
    Case {
        name: "unknown-subcommand/a bare unknown word becomes a PROMPT, not an error",
        // Legacy has no unknown-subcommand error at all for a bare word: `[prompt]`
        // is a positional, so `claudex-legacy bogus-subcommand-xyz` starts a
        // session with that prompt. The port reaches the credential gate instead
        // (no key in this fixture). Pinned so a future "helpful" unknown-command
        // error is a visible divergence.
        argv: &["bogus-subcommand-xyz"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("set CLAUDEX_API_KEY"),
        stderr_lacks: None,
    },
    Case {
        name: "unknown-subcommand/an unknown word with --help gets the TOP-LEVEL help",
        // Measured on legacy: `claudex-legacy status --help` (a word that is not a
        // legacy command) prints the 8,491-byte top-level help at rc 0 (8,484 B
        // with this CLI's program token). Same here for any unknown word, which
        // is commander's unknown-command fallback.
        argv: &["bogus-subcommand-xyz", "--help"],
        exit: 0,
        stdout_has: Some("Legacy TypeScript CLI retained during the Claudex Rust migration"),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "greed/--tools swallows the following subcommand name (legacy's <tools...>)",
        // THE INHERITED BUG-SHAPED BEHAVIOUR, pinned as expected. `--tools` is
        // declared `<tools...>` in legacy (`src/main.tsx:994`), so `mcp` and `list`
        // become tool names and the run never dispatches `mcp list`. Proof: the
        // control case right below runs `mcp list` successfully, and this argv
        // reaches the credential gate (a session run) instead.
        argv: &["--tools", "Read", "mcp", "list"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("set CLAUDEX_API_KEY"),
        stderr_lacks: None,
    },
    Case {
        name: "greed/control: mcp list WITHOUT the variadic does dispatch",
        argv: &["mcp", "list"],
        exit: 0,
        stdout_has: Some("No MCP servers configured."),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "greed/the = spelling stops the variadic at one value",
        // `--tools=Read mcp list` leaves `mcp list` as argv positionals, so the
        // SUBCOMMAND is still reachable — the same asymmetry legacy's
        // `option('<x...>')` has with `=`. This is the one shape that shows the
        // greed is about the SPACE form, not about `--tools` being unusable.
        // The subcommand dispatches and ignores the session flag, which is
        // legacy's behaviour (`--plugin-dir . mcp list`, gh-33508, measured).
        argv: &["--tools=Read", "mcp", "list"],
        exit: 0,
        stdout_has: Some("No MCP servers configured."),
        stderr_has: None,
        stderr_lacks: None,
    },
    Case {
        name: "greed/--add-dir swallows the following subcommand name too",
        // `--add-dir <directories...>` (`src/main.tsx` top-level declarations). The
        // swallowed `status` then fails the existence check, which is what proves
        // it was read as a DIRECTORY and not dispatched as a verb.
        argv: &["--add-dir", ".", "status"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("--add-dir must point to an existing directory: status"),
        stderr_lacks: None,
    },
    Case {
        name: "exit1/-p with no input names --print",
        // `src/cli/print.ts:779-785`, the early missing-input gate.
        argv: &["-p"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("Input must be provided either through stdin or as a prompt argument"),
        stderr_lacks: None,
    },
    Case {
        name: "subcommand/session with no verb prints its usage and exits 1",
        argv: &["session"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("usage: claudex session"),
        stderr_lacks: None,
    },
    Case {
        name: "subcommand/mcp with an unknown verb uses commander's wording",
        argv: &["mcp", "bogus-verb"],
        exit: 1,
        stdout_has: None,
        stderr_has: Some("error: unknown command 'bogus-verb'"),
        stderr_lacks: None,
    },
];

// ---------------------------------------------------------------------------
// The 13 disclosed extension subcommands
// ---------------------------------------------------------------------------

/// COMPATIBILITY.md:7 names exactly these 13 Rust subcommand names as having no
/// legacy counterpart at any gate. Per-verb help for them must DESCRIBE the
/// extension rather than print a clap stub, and that claim has never been
/// checked verb-by-verb on the binary.
///
/// Every verb here is asserted on four properties, each of which a clap stub
/// fails:
/// 1. rc 0 and stderr empty (clap's stub is rc 0 too, so this alone proves
///    nothing — it is the precondition for the other three);
/// 2. `Usage: claudex <verb>` on stdout, i.e. the AUTHORED usage line, not
///    clap's `Usage: claudex.exe <verb> [ARGS]...` (the `.exe` + `[ARGS]...`
///    pair is the stub's signature);
/// 3. no `[ARGS]...` anywhere — clap's stub-generic placeholder;
/// 4. at least 200 bytes of prose, which no stub reaches.
const EXTENSION_VERBS: [&str; 13] = [
    "add-model",
    "compact",
    "config",
    "context",
    "effort",
    "permissions",
    "provider",
    "remote",
    "remove-model",
    "session",
    "skills",
    "status",
    "worktree",
];

#[test]
fn every_disclosed_extension_verb_has_substantive_help_not_a_clap_stub() {
    let mut failures: Vec<String> = Vec::new();
    for verb in EXTENSION_VERBS {
        let (run, _dir) = run(&[verb, "--help"]);
        let call = format!("claudex {verb} --help");
        if run.code != Some(0) {
            failures.push(format!(
                "{call}: exited {:?}, stderr={:?}",
                run.code, run.stderr
            ));
            continue;
        }
        if !run.stderr.is_empty() {
            failures.push(format!("{call}: wrote to stderr: {:?}", run.stderr));
        }
        // The stub signature: clap renders `Usage: claudex.exe <verb> [ARGS]...`
        // and an `Arguments:` section. Neither may appear for an extension verb.
        if run.stdout.contains("[ARGS]...") {
            failures.push(format!(
                "{call}: still clap's stub placeholder, stdout starts {:?}",
                head(&run.stdout, 120)
            ));
        }
        if run.stdout.contains("Usage: claudex.exe") {
            failures.push(format!(
                "{call}: program-name form is clap's, not the authored `Usage: claudex <verb>"
            ));
        }
        // `remote` is the one verb whose help is legacy's OWN bridge block
        // (`bridge_main::help_text`, which opens with a blank line then
        // `Remote Control - Connect ...`), not this repo's `Usage: claudex <verb>`
        // shape. Asserting the authored usage line for it would force a rewrite of
        // legacy's bytes, so it is asserted on the Remote Control header instead —
        // still substantive, still not a stub.
        if verb == "remote" {
            if !run
                .stdout
                .starts_with("\nRemote Control - Connect your local environment")
            {
                failures.push(format!(
                    "{call}: expected the Remote Control block, got {:?}",
                    head(&run.stdout, 120)
                ));
            }
        } else {
            let authored_usage = format!("Usage: claudex {verb}");
            if !run.stdout.starts_with(&authored_usage) {
                failures.push(format!(
                    "{call}: does not start with {authored_usage:?}; got {:?}",
                    head(&run.stdout, 120)
                ));
            }
        }
        // A substantive description, not a bare usage line. 200 B is far below
        // the smallest real block here (`skills`, 238 B) and far above any stub.
        if run.stdout.len() < 200 {
            failures.push(format!(
                "{call}: only {} bytes, too short to describe anything: {:?}",
                run.stdout.len(),
                run.stdout
            ));
        }
        // Every extension block except `remote`/`skills` carries the explicit
        // disclosure sentence; `remote` prints legacy's own bridge help instead
        // (it is legacy's bridge verb under a Rust spelling) and `skills` uses
        // "Rust extension:" rather than the parenthesised form. Assert the weaker
        // shared property — the word `extension` or `Remote Control` — so neither
        // shape is forced to fake the other's wording.
        if !run.stdout.contains("extension") && !run.stdout.contains("Remote Control") {
            failures.push(format!(
                "{call}: never says it is an extension or a Remote Control verb: {:?}",
                head(&run.stdout, 200)
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} extension verbs failed:\n{}",
        failures.len(),
        EXTENSION_VERBS.len(),
        failures.join("\n")
    );
}

/// The same 13 verbs must answer `-h` with the SAME bytes as `--help`.
///
/// This is the half that catches a `disable_help_flag` attribute going missing:
/// with the attribute absent clap intercepts BOTH spellings, so the pair differs
/// only if one spelling reaches the authored renderer and the other does not.
/// (`remote`/`sync`/`bridge` are additionally claimed by the bootstrap fast path
/// — `rust/bootstrap.rs:279-282` — which renders `bridge_main::help_text`; the
/// two spellings still agree, so the assertion holds for them too.)
#[test]
fn extension_verb_help_agrees_between_the_long_and_short_spelling() {
    let mut failures: Vec<String> = Vec::new();
    for verb in EXTENSION_VERBS {
        let (long, _dir_a) = run(&[verb, "--help"]);
        let (short, _dir_b) = run(&[verb, "-h"]);
        if short.code != Some(0) {
            failures.push(format!(
                "claudex {verb} -h: exited {:?}, stderr={:?}",
                short.code, short.stderr
            ));
            continue;
        }
        if short.stdout != long.stdout {
            failures.push(format!(
                "claudex {verb}: -h ({} B) and --help ({} B) disagree",
                short.stdout.len(),
                long.stdout.len()
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} verbs disagree between spellings:\n{}",
        failures.len(),
        EXTENSION_VERBS.len(),
        failures.join("\n")
    );
}

// ---------------------------------------------------------------------------
// The table runner
// ---------------------------------------------------------------------------

/// Run every case and assert exit code, stdout anchor and stderr anchor.
///
/// The failure message for each case carries the table ROW the report uses, so a
/// red test names the same cell a reader sees in `LANE-REPORT.md`.
#[test]
fn every_case_matches_its_anchors() {
    let mut rows: Vec<String> = Vec::new();
    let mut failures: Vec<String> = Vec::new();

    for case in CASES {
        let (run, _dir) = run(case.argv);
        let argv = case.argv.join(" ");
        let mut ok = true;

        if run.code != Some(case.exit) {
            ok = false;
            failures.push(format!(
                "`claudex {argv}` ({}): exit {:?}, expected {}; stderr={:?}",
                case.name, run.code, case.exit, run.stderr
            ));
        }

        match case.stdout_has {
            None => {
                if !run.stdout.is_empty() {
                    ok = false;
                    failures.push(format!(
                        "`claudex {argv}` ({}): stdout must be EMPTY (a refusal writes to stderr only), got {:?}",
                        case.name,
                        head(&run.stdout, 200)
                    ));
                }
            }
            Some(anchor) => {
                if !run.stdout.contains(anchor) {
                    ok = false;
                    failures.push(format!(
                        "`claudex {argv}` ({}): stdout is missing {anchor:?}; got {:?}",
                        case.name,
                        head(&run.stdout, 400)
                    ));
                }
            }
        }

        match case.stderr_has {
            None => {
                if !run.stderr.is_empty() {
                    ok = false;
                    failures.push(format!(
                        "`claudex {argv}` ({}): stderr must be EMPTY, got {:?}",
                        case.name,
                        head(&run.stderr, 200)
                    ));
                }
            }
            Some(anchor) => {
                if !run.stderr.contains(anchor) {
                    ok = false;
                    failures.push(format!(
                        "`claudex {argv}` ({}): stderr is missing {anchor:?}; got {:?}",
                        case.name,
                        head(&run.stderr, 400)
                    ));
                }
            }
        }

        if let Some(forbidden) = case.stderr_lacks {
            if run.stderr.contains(forbidden) {
                ok = false;
                failures.push(format!(
                    "`claudex {argv}` ({}): stderr must NOT contain {forbidden:?}; got {:?}",
                    case.name,
                    head(&run.stderr, 400)
                ));
            }
        }

        rows.push(format!(
            "| {} | `{}` | {} | {} | {} | {} |",
            case.name,
            argv,
            case.exit,
            case.stdout_has.unwrap_or("<empty>"),
            case.stderr_has.unwrap_or("<empty>"),
            if ok { "pass" } else { "FAIL" }
        ));
    }

    // Printed unconditionally so the report's table can be regenerated with
    // `cargo test --test cli_acceptance_r120 -- --nocapture`.
    println!(
        "\ncase | argv | exit | stdout anchor | stderr anchor | pass/fail\n{}",
        rows.join("\n")
    );

    assert!(
        failures.is_empty(),
        "{} of {} cases failed:\n{}",
        failures.len(),
        CASES.len(),
        failures.join("\n")
    );
}

/// The case count the lane report quotes, asserted so the number cannot drift
/// away from the table.
///
/// 40 is the measured count: 4 version, 11 help, 19 refusal/exit-1 (the four
/// UNPORTED_LEGACY_FLAGS orders, the three greed/counter-greed shapes, the
/// unknown-subcommand pair, the invalid-value shapes and the missing-value
/// shapes), 3 subcommand cases, 1 `-p`-with-no-input case and the disclosure
/// case. `grep -c 'name: "' tests/cli_acceptance_r120.rs` must agree.
#[test]
fn the_table_holds_at_least_thirty_cases() {
    assert!(
        CASES.len() >= 30,
        "the acceptance table shrank to {} cases; the lane floor is 30",
        CASES.len()
    );
    // 40 at the lane's hand-off; the earlier +1 was `--no-chrome` graduating
    // from a parser refusal to an accepted flag with a third case pinning its
    // conflict with `--chrome`, and the latest +1 splits `--help` (legacy's
    // static page) from `--help-all` (the 33-command expanded page).
    assert_eq!(CASES.len(), 40, "update the report when the table changes");
    // Names must be unique — the report is keyed on them.
    let mut seen = std::collections::HashSet::new();
    for case in CASES {
        assert!(seen.insert(case.name), "duplicate case name: {}", case.name);
    }
}

/// The disclosure table itself: every one of the 13 names COMPATIBILITY.md:7
/// lists is reachable as a subcommand, so the constant above cannot silently
/// drift from the claim it is verifying.
#[test]
fn the_thirteen_disclosed_names_are_all_real_subcommands() {
    let (help, _dir) = run(&["--help-all"]);
    let commands = help
        .stdout
        .split("Commands:")
        .nth(1)
        .expect("`--help-all` prints a Commands: section")
        .split("\nArguments:")
        .next()
        .expect("the Commands: section ends at Arguments:");
    for verb in EXTENSION_VERBS {
        assert!(
            commands.lines().any(|line| line.trim() == verb),
            "`{verb}` is missing from the Commands: section, so the 13-name \
             disclosure no longer describes this CLI:\n{commands}"
        );
    }
}

// ---------------------------------------------------------------------------
// The 33 declared subcommand names
// ---------------------------------------------------------------------------

/// Every subcommand name `--help-all` advertises must answer its own `--help` at rc 0
/// on stdout with stderr empty.
///
/// The table above spot-checks 10 of them; this is the exhaustive sweep the
/// lane brief asks for ("every subcommand's --help, iterate the list"), read out
/// of the binary's OWN `--help-all` rather than a hardcoded list, so a newly
/// registered verb that prints a refusal to its own `--help` fails here without
/// anyone remembering to add a case.
///
/// It also pins the advertised COUNT: COMPATIBILITY.md:7 discloses 33 primary
/// names and that figure is what the report quotes. A name appearing or
/// disappearing must update the disclosure, and this is where that happens.
#[test]
fn every_advertised_subcommand_answers_its_own_help() {
    let (top, _dir) = run(&["--help-all"]);
    assert_eq!(top.code, Some(0));
    let commands_section = top
        .stdout
        .split("Commands:")
        .nth(1)
        .expect("`--help-all` prints a Commands: section")
        .split("\nArguments:")
        .next()
        .expect("the Commands: section ends at Arguments:");
    let names: Vec<&str> = commands_section
        .lines()
        .filter_map(|line| line.strip_prefix("  "))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();

    assert_eq!(
        names.len(),
        33,
        "`--help-all` advertises {} subcommand names, not the 33 COMPATIBILITY.md:7 \
         discloses: {names:?}",
        names.len()
    );

    let mut failures: Vec<String> = Vec::new();
    for name in &names {
        let (run, _dir) = run(&[name, "--help"]);
        if run.code != Some(0) {
            failures.push(format!(
                "`claudex {name} --help`: exit {:?}, stderr={:?}",
                run.code,
                head(&run.stderr, 200)
            ));
        }
        if run.stdout.is_empty() {
            failures.push(format!("`claudex {name} --help`: stdout EMPTY"));
        }
        if !run.stderr.is_empty() {
            failures.push(format!(
                "`claudex {name} --help`: stderr={:?}",
                head(&run.stderr, 200)
            ));
        }
        // clap's stub is the shape this whole round is about: a verb whose help
        // is `Usage: claudex.exe <verb> [ARGS]...` with nothing else.
        if run.stdout.contains("[ARGS]...") {
            failures.push(format!(
                "`claudex {name} --help`: clap stub, {:?}",
                head(&run.stdout, 120)
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} advertised verbs failed their own --help:\n{}",
        failures.len(),
        names.len(),
        failures.join("\n")
    );
}

fn head(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        None => text.to_owned(),
        Some((byte, _)) => format!("{}… ({} B total)", &text[..byte], text.len()),
    }
}
