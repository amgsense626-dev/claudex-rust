//! W1: the tmux refusals under a forced colour level.
//!
//! `main()` paints a [`validation::TmuxRefusal`] at SGR level > 0
//! (`rust/main.rs:318-326`):
//!
//! ```text
//! level > 0  =>  \x1b[31mError: {text}\x1b[39m\n\x1b[31m\x1b[39m
//! level == 0 =>  Error: {text}\n
//! ```
//!
//! at `src/main.tsx:1176-1186` legacy writes the same two lines through
//! `chalk.red(...)`, so the red span is the spec and the plain text is the
//! pipe fallback. `tests/cli_parity_24h.rs` already pins the plain bytes; what
//! was never exercised at process level is the level>0 branch, because every
//! subprocess in that file has a piped stderr and therefore level 0.
//! `FORCE_COLOR` is the one detector input that beats the pipe rule
//! (`rust/tty/colour.rs:383-417`), so it is how a non-TTY test reaches the
//! coloured arm.
//!
//! ## Measured chalk shape, matched byte-for-byte
//!
//! chalk 5.6.2 at `level: 1` was measured for the same call shape
//! (`node --input-type=module -e "import { Chalk } from 'chalk'; …"`):
//!
//! ```text
//! chalk.red('Error: --tmux requires --worktree\n')
//!   => "\u{1b}[31mError: --tmux requires --worktree\u{1b}[39m\n\u{1b}[31m\u{1b}[39m"
//! ```
//!
//! chalk closes a foreground colour with `39` and splits the trailing newline
//! outside the span; this port reproduces that shape exactly.
//!
//! ## The tmux-not-installed gate
//!
//! Legacy's third tmux refusal — `tmux is not installed.` plus the install
//! hint (`src/main.tsx:1184-1186`) — sits behind `isTmuxAvailable()`, which
//! only runs on POSIX. This port is Windows-only (`rust/main.rs:1-3`), so the
//! Windows arm above refuses before any probe and that text is unreachable at
//! process level. `lifecycle::ensure_tmux_supported` (`rust/lifecycle.rs:2121`)
//! formats the same legacy block, but nothing in `rust/` calls it: the
//! Windows-only audit records it as unwired (`docs/rust-rewrite/lanes/r130/
//! winonly.md:166`, `.loop/lane4-deadcode-order-2026-11-07.md:242`), so no
//! subprocess can reach that helper either.
//!
//! What a subprocess CAN pin is the gate's independence from an installed
//! tmux: [`run_with_path`] points `PATH` at an empty temp directory (and the
//! base environment already drops `TMUX`), so no `tmux` binary is discoverable
//! even on an operator box that has one. The refusal still arrives with the
//! same byte shape, which proves the window arm is a pre-probe refusal rather
//! than a dependency on `tmux -V`. Note for whoever wires the lifecycle
//! helper: its current level>0 text is
//! `\x1b[31mError: {message}\n\x1b[0m` — newline inside the span, full reset —
//! where measured chalk 5.6.2 closes with `39` before the newline and reopens
//! an empty span after it. The tests below therefore pin the reachable
//! `main.rs` bytes; they do not bless the unwired helper's spelling.
//!
//! ## Isolation
//!
//! Every case spawns the real binary (`CARGO_BIN_EXE_codeness`) in a temp cwd
//! with `CODENESS_CONFIG_DIR`/`CLAUDE_CONFIG_DIR` inside it, stdin null and the
//! provider variables removed. The argv is a refusal, so no session, provider,
//! git write or formatter is reachable. The colour ladder's own inputs
//! (`FORCE_COLOR`, `TERM`, the CI vendor keys, `TMUX`, …) are popped as well,
//! so no assertion depends on the operator's shell.

use std::process::Command;

