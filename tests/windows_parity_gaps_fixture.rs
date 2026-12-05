//! PIN-PARITY — the four Windows-visible surfaces lane L7 of
//! `.loop/windows-align/PLAN.md` names: `/install`, `/ide`, `--tmux`, and
//! `plugin update --scope`.
//!
//! ## Why this file exists
//!
//! Each of the four is already reachable, and each has unit tests somewhere
//! below the CLI. What was missing is one black-box record of *what Windows
//! actually sees*: the argv a user types, the bytes on the stream, the exit
//! code, and — where the surface is deliberately gated — the refusal that the
//! gate produces. A grep of `tests/` before this file found:
//!
//! ```text
//! --tmux              tests/cli_tmux_parser_fixture.rs, tests/cli_parity_24h.rs
//!                     (three worktree spellings, not the attached `-w<name>`)
//! plugin update       tests/plugin_cli_fixture.rs (scope text for `install`,
//!                     `team` for `update`; never `--scope managed`)
//! /install            nothing black-box (only the `install --help` block)
//! /ide                nothing black-box (`rust/tty.rs` unit tests only)
//! ```
//!
//! So this file adds the missing half of each, and cites the legacy site the
//! Rust behaviour is supposed to reproduce. Every case is output-only: no
//! provider request, no browser, no editor, no install download.
//!
//! ## The four surfaces, and what each test pins
//!
//! * `install --help` / `install <version>` / `/install <version>` — legacy
//!   declares the subcommand at `src/main.tsx:4401` and the slash command at
//!   `src/commands/install.tsx:278-281`; both route into the same installer.
//!   The remote half needs a release endpoint this fork does not have, so the
//!   *gate* is the parity claim: `rust/commands.rs:8236-8242` (subcommand) and
//!   `rust/commands.rs:15879-15886` (slash). "Cannot download" is asserted as
//!   a sentence, not as a stubbed success.
//! * `/ide` — legacy `src/commands/ide/index.ts:3-9` (name, description,
//!   `argumentHint: '[open]'`) and `src/commands/ide/ide.tsx:421-470`: the
//!   whole argument vocabulary is `open`, and the no-extension answer is
//!   `No IDEs with Claude Code extension detected.` (`:439`). Rust:
//!   `rust/slash.rs:380-390` → `rust/commands.rs:12798-12834`.
//! * `--tmux` — legacy declares it BOOLEAN at `src/main.tsx:3818`; the
//!   `--worktree --tmux` fast path exits on Windows with
//!   `--tmux is not supported on Windows` (`src/utils/worktree.ts:1184-1189`),
//!   and the action body refuses a bare `--tmux` with
//!   `--tmux requires --worktree` (`src/main.tsx:1176-1178`). Rust:
//!   `rust/main.rs:6127-6134`. This file adds the attached short-flag spelling
//!   `-wtopic`, which `rust/main.rs:5997-6007` exists specifically to count.
//! * `plugin update --scope` — legacy `pluginUpdateHandler`
//!   (`src/cli/handlers/plugins.ts:845-878`) validates against
//!   `VALID_UPDATE_SCOPES` = `user, project, local, managed`
//!   (`src/services/plugins/pluginOperations.ts:74-81`), which is *wider* than
//!   install's list (`pluginOperations.ts:70-72`). The asymmetry is the
//!   Windows-visible contract: `update` accepts `managed`, `install` refuses
//!   it with its own sentence. Rust: `rust/commands.rs:1599-1639`,
//!   `:2286-2321`, grammar at `rust/plugin_grammar.rs:496-511`.
//!
//! ## Seam
//!
//! No lib target, so the tests run `CARGO_BIN_EXE_codeness`. Scratch lives under
//! the crate's own `target/` (this host denies `tempfile::tempdir()` — see
//! `tests/cli_lane_r80.rs:64-74`), with `HOME`, `USERPROFILE`,
//! `CODENESS_CONFIG_DIR` and `CLAUDE_CONFIG_DIR` pinned inside it and every
//! credential-like variable removed rather than blanked, so no case can read
//! the operator's profile or reach a provider. The coloured-refusal ladder's
//! inputs are removed too, because the refusal byte strings below are the plain
//! ones (`rust/main.rs:312-318` paints only at colour level > 0).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Observed {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-w4-l7-parity")
        .join(tag);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch under target/");
    path
}

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let root = scratch(tag);
        for path in [
            root.join("config"),
            root.join("legacy-home"),
            root.join("home"),
            root.join("project"),
        ] {
            std::fs::create_dir_all(path).expect("isolated fixture directory");
        }
        Self { root }
    }

    fn project(&self) -> PathBuf {
        self.root.join("project")
    }

    /// A bare command line: no provider flags, so `--help` and the `plugin`
    /// grammar render exactly the bytes a user's pipe would receive.
    fn cli(&self, args: &[&str]) -> Observed {
        self.command(args, false)
    }

    /// A `-p` run. Provider flags point at a closed loopback port: every case
    /// here is answered by the slash dispatcher before the model turn
    /// (`rust/main.rs:2613-2663`), so a run that ever reached the transport
    /// would fail on the port, not pass by accident.
    fn print_run(&self, prompt: &str) -> Observed {
        self.command(&["-p", prompt], true)
    }

    fn command(&self, args: &[&str], with_provider: bool) -> Observed {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
        for name in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_BASE_URL",
            "CODENESS_BASE_URL",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "OPENAI_API_KEY",
            "DOGE_API_KEY",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            // `NODE_ENV=test` changes startup behaviour in several places;
            // a live binary must not inherit the harness's value.
            "NODE_ENV",
            // The refusal bytes below are the plain ones
            // (`rust/main.rs:312-318` paints only at colour level > 0), so every
            // input `rust/tty/colour.rs` reads to force level > 0 is removed
            // rather than blanked: `FORCE_COLOR=""` is read as level 1
            // (`colour.rs:261-263`).
            "FORCE_COLOR",
            "NO_COLOR",
            "CLICOLOR",
            "CLICOLOR_FORCE",
            "CLAUDE_CODE_TMUX_TRUECOLOR",
            "COLORTERM",
            "TERM",
            "TERM_PROGRAM",
            "TERM_PROGRAM_VERSION",
            // The CI vendor keys, which force level 1 on a CI host
            // (`colour.rs:101-113`, `:406`).
            "CI",
            "CI_NAME",
            "TEAMCITY_VERSION",
            "TF_BUILD",
            "AGENT_NAME",
            // An inherited install directory would let `/install` write outside
            // the fixture; nothing here installs, but the pin must be explicit.
            "CODENESS_INSTALL_DIR",
        ] {
            command.env_remove(name);
        }
        command
            .current_dir(self.project())
            .env("CODENESS_CONFIG_DIR", self.root.join("config"))
            .env("CLAUDE_CONFIG_DIR", self.root.join("legacy-home"))
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("CODENESS_API_KEY", "fixture-key")
            .stdin(Stdio::null());
        if with_provider {
            command.args([
                "--api-format",
                "openai",
                "--base-url",
                "http://127.0.0.1:1",
                "--model",
                "fixture-model",
            ]);
        }
        let output = command
            .args(args)
            .output()
            .expect("the codeness binary under test runs");
        Observed {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }
}

