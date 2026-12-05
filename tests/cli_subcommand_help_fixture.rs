//! Per-subcommand help for the five legacy verbs that printed clap's generic
//! `[ARGS]...` stub — the M4 item in
//! `/e/agent/doge-code-main/.loop/r55-survey/CLI-SURFACE.md`.
//!
//! The pattern is the `skills` case at `tests/cli_fixture.rs:3037-3084` and the
//! `auth` goldens at `tests/cli_fixture.rs:2466-2523`: byte equality against
//! captured legacy output, plus the failure cases still failing.
//!
//! Provenance of the expected bytes. Legacy's own help for each verb was
//! captured in this lane by running the legacy CLI's commander:
//!
//! ```text
//! cd E:/agent/doge-code-main
//! bun run ./src/bootstrap-entry.ts <verb> --help
//! ```
//!
//! rc 0, help on stdout, stderr empty, LF endings. The method was validated
//! first by reproducing the existing golden
//! `.tmp-cli-parity-audit/ts-auth-help.txt` (338 bytes) byte-for-byte before any
//! of the five was trusted.
//!
//! Two things were measured, not assumed, because they decide what this file
//! asserts and what it must NOT assert:
//!
//! 1. The bare word `help` is NOT a help request on these verbs. Legacy answers
//!    `error: too many arguments for '<verb>'. Expected 0 arguments but got 1.`
//!    at rc 1 — commander only adds a `help` subcommand under commands that
//!    declare subcommands, and none of these five does. So the handlers'
//!    existing refusal of the word stays as it is and is asserted below.
//! 2. `--help` is position-insensitive after the verb: legacy prints the help
//!    block for `agents extra --help`, `doctor --details --help`,
//!    `install 1.2.3 --help`, `install --help extra` and `doctor --help extra`
//!    alike, because commander's `outputHelpIfRequested` scans the option list
//!    before the action runs.

use std::process::Command;

/// Legacy's captured size for each verb MINUS 7 bytes: legacy's program name is
/// `codeness-legacy` (`src/main.tsx:974`) and this CLI's is `codeness`, so the two
/// listings differ by exactly that token and nothing else — the same arithmetic
/// the auth goldens record (`tests/cli_fixture.rs:2519-2523`) and the same
/// substitution `mcp_command` documents at `rust/commands.rs:616-618`.
///
/// Restating the sizes as `legacy - 7` makes the delta an assertion instead of a
/// comment, and a literal that lost its final newline or gained a stray space
/// fails here before it can pass a fuzzy `contains` check.
#[test]
fn subcommand_help_sizes_are_legacy_minus_the_program_token() {
    assert_eq!(AGENTS_HELP.len(), 263 - 7, "agents: {AGENTS_HELP:?}");
    assert_eq!(DOCTOR_HELP.len(), 296 - 7, "doctor: {DOCTOR_HELP:?}");
    assert_eq!(INSTALL_HELP.len(), 262 - 7, "install: {INSTALL_HELP:?}");
    assert_eq!(
        SETUP_TOKEN_HELP.len(),
        166 - 7,
        "setup-token: {SETUP_TOKEN_HELP:?}"
    );
    assert_eq!(UPDATE_HELP.len(), 140 - 7, "update: {UPDATE_HELP:?}");
}

/// The five verbs answer `--help` and `-h` with legacy's own bytes on stdout at
/// rc 0, where they previously answered clap's
/// `Usage: codeness[.exe] <verb> [ARGS]...`.
///
/// This is the gate for the `disable_help_flag = true` attributes on `Agents`,
/// `Doctor`, `Install`, `SetupToken` and `Update` (`rust/cli_args.rs`) and for
/// `subcommand_help_text` (`rust/commands.rs`). Remove an attribute and that
/// verb's assertion fails with clap's generic stub, exactly as the mcp/auth/
/// skills fixtures fail when their attribute is removed; the in-process tests in
/// `rust/commands.rs` cannot see that, because they call the function directly.
#[test]
fn five_legacy_verbs_print_captured_help_on_both_flag_spellings() {
    let dir = tempfile::tempdir().unwrap();
    let cases: &[(&str, &str)] = &[
        ("agents", AGENTS_HELP),
        ("doctor", DOCTOR_HELP),
        ("install", INSTALL_HELP),
        ("setup-token", SETUP_TOKEN_HELP),
        ("update", UPDATE_HELP),
    ];
    for (verb, wanted) in cases {
        for spelling in ["--help", "-h"] {
            let out = run(dir.path(), &[verb, spelling]);
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            assert_eq!(
                out.status.code(),
                Some(0),
                "`codeness {verb} {spelling}` exited {:?}, stderr={stderr:?}",
                out.status.code()
            );
            assert_eq!(
                &stdout, wanted,
                "`codeness {verb} {spelling}` printed the wrong bytes"
            );
            assert!(
                !stdout.contains("[ARGS]"),
                "clap intercepted the help flag for `{verb} {spelling}`: {stdout:?}"
            );
            assert!(
                stderr.is_empty(),
                "`codeness {verb} {spelling}` also wrote to stderr: {stderr:?}"
            );
        }
    }
}