struct Observed {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Run one refusal in an isolated temp cwd, with the colour ladder's env pinned.
///
/// `force_color: None` leaves `FORCE_COLOR` out of the environment entirely,
/// which is the state the pipe rule keys on — `FORCE_COLOR=""` is NOT the same
/// input (`rust/tty/colour.rs:261-263` reads it as 1), so it must be removed
/// rather than blanked.
fn run(force_color: Option<&str>, args: &[&str]) -> (Observed, tempfile::TempDir) {
    run_with_path(force_color, None, args)
}

/// [`run`] with `PATH` replaced by `path` when one is supplied.
///
/// The binary is launched by its absolute `CARGO_BIN_EXE_codeness` path, so an
/// empty `PATH` still starts it; what changes is that no `tmux` (or anything
/// else) can be resolved by name. That is how the tmux-not-installed cases
/// below make "no tmux on this host" true without trusting the operator's
/// machine and without ever starting a real tmux.
fn run_with_path(
    force_color: Option<&str>,
    path: Option<&std::path::Path>,
    args: &[&str],
) -> (Observed, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(dir.path())
        .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.path().join("legacy-config"))
        // Detector inputs. `TF_BUILD`+`AGENT_NAME` would otherwise force level 1
        // on a pipe (the Azure branch runs BEFORE the `!is_tty` rule), and a
        // stray `FORCE_COLOR` in the runner's shell would defeat the plain case.
        .env_remove("FORCE_COLOR")
        .env_remove("NO_COLOR")
        .env_remove("TMUX")
        .env_remove("CLAUDE_CODE_TMUX_TRUECOLOR")
        .env_remove("COLORTERM")
        .env_remove("TERM_PROGRAM")
        .env_remove("TERM_PROGRAM_VERSION")
        .env_remove("CI")
        .env_remove("CI_NAME")
        .env_remove("TEAMCITY_VERSION")
        .env_remove("TF_BUILD")
        .env_remove("AGENT_NAME")
        // Never let a case reach a provider even if the refusal path moves.
        .env_remove("CODENESS_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("CODENESS_BASE_URL")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("NODE_ENV")
        .stdin(std::process::Stdio::null())
        .args(args);
    if let Some(path) = path {
        // Absolute bin path + an empty PATH: the process runs, but `tmux`
        // cannot be found by name. `PATHEXT` is left alone so the override
        // models a real Windows PATH rather than a half-removed environment.
        command.env("PATH", path);
    }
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

/// `FORCE_COLOR=1` on a piped stderr must take the level>0 arm of
/// `main.rs:318-326` for the bare `--tmux` refusal (legacy
/// `src/main.tsx:1176-1178`). stderr is the only stream; stdout stays empty.
#[test]
fn forced_colour_paints_the_bare_tmux_refusal() {
    let (observed, _dir) = run(Some("1"), &["--tmux"]);
    assert_eq!(observed.code, Some(1), "stderr {:?}", observed.stderr);
    assert_eq!(
        observed.stderr,
        "\u{1b}[31mError: --tmux requires --worktree\u{1b}[39m\n\u{1b}[31m\u{1b}[39m",
        "the level>0 arm must match chalk's trailing-newline split"
    );
    assert_eq!(observed.stdout, "", "the refusal is stderr-only");
}

/// The Windows refusal (`src/main.tsx:1181-1183`) is written through
/// `chalk.red` too, so `--tmux --worktree` must be painted by the same arm.
#[test]
fn forced_colour_paints_the_windows_tmux_refusal() {
    for argv in [&["--tmux", "--worktree"][..], &["--tmux", "-w"][..]] {
        let (observed, _dir) = run(Some("1"), argv);
        assert_eq!(
            observed.code,
            Some(1),
            "{argv:?}: stderr {:?}",
            observed.stderr
        );
        assert_eq!(
            observed.stderr,
            "\u{1b}[31mError: --tmux is not supported on Windows\u{1b}[39m\n\u{1b}[31m\u{1b}[39m",
            "{argv:?}"
        );
        assert_eq!(observed.stdout, "", "{argv:?}: the refusal is stderr-only");
    }
}

/// `--tmux=classic` never reaches the tmux validation: `--tmux` is a BOOLEAN
/// option (`src/main.tsx:3818`), so commander reports the whole token as
/// unknown and this port renders clap's refusal without a prefix
/// (`main.rs:338-347`). That arm prints no SGR and must stay uncoloured even
/// when the ladder is at level 3 — colouring it would invent a `chalk.red`
/// legacy never calls there.
#[test]
fn forced_colour_leaves_the_unknown_option_refusal_plain() {
    let (observed, _dir) = run(Some("1"), &["--tmux=classic"]);
    assert_eq!(observed.code, Some(1), "stderr {:?}", observed.stderr);
    assert_eq!(observed.stderr, "error: unknown option '--tmux=classic'\n");
    assert!(
        !observed.stderr.contains('\u{1b}'),
        "the parser refusal must not be painted: {:?}",
        observed.stderr
    );
    assert_eq!(observed.stdout, "", "the refusal is stderr-only");
}

/// The fallback the two painted cases above must not swallow: with
/// `FORCE_COLOR` absent and stderr piped, the detector returns 0
/// (`rust/tty/colour.rs:415-417`) and both refusals stay plain — the bytes
/// `tests/cli_parity_24h.rs` pins, re-asserted here so the pair of tests above
/// is proven to depend on `FORCE_COLOR` and not on the refusal itself.
#[test]
fn an_unforced_pipe_keeps_both_refusals_plain() {
    for (argv, expected) in [
        (&["--tmux"][..], "Error: --tmux requires --worktree\n"),
        (
            &["--tmux", "--worktree"][..],
            "Error: --tmux is not supported on Windows\n",
        ),
    ] {
        let (observed, _dir) = run(None, argv);
        assert_eq!(
            observed.code,
            Some(1),
            "{argv:?}: stderr {:?}",
            observed.stderr
        );
        assert_eq!(observed.stderr, expected, "{argv:?}");
        assert!(
            !observed.stderr.contains('\u{1b}'),
            "{argv:?}: a piped stderr at level 0 must carry no SGR: {:?}",
            observed.stderr
        );
        assert_eq!(observed.stdout, "", "{argv:?}: the refusal is stderr-only");
    }
}

/// Level>0 with no tmux discoverable: `PATH` is a fresh empty directory, so
/// the gate cannot have been satisfied by an installed `tmux`. The bytes must
/// stay the same chalk-shaped pair as the inherited-PATH case — the refusal
/// is a pre-probe Windows arm, not an `isTmuxAvailable()` result. See the
/// module docs for why the `tmux is not installed.` template itself cannot be
/// printed by this Windows-only build.
#[test]
fn forced_colour_paints_the_tmux_gate_with_no_tmux_on_path() {
    let empty_path = tempfile::tempdir().expect("empty PATH dir");
    let (observed, _dir) = run_with_path(
        Some("1"),
        Some(empty_path.path()),
        &["--tmux", "--worktree"],
    );
    assert_eq!(observed.code, Some(1), "stderr {:?}", observed.stderr);
    assert_eq!(
        observed.stderr,
        "\u{1b}[31mError: --tmux is not supported on Windows\u{1b}[39m\n\u{1b}[31m\u{1b}[39m",
        "an empty PATH must not change the level>0 arm"
    );
    assert_eq!(observed.stdout, "", "the refusal is stderr-only");
}

/// The same empty-PATH gate at level 0 (no `FORCE_COLOR`, piped stderr) is the
/// plain legacy line with no escape byte anywhere: the fallback the forced
/// case must not swallow, re-asserted with tmux provably absent.
#[test]
fn an_unforced_pipe_keeps_the_tmux_gate_plain_with_no_tmux_on_path() {
    let empty_path = tempfile::tempdir().expect("empty PATH dir");
    let (observed, _dir) = run_with_path(None, Some(empty_path.path()), &["--tmux", "--worktree"]);
    assert_eq!(observed.code, Some(1), "stderr {:?}", observed.stderr);
    assert_eq!(
        observed.stderr,
        "Error: --tmux is not supported on Windows\n"
    );
    assert!(
        !observed.stderr.contains('\u{1b}'),
        "level 0 must carry no SGR even with an empty PATH: {:?}",
        observed.stderr
    );
    assert_eq!(observed.stdout, "", "the refusal is stderr-only");
}

/// `src/main.tsx:441` writes the invalid `--settings` JSON refusal through
/// `chalk.red`; `ValidationError::red` must reproduce chalk's
/// `open text close \n open close` shape.
#[test]
fn forced_colour_paints_the_settings_json_refusal() {
    let (observed, _dir) = run(Some("1"), &["-p", "--settings", r#"{"a":}"#, "hi"]);
    assert_eq!(observed.code, Some(1), "stderr {:?}", observed.stderr);
    assert_eq!(
        observed.stderr,
        "\u{1b}[31mError: Invalid JSON provided to --settings\u{1b}[39m\n\u{1b}[31m\u{1b}[39m"
    );
    assert_eq!(observed.stdout, "", "the refusal is stderr-only");
}

/// `src/main.tsx:1352`/`:1373` colour the two exclusivity refusals.
#[test]
fn forced_colour_paints_the_system_prompt_exclusivity_refusals() {
    for (argv, message) in [
        (
            &[
                "--system-prompt",
                "a",
                "--system-prompt-file",
                "b",
                "-p",
                "hi",
            ][..],
            "Error: Cannot use both --system-prompt and --system-prompt-file. Please use only one.",
        ),
        (
            &[
                "--append-system-prompt",
                "a",
                "--append-system-prompt-file",
                "b",
                "-p",
                "hi",
            ][..],
            "Error: Cannot use both --append-system-prompt and --append-system-prompt-file. Please use only one.",
        ),
    ] {
        let (observed, _dir) = run(Some("1"), argv);
        assert_eq!(observed.code, Some(1), "{argv:?}: {:?}", observed.stderr);
        assert_eq!(
            observed.stderr,
            format!("\u{1b}[31m{message}\u{1b}[39m\n\u{1b}[31m\u{1b}[39m"),
            "{argv:?}"
        );
    }
}

/// The coloured arms must not colour anything at level 0.
#[test]
fn an_unforced_pipe_keeps_the_validation_refusals_plain() {
    for argv in [
        &["-p", "--settings", r#"{"a":}"#, "hi"][..],
        &[
            "--system-prompt",
            "a",
            "--system-prompt-file",
            "b",
            "-p",
            "hi",
        ][..],
    ] {
        let (observed, _dir) = run(None, argv);
        assert_eq!(observed.code, Some(1), "{argv:?}");
        assert!(
            !observed.stderr.contains('\u{1b}'),
            "{argv:?}: level 0 must carry no SGR: {:?}",
            observed.stderr
        );
    }
}