/// Whitespace-flattened text: commander and clap both wrap `--help` at a width,
/// so a row is only contiguous after the line breaks are removed.
fn flatten(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `stderr` with the startup bootstrap-prefetch notes removed.
///
/// Every `-p` run warms the bootstrap cache before the print/REPL split
/// (`rust/main.rs:2515-2524`), fire-and-forget exactly like legacy's `void
/// fetchBootstrapData()` (`src/utils/telemetry/bootstrap.ts:42-109`): a failure
/// is logged and swallowed because a cache warm must never fail a run
/// (`rust/main.rs:2497-2500`). Under a pinned config home with no credentials
/// the prefetch has nothing to send, so it reports
/// `[Bootstrap] Skipped: no usable OAuth or API key`
/// (`rust/bootstrap_api.rs:297-298`) — the `logForDebugging` skip arm.
///
/// That note is about the harness, not about the command under test, so the
/// slash cases below compare the remainder. Filtering it explicitly (instead of
/// dropping the stderr assertion) keeps the property that a slash refusal must
/// not print anything else.
fn stderr_without_startup_notes(stderr: &str) -> String {
    stderr
        .lines()
        .filter(|line| !line.starts_with("[Bootstrap] "))
        .map(|line| format!("{line}\n"))
        .collect()
}

// ---------------------------------------------------------------------------
// (a) `/install` — the native-build installer, its remote gate, and the slot it
//     occupies in the advertised slash catalog
// ---------------------------------------------------------------------------

/// `codeness install --help` is legacy's commander block for
/// `program.command('install [target]')` (`src/main.tsx:4401`): the usage
/// grammar `[options] [target]`, the description naming the three accepted
/// targets, and the `--force` switch. `rust/commands.rs:5633-5641` holds those
/// bytes; the renderer is `subcommand_help_text` (`:5537`).
#[test]
fn install_help_is_the_legacy_grammar() {
    let fixture = Fixture::new("install_help");
    let out = fixture.cli(&["install", "--help"]);

    assert_eq!(out.code, Some(0), "--help is rc 0; stderr={:?}", out.stderr);
    assert_eq!(out.stderr, "", "help is stdout-only");
    let flat = flatten(&out.stdout);
    assert!(
        flat.contains("Usage: codeness install [options] [target]"),
        "the usage grammar is commander's, incl. the optional target: {flat}"
    );
    assert!(
        flat.contains(
            "Install Claude Code native build. Use [target] to specify version \
             (stable, latest, or specific version)"
        ),
        "the description is legacy's (`src/main.tsx:4401`): {flat}"
    );
    assert!(
        flat.contains("--force Force installation even if already installed"),
        "the --force row and its help text are legacy's: {flat}"
    );
}

/// A pinned version needs the release endpoint this fork does not have, so both
/// spellings of the same request must answer with the *gate*, never with a
/// silent success and never with a download attempt.
///
/// * subcommand: `rust/commands.rs:8236-8242`.
/// * slash: `rust/commands.rs:15879-15886`, reached from `rust/slash.rs:481`
///   (legacy's `install.call(...)` at `src/commands/install.tsx:286-297` forwards
///   the target the same way).
#[test]
fn install_refuses_a_pinned_version_at_the_missing_release_endpoint() {
    let fixture = Fixture::new("install_gate");

    let subcommand = fixture.cli(&["install", "1.0.34"]);
    assert_eq!(
        subcommand.code,
        Some(1),
        "a pinned version must fail, not install something else; stdout={:?}",
        subcommand.stdout
    );
    assert_eq!(
        subcommand.stdout, "",
        "the refusal is stderr-only; nothing may claim an install"
    );
    assert!(
        subcommand
            .stderr
            .contains("installing 1.0.34 is unavailable: this fork has no release endpoint"),
        "the subcommand names the gate (`rust/commands.rs:8236-8242`): {:?}",
        subcommand.stderr
    );

    let slash = fixture.print_run("/install 1.0.34");
    assert_eq!(
        slash.code,
        Some(1),
        "the slash form must fail the same way; stdout={:?}",
        slash.stdout
    );
    assert_eq!(slash.stdout, "", "the slash refusal is stderr-only too");
    assert!(
        slash
            .stderr
            .contains("/install 1.0.34 is unavailable: the Rust CLI cannot download"),
        "the slash form names the gate (`rust/commands.rs:15879-15886`): {:?}",
        slash.stderr
    );
    assert!(
        !slash
            .stderr
            .contains("Claude Code installation completed successfully"),
        "a gated request must never print the success banner: {:?}",
        slash.stderr
    );

    // The argument grammar in front of the gate is the slash usage line, not
    // the generic `unknown slash command` fallback: `--bogus` is caught by the
    // parser at `rust/commands.rs:15868-15870`.
    let unknown = fixture.print_run("/install --bogus");
    assert_eq!(unknown.code, Some(1), "stdout={:?}", unknown.stdout);
    assert!(
        unknown.stderr.contains(
            "usage: /install [latest|stable|<version>] [--force] (unknown option --bogus)"
        ),
        "the slash argument grammar is explicit: {:?}",
        unknown.stderr
    );
}

/// `/install` is advertised in the slash catalog, and that is a recorded
/// *extension*, not parity: legacy's module says so itself
/// (`src/commands/install.tsx:278` — "This is only used from cli.tsx, not as a
/// slash command") and the name is absent from the probed
/// `builtInCommandNames()` set (95, `USER_TYPE` unset). The decision is written
/// down at `rust/commands.rs:484-489` and pinned in
/// `rust/command_registry.rs:3233-3237`; this test is the black-box half.
#[test]
fn install_is_advertised_as_the_recorded_codeness_extension() {
    let fixture = Fixture::new("install_listing");
    let out = fixture.print_run("/?");

    assert_eq!(out.code, Some(0), "stderr={:?}", out.stderr);
    assert!(
        out.stdout
            .contains("  /install — Install Claude Code native build (builtin)"),
        "`/install` must be listed with legacy's description \
         (`src/commands/install.tsx:279-280`); stdout={:?}",
        out.stdout
    );
    // The control that the listing really enumerated a catalog and did not
    // print a one-line fallback: a legacy-registered neighbour is present too.
    assert!(
        out.stdout
            .contains("  /ide — Manage IDE integrations and show status"),
        "the same listing must carry the legacy `/ide` entry \
         (`src/commands/ide/index.ts:6`); stdout={:?}",
        out.stdout
    );
}

// ---------------------------------------------------------------------------
// (b) `/ide` — the whole argument vocabulary, and the two no-IDE sentences
// ---------------------------------------------------------------------------

/// With no lock files anywhere there is no integration to report. Legacy's
/// `/ide` renders a React screen (`src/commands/ide/ide.tsx:421-505`), so there
/// are no legacy bytes for a piped run to match; what this pins is the port's
/// documented text counterpart (`rust/commands.rs:12826-12834`) plus the two
/// facts that make it a real observation rather than a canned string: the scan
/// found nothing, and it says where it looked.
///
/// The scan roots are `rust/commands.rs:12531-12545`: the pinned config home's
/// `ide` directory plus `~/.codeness/ide`, `~/.claude/ide`, `~/.doge/ide`. The
/// assertion names the pinned config root, so a build that read the operator's
/// real profile instead of `CODENESS_CONFIG_DIR` would fail here.
#[test]
fn ide_reports_no_integrations_and_names_the_searched_directories() {
    let fixture = Fixture::new("ide_listing");
    let out = fixture.print_run("/ide");

    assert_eq!(out.code, Some(0), "stderr={:?}", out.stderr);
    assert_eq!(
        stderr_without_startup_notes(&out.stderr),
        "",
        "a successful listing is stdout-only; the only stderr the harness owes \
         is the bootstrap prefetch note"
    );
    assert!(
        out.stdout.starts_with("No IDE integrations detected."),
        "the empty scan answers with the `rust/commands.rs:12826-12834` text: {:?}",
        out.stdout
    );
    assert!(
        out.stdout.contains("Searched:"),
        "the answer must say where it looked: {:?}",
        out.stdout
    );
    let pinned = fixture.root.join("config").join("ide");
    assert!(
        out.stdout.contains(&pinned.display().to_string()),
        "the pinned CODENESS_CONFIG_DIR/ide must be one of the roots \
         (`rust/commands.rs:12533-12535`); want {}, got {:?}",
        pinned.display(),
        out.stdout
    );
}

/// `/ide open` is the only argument legacy recognises (`src/commands/ide/ide.tsx:431`
/// compares `args?.trim() === 'open'`), and with no reachable IDE it answers
/// `No IDEs with Claude Code extension detected.` (`:439`). Rust keeps that
/// sentence (`rust/commands.rs:12676-12678`); this pins it as the whole stdout.
#[test]
fn ide_open_answers_legacys_no_extension_sentence() {
    let fixture = Fixture::new("ide_open");
    let out = fixture.print_run("/ide open");

    assert_eq!(out.code, Some(0), "stderr={:?}", out.stderr);
    assert_eq!(
        out.stdout, "No IDEs with Claude Code extension detected.\n",
        "`/ide open` with no lockfile must be exactly legacy's sentence"
    );
    assert_eq!(
        stderr_without_startup_notes(&out.stderr),
        "",
        "the sentence is the whole answer: no refusal, no editor launch, no \
         bootstrap note of its own"
    );
}

/// `--open` is not a legacy spelling. Legacy's handler never parses an option
/// tableau for `/ide`; it compares the whole trimmed argument against the
/// literal `'open'` (`src/commands/ide/ide.tsx:431`), so `--open` would fall
/// through to the list screen with the argument dropped. The port refuses it
/// instead of silently dropping input, and the usage line is the record of that
/// choice (`rust/commands.rs:12820`, with the probe note at `:12788-12797`).
#[test]
fn ide_refuses_an_argument_outside_the_open_vocabulary() {
    let fixture = Fixture::new("ide_usage");
    let out = fixture.print_run("/ide --open");

    assert_eq!(out.code, Some(1), "stdout={:?}", out.stdout);
    assert_eq!(out.stdout, "", "the refusal is stderr-only");
    // Exact, not `contains`: the slash refusal is one `codeness:` line
    // (`rust/main.rs:372-377`) and nothing else.
    assert_eq!(
        stderr_without_startup_notes(&out.stderr),
        "codeness: usage: /ide [open] (unknown option --open)\n",
        "the refusal names the accepted vocabulary (`rust/commands.rs:12820`)"
    );
}

// ---------------------------------------------------------------------------
// (c) `--tmux` — the Windows gate, including the attached short worktree form,
//     and the help advertisement it must keep
// ---------------------------------------------------------------------------

/// On Windows the `--worktree --tmux` fast path exits before it runs git or
/// looks for a tmux binary (`src/utils/worktree.ts:1184-1189`, reached from
/// `src/entrypoints/cli.tsx:249-274`), and the action body carries the same line
/// (`src/main.tsx:1181-1183`). Both are `Error: …` on stderr with rc 1 and
/// nothing on stdout.
///
/// The `-wtopic` case is the one this file adds: attached short-flag values are
/// not one of legacy's three literals, but commander parses `-wtopic` as
/// `worktree: 'topic'`, so the fast path does open and the Windows sentence is
/// the answer. `rust/main.rs:5997-6007` (`has_worktree_flag`) exists for exactly
/// this shape; with it removed the run answers `--tmux requires --worktree`,
/// which legacy never prints for `-wtopic`.
#[test]
fn tmux_refuses_on_windows_for_every_worktree_spelling() {
    let fixture = Fixture::new("tmux_gate");

    for argv in [
        // The attached short form (`has_worktree_flag`'s `-w<name>` arm).
        ["-wtopic", "--tmux"],
        ["--tmux", "-wtopic"],
        // The three shapes `tests/cli_parity_24h.rs` already pins, repeated
        // here so this file is a complete record of the surface on its own.
        ["--tmux", "--worktree"],
        ["--tmux", "-w"],
        ["--tmux", "--worktree=topic"],
    ] {
        let out = fixture.cli(&argv);
        assert_eq!(out.code, Some(1), "{argv:?}: stderr={:?}", out.stderr);
        assert_eq!(out.stdout, "", "{argv:?}: the refusal is stderr-only");
        assert_eq!(
            out.stderr, "Error: --tmux is not supported on Windows\n",
            "{argv:?}: the Windows gate's sentence, verbatim \
             (`src/utils/worktree.ts:1188`, `rust/main.rs:6128-6133`)"
        );
    }

    // The control: a bare `--tmux` never reaches the Windows gate, because the
    // fast path also requires a worktree flag (`src/entrypoints/cli.tsx:249`).
    // Without this case the test would pass for a build that answered every
    // `--tmux` argv with the Windows sentence.
    let bare = fixture.cli(&["--tmux"]);
    assert_eq!(bare.code, Some(1), "stderr={:?}", bare.stderr);
    assert_eq!(bare.stdout, "");
    assert_eq!(
        bare.stderr, "Error: --tmux requires --worktree\n",
        "the missing-worktree refusal is `src/main.tsx:1176-1178`"
    );
}

/// `--tmux` is advertised on the top-level page with legacy's own row
/// (`src/main.tsx:3818`, captured at `tests/golden/fast100/legacy_help.txt:53`).
/// The row is the user-visible half of the gate: a flag that refuses on Windows
/// still has to be documented where legacy documents it, including the
/// `--tmux=classic` hint that commander's boolean arm never accepts.
#[test]
fn tmux_is_advertised_on_the_top_level_help_page() {
    let fixture = Fixture::new("tmux_help");
    let out = fixture.cli(&["--help"]);

    assert_eq!(out.code, Some(0), "stderr={:?}", out.stderr);
    let flat = flatten(&out.stdout);
    assert!(
        flat.contains(
            "--tmux Create a tmux session for the worktree (requires --worktree). \
             Uses iTerm2 native panes when available; use --tmux=classic for \
             traditional tmux."
        ),
        "the page must carry legacy's `--tmux` row verbatim: {flat}"
    );
    assert!(
        flat.contains("-w, --worktree [name]"),
        "the row it depends on is advertised next to it: {flat}"
    );
}

// ---------------------------------------------------------------------------
// (d) `plugin update --scope` — four accepted scopes, and the install/update
//     asymmetry that makes `managed` update-only
// ---------------------------------------------------------------------------

/// `plugin update --help` advertises the update scope list, which is wider than
/// install's: `VALID_UPDATE_SCOPES` adds `managed`
/// (`src/services/plugins/pluginOperations.ts:74-81`) and legacy interpolates it
/// into the flag help at `src/main.tsx:4256-4257`. The Rust table is
/// `rust/plugin_grammar.rs:496-511`.
///
/// The claims are the scope LIST and the `managed` asymmetry, not the exact
/// punctuation of commander's `(default: …)` tail: that tail is rendered from
/// the declaration and is already pinned byte-for-byte by
/// `tests/cli_plugin_fixture.rs` against `tests/golden/plugin_verb_oracle.jsonl`.
#[test]
fn plugin_update_help_advertises_the_four_update_scopes() {
    let fixture = Fixture::new("update_help");
    let out = fixture.cli(&["plugin", "update", "--help"]);

    assert_eq!(out.code, Some(0), "stderr={:?}", out.stderr);
    assert_eq!(out.stderr, "", "help is stdout-only");
    let flat = flatten(&out.stdout);
    assert!(
        flat.contains("Usage: codeness plugin update [options] <plugin>"),
        "the verb's usage grammar (the program token is this CLI's): {flat}"
    );
    assert!(
        flat.contains("-s, --scope <scope>"),
        "the short and long spellings are both legacy's: {flat}"
    );
    assert!(
        flat.contains("Installation scope: user, project, local, managed"),
        "the help text is `VALID_UPDATE_SCOPES.join(', ')`, which includes \
         `managed` (`pluginOperations.ts:74-81`): {flat}"
    );

    // The asymmetry that makes `managed` update-only: install's row names its
    // three scopes with the source literal's `or` and never `managed`
    // (`src/main.tsx:4215`, `pluginOperations.ts:70-72`).
    let install = fixture.cli(&["plugin", "install", "--help"]);
    assert_eq!(install.code, Some(0), "stderr={:?}", install.stderr);
    let install_flat = flatten(&install.stdout);
    assert!(
        install_flat.contains("Usage: codeness plugin install|i [options] <plugin>"),
        "install's usage carries commander's `name|alias` spelling \
         (`src/main.tsx:4215`, `rust/plugin_grammar.rs:288-293`): {install_flat}"
    );
    assert!(
        install_flat.contains("Installation scope: user, project, or local"),
        "install's help is legacy's three-scope literal: {install_flat}"
    );
    assert!(
        !install_flat.contains("managed"),
        "install must not advertise the scope it refuses: {install_flat}"
    );
}

/// The asymmetry is the contract: `update` validates against the four-scope list
/// and `install` against the three-scope one, each with its own sentence.
///
/// * update accepts `managed`, so the run gets past validation into
///   `pluginUpdateHandler`'s body (`src/cli/handlers/plugins.ts:860-877`,
///   `rust/commands.rs:2298-2304`) and fails only because the fixture has no
///   such plugin. Both the preamble naming the scope and the wrapped failure
///   are observable, and neither needs a network.
/// * install refuses `managed` outright — "excludes 'managed' which can only be
///   installed from managed-settings.json" (`pluginOperations.ts:70-72`) — with
///   the unquoted, period-terminated sentence (`plugins.ts:677-685`,
///   `rust/commands.rs:1599-1608`).
#[test]
fn plugin_update_accepts_managed_while_install_refuses_it() {
    let fixture = Fixture::new("scope_asymmetry");

    let update = fixture.cli(&["plugin", "update", "demo@tools", "--scope", "managed"]);
    assert_eq!(update.code, Some(1), "stdout={:?}", update.stdout);
    assert_eq!(
        update.stdout, "Checking for updates for plugin \"demo@tools\" at managed scope\u{2026}\n",
        "`managed` passed validation, so the wrapper's preamble names it \
         (`rust/commands.rs:2307-2310`)"
    );
    // `demo@tools` is fully qualified, so the body skips marketplace
    // resolution and fails at the one lookup the fixture cannot satisfy: no
    // `known_marketplaces.json` entry named `tools`. The wrapped shape (not a
    // `Invalid scope` sentence) is what proves the scope was accepted.
    assert_eq!(
        update.stderr,
        "\u{2718} Failed to update plugin \"demo@tools\": Plugin \"demo\" not found\n",
        "the wrapped failure, not a scope error (`plugins.ts:845-878`)"
    );
    assert!(
        !update.stderr.contains("Invalid scope"),
        "`managed` is a valid update scope; a scope refusal here is the bug"
    );

    let install = fixture.cli(&["plugin", "install", "demo", "--scope", "managed"]);
    assert_eq!(install.code, Some(1), "stdout={:?}", install.stdout);
    assert_eq!(
        install.stdout, "",
        "install validates the scope before its prelude prints anything"
    );
    assert_eq!(
        install.stderr, "Invalid scope: managed. Must be one of: user, project, local.\n",
        "install's own sentence, raw through `cliError` (`plugins.ts:677-685`)"
    );
}

/// The update scope gate's two failure shapes, both raw `cliError` text with no
/// `✘ Failed to …` wrapper (legacy calls `cliError` directly at
/// `plugins.ts:860-875`, unlike the operation failures):
///
/// * an unknown value → `Invalid scope "<v>". Valid scopes: user, project,
///   local, managed` (`rust/commands.rs:1629-1639`);
/// * a missing value → the commander grammar's arity sentence, produced before
///   any action body runs (`rust/plugin_grammar.rs:926-975`, captured for
///   install in `tests/golden/plugin_verb_oracle.jsonl`).
#[test]
fn plugin_update_rejects_an_unknown_scope_and_a_missing_value() {
    let fixture = Fixture::new("update_scope_gate");

    let unknown = fixture.cli(&["plugin", "update", "demo", "--scope", "team"]);
    assert_eq!(unknown.code, Some(1), "stdout={:?}", unknown.stdout);
    assert_eq!(unknown.stdout, "");
    assert_eq!(
        unknown.stderr, "Invalid scope \"team\". Valid scopes: user, project, local, managed\n",
        "the four-scope list, quoted value, no trailing period"
    );

    let missing = fixture.cli(&["plugin", "update", "demo", "--scope"]);
    assert_eq!(missing.code, Some(1), "stdout={:?}", missing.stdout);
    assert_eq!(missing.stdout, "");
    assert_eq!(
        missing.stderr, "error: option '-s, --scope <scope>' argument missing\n",
        "the grammar's arity sentence, not an action-body bail"
    );
}