/// The `upgrade` alias shares `update`'s variant, so it must share its bytes.
/// Left to clap, the alias path prints `Usage: codeness.exe upgrade [ARGS]...`
/// while `update --help` prints commander's block — the same split the `plugins`
/// alias had to be fixed for (`rust/cli_args.rs:687-692`).
#[test]
fn upgrade_alias_shares_update_help_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let alias =
        String::from_utf8_lossy(&run(dir.path(), &["upgrade", "--help"]).stdout).into_owned();
    let canonical =
        String::from_utf8_lossy(&run(dir.path(), &["update", "--help"]).stdout).into_owned();
    assert_eq!(
        alias, UPDATE_HELP,
        "`upgrade --help` diverged from the capture"
    );
    assert_eq!(
        alias, canonical,
        "`upgrade --help` and `update --help` disagree"
    );
}

/// Help wins over the tokens a verb would otherwise reject, because commander
/// scans the option list before the action runs. Measured on legacy for each
/// form asserted here.
#[test]
fn help_beats_a_positional_or_a_sibling_flag_after_the_verb() {
    let dir = tempfile::tempdir().unwrap();
    let cases: &[(&[&str], &str)] = &[
        (&["agents", "extra", "--help"], AGENTS_HELP),
        (&["doctor", "--details", "--help"], DOCTOR_HELP),
        (&["doctor", "--help", "extra"], DOCTOR_HELP),
        (&["install", "1.2.3", "--help"], INSTALL_HELP),
        (&["install", "--help", "extra"], INSTALL_HELP),
        (&["update", "--local", "--help"], UPDATE_HELP),
    ];
    for (argv, wanted) in cases {
        let out = run(dir.path(), argv);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(
            out.status.code(),
            Some(0),
            "`codeness {argv:?}` exited {:?}, stdout={stdout:?}",
            out.status.code()
        );
        assert_eq!(
            &stdout, wanted,
            "`codeness {argv:?}` did not print the help block"
        );
    }
}

/// `--setting-sources` takes a value, so a help flag sitting in that value
/// position is the VALUE, not a help request — and neither spelling may print
/// the help block. This is the parse path behind the `subcommand_help_text`
/// loop's `tokens.next()`: a flat scan for `--help`/`-h` would answer these two
/// argv shapes with the byte-exact block at rc 0, where legacy reads `--help` as
/// an invalid source name and refuses.
///
/// Measured on the legacy binary, both forms exit 1 on stderr with
/// `Error processing --setting-sources: Invalid setting source: <--help|-h>.
/// Valid options are: user, project, local` and write nothing to stdout. The
/// `=` spelling is a single argv token (`--setting-sources=-h`), so commander
/// splits on the first `=` and validates `-h` as the value. This CLI reaches the
/// same decision with its own envelope (`codeness: Invalid setting source: ...`,
/// the pre-existing prefix difference on this surface, asserted by substring);
/// what matters for the parse is that the value is rejected and help is NOT
/// printed. Remove the `tokens.next()` from `subcommand_help_text` and the first
/// case starts printing `AGENTS_HELP` on stdout at rc 0: red.
#[test]
fn a_help_flag_in_the_setting_sources_value_position_is_not_help() {
    let dir = tempfile::tempdir().unwrap();
    for (argv, value) in [
        (vec!["agents", "--setting-sources", "--help"], "--help"),
        (vec!["agents", "--setting-sources=-h"], "-h"),
    ] {
        let out = run(dir.path(), &argv);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(
            out.status.code(),
            Some(1),
            "`codeness {argv:?}` exited {:?}, not the refusal rc 1; stdout={stdout:?} stderr={stderr:?}",
            out.status.code()
        );
        assert!(
            stdout.is_empty(),
            "`codeness {argv:?}` wrote to stdout instead of refusing on stderr: {stdout:?}"
        );
        assert!(
            !stdout.contains(AGENTS_HELP),
            "`codeness {argv:?}` printed the help block; the value position was read as a help flag: {stdout:?}"
        );
        assert!(
            stderr.contains(&format!("Invalid setting source: {value}")),
            "`codeness {argv:?}` did not reject {value} as a setting source: {stderr:?}"
        );
    }
}

/// The bare word `help` is NOT a help request on these five verbs, and must keep
/// reaching the handler's own refusal. Legacy errors here
/// (`error: too many arguments for '<verb>'`, rc 1) rather than printing help, so
/// routing `help` into the byte-exact block would be a divergence in the wrong
/// direction. The refusal TEXT is this CLI's own (Rust-invented usage strings,
/// not commander's arity sentence), which is the recorded state of these
/// surfaces; what this test pins is that the word still fails, still on stderr,
/// and still prints nothing on stdout.
#[test]
fn bare_help_word_still_refuses_rather_than_printing_help() {
    let dir = tempfile::tempdir().unwrap();
    for verb in ["agents", "doctor", "install", "setup-token", "update"] {
        let out = run(dir.path(), &[verb, "help"]);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(
            out.status.code(),
            Some(1),
            "`codeness {verb} help` exited {:?}, stderr={stderr:?}",
            out.status.code()
        );
        assert!(
            stdout.is_empty(),
            "`codeness {verb} help` wrote to stdout: {stdout:?}"
        );
        assert!(
            !stderr.contains("Usage: codeness"),
            "`codeness {verb} help` printed a help block instead of refusing: {stderr:?}"
        );
    }
}

/// A global `--help` placed BEFORE the verb is legacy's top-level help
/// (`codeness-legacy --help agents` prints 8491 bytes of it, measured), never the
/// verb's own block. The interception lives in `dispatch_command`, downstream of
/// clap's global flag, so this asserts that enabling the five variants did not
/// let a subcommand block leak into the global-help path.
#[test]
fn global_help_before_the_verb_does_not_print_a_subcommand_block() {
    let dir = tempfile::tempdir().unwrap();
    for verb in ["agents", "doctor", "install", "setup-token", "update"] {
        let out = run(dir.path(), &["--help", verb]);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(
            out.status.code(),
            Some(0),
            "`codeness --help {verb}` must exit 0"
        );
        for (block_verb, block) in [
            ("agents", AGENTS_HELP),
            ("doctor", DOCTOR_HELP),
            ("install", INSTALL_HELP),
            ("setup-token", SETUP_TOKEN_HELP),
            ("update", UPDATE_HELP),
        ] {
            assert!(
                !stdout.contains(block),
                "`codeness --help {verb}` leaked the `{block_verb}` help block into the top-level help"
            );
        }
    }
}

/// The verbs' non-help behaviour is untouched: bare `agents` still lists, bare
/// `doctor` still prints its availability line, and an unknown option still
/// refuses. `disable_help_flag` widens what reaches the handler, so a verb whose
/// real action silently became a help print would pass every test above.
#[test]
fn the_five_verbs_keep_their_non_help_behaviour() {
    let dir = tempfile::tempdir().unwrap();
    let agents = run(dir.path(), &["agents"]);
    assert_eq!(
        agents.status.code(),
        Some(0),
        "bare `agents` must still run"
    );
    assert!(
        String::from_utf8_lossy(&agents.stdout).contains("agent"),
        "bare `agents` stopped reporting the roster: {:?}",
        String::from_utf8_lossy(&agents.stdout)
    );
    let doctor = run(dir.path(), &["doctor"]);
    assert_eq!(
        doctor.status.code(),
        Some(0),
        "bare `doctor` must still run"
    );
    assert!(
        !String::from_utf8_lossy(&doctor.stdout).starts_with("Usage: codeness doctor"),
        "bare `doctor` printed help instead of its availability line"
    );
    for verb in ["agents", "install", "setup-token", "update"] {
        let out = run(dir.path(), &[verb, "--definitely-not-an-option"]);
        assert_eq!(
            out.status.code(),
            Some(1),
            "`codeness {verb} --definitely-not-an-option` must still be refused"
        );
        assert!(
            String::from_utf8_lossy(&out.stdout).is_empty(),
            "`codeness {verb}` printed help on a refused option"
        );
    }
}

fn run(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env_remove("NODE_ENV")
        .args(args)
        .output()
        .expect("the codeness binary runs")
}

// The five goldens, written with explicit `\n` escapes rather than multi-line
// literals. This repo checks sources out with CRLF (`core.autocrlf = true`) and
// an untracked `.txt` golden under the same setting is not something a byte
// comparison should depend on; an escaped literal is the form the auth goldens
// already use (`tests/cli_fixture.rs:2466-2513`).
//
// Each block is legacy's captured output with `codeness-legacy` replaced by
// `codeness` and nothing else changed: same blank lines, same option-column
// padding, same wrap of the two long descriptions, same `-h, --help` row.

const AGENTS_HELP: &str = concat!(
    "Usage: codeness agents [options]\n",
    "\n",
    "List configured agents\n",
    "\n",
    "Options:\n",
    "  -h, --help                   Display help for command\n",
    "  --setting-sources <sources>  Comma-separated list of setting sources to load\n",
    "                               (user, project, local).\n",
);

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

const INSTALL_HELP: &str = concat!(
    "Usage: codeness install [options] [target]\n",
    "\n",
    "Install Claude Code native build. Use [target] to specify version (stable,\n",
    "latest, or specific version)\n",
    "\n",
    "Options:\n",
    "  --force     Force installation even if already installed\n",
    "  -h, --help  Display help for command\n",
);

const SETUP_TOKEN_HELP: &str = concat!(
    "Usage: codeness setup-token [options]\n",
    "\n",
    "Set up a long-lived authentication token (requires Claude subscription)\n",
    "\n",
    "Options:\n",
    "  -h, --help  Display help for command\n",
);

const UPDATE_HELP: &str = concat!(
    "Usage: codeness update|upgrade [options]\n",
    "\n",
    "Check for updates and install if available\n",
    "\n",
    "Options:\n",
    "  -h, --help  Display help for command\n",
);
