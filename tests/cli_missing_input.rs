//! `-p` with no input: the early missing-input gate must not misfire, and must
//! not double-print.
//!
//! Lane r100-missinginput. Legacy refuses a headless run with no input at
//! `src/cli/print.ts:779-785` (`Error: Input must be provided either through
//! stdin or as a prompt argument when using --print`), BEFORE provider
//! resolution. This port reaches its credential gate first, so `main.rs` gets a
//! small hunk that runs the argv+stdin gate (`print_io::missing_input_gate`,
//! paired with `print_io::read_print_stdin`) once it has the stdin outcome and
//! returns that refusal before settings/credentials load.
//!
//! ## Why this file asserts the STAND-DOWN side, not the sentence
//!
//! The sentence itself is pinned byte-for-byte by the unit test
//! `print_io::tests::early_missing_input_gate_refuses_bare_print_with_legacy_bytes`.
//! Legacy cannot emit it on this host (its `-p` startup hangs — see
//! `.loop/r100-missinginput/LANE-NOTE.md`), so the oracle is the source string,
//! not a captured stream; a black-box run of the sentence would therefore be
//! asserting against a spec, and it can only go green once the `main.rs` hunk
//! (owned by the orchestrator, not this lane) lands. What this fixture CAN pin
//! today, and must keep holding after the hunk, is the other half of the
//! contract: every invocation that DOES supply input must reach its normal
//! path and never see the missing-input sentence. That is exactly the
//! double-print guard.
//!
//! ## Oracle / containment
//!
//! Every run pins an isolated `CODENESS_CONFIG_DIR`, empties credentials, and
//! points the provider at the DEAD loopback port `http://127.0.0.1:9` so no
//! request leaves the host.

use std::process::Command;

/// The legacy sentence (`src/cli/print.ts:781`), verbatim including the newline.
const MISSING_INPUT: &str = "Error: Input must be provided either through stdin or as a prompt argument when using --print\n";

struct Run {
    code: Option<i32>,
    out: String,
    err: String,
}

/// Run the port binary with an isolated config home and a dead provider.
fn rust_with_stdin(args: &[&str], stdin: Option<&[u8]>) -> Run {
    use std::io::Write;
    use std::process::Stdio;

    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    // The two host env vars that change output shape (recorded distortion).
    command
        .current_dir(dir.path())
        .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.path().join("legacy-absent"))
        .env("CODENESS_BASE_URL", "http://127.0.0.1:9")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env_remove("CODENESS_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .env_remove("NODE_ENV")
        .args(args);

    match stdin {
        Some(bytes) => {
            command.stdin(Stdio::piped());
            let mut child = command
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("codeness spawns");
            child
                .stdin
                .take()
                .unwrap()
                .write_all(bytes)
                .expect("write stdin");
            let output = child.wait_with_output().expect("codeness runs");
            Run {
                code: output.status.code(),
                out: String::from_utf8_lossy(&output.stdout).into_owned(),
                err: String::from_utf8_lossy(&output.stderr).into_owned(),
            }
        }
        None => {
            command.stdin(Stdio::null());
            let output = command.output().expect("codeness runs");
            Run {
                code: output.status.code(),
                out: String::from_utf8_lossy(&output.stdout).into_owned(),
                err: String::from_utf8_lossy(&output.stderr).into_owned(),
            }
        }
    }
}

/// A prompt ARGUMENT supplies the input, so the gate must stand down and the
/// run must reach the normal (here: credential-less) path — never the
/// missing-input sentence.
#[test]
fn prompt_argument_never_sees_the_missing_input_sentence() {
    let run = rust_with_stdin(&["-p", "hi"], None);
    assert_eq!(run.code, Some(1));
    assert!(run.out.is_empty(), "stdout must stay empty");
    assert!(
        !run.err.contains(MISSING_INPUT.trim_end()),
        "a run with a prompt argument must not be refused for missing input: {:?}",
        run.err
    );
    // It reaches the credential hint instead — the path the hunk must NOT
    // pre-empt when input is present.
    assert!(
        run.err.contains("CODENESS_API_KEY"),
        "expected the credential hint, got {:?}",
        run.err
    );
}

/// Text piped on stdin supplies the input. In this port stdin is folded in only
/// at `read_prompt` (after the credential gate), but the gate runs earlier and
/// only refuses when there is NO argv prompt — so a stdout-bound `-p` piped
/// with text must still not print the missing-input sentence. (Legacy would use
/// the piped text; this run is credential-less, so both stop at the credential
/// hint, and neither emits the missing-input sentence.)
#[test]
fn piped_text_prompt_never_sees_the_missing_input_sentence() {
    let run = rust_with_stdin(&["-p"], Some(b"hello from the pipe\n"));
    assert_eq!(run.code, Some(1));
    assert!(run.out.is_empty(), "stdout must stay empty");
    assert!(
        !run.err.contains(MISSING_INPUT.trim_end()),
        "a run with piped input must not be refused for missing input: {:?}",
        run.err
    );
}

/// `--resume` with a valid session id supplies the input
/// (`hasValidResumeSessionId`, `src/cli/print.ts:774-778`), so the gate stands
/// down even with no argv prompt.
#[test]
fn valid_resume_never_sees_the_missing_input_sentence() {
    let run = rust_with_stdin(
        &["-p", "--resume", "01234567-89ab-cdef-0123-456789abcdef"],
        None,
    );
    assert_eq!(run.code, Some(1));
    assert!(
        !run.err.contains(MISSING_INPUT.trim_end()),
        "a valid --resume must not be refused for missing input: {:?}",
        run.err
    );
}

/// Interactive / one-shot mode (no `-p`) never reaches the gate. Asserted only
/// for the stream contract (the gate is print-scoped, pinned by unit test), so
/// this stays independent of whatever the TUI does with a non-TTY stdin.
#[test]
fn non_print_mode_never_emits_a_missing_input_refusal() {
    let run = rust_with_stdin(&["--version"], None);
    assert_eq!(run.code, Some(0));
    assert!(
        !run.err.contains(MISSING_INPUT.trim_end()),
        "a non-print run must not be refused for missing input: {:?}",
        run.err
    );
}

/// The bare `-p` contract this lane's hunk exists to change: today it exits 1 on
/// stderr; once the `main.rs` hunk lands, that stderr becomes [`MISSING_INPUT`].
/// Pinning rc + stream here keeps the shape stable across that change.
#[test]
fn bare_print_without_input_exits_one_on_stderr() {
    let run = rust_with_stdin(&["-p"], None);
    assert_eq!(run.code, Some(1));
    assert!(run.out.is_empty(), "stdout must stay empty");
    assert!(
        !run.err.is_empty(),
        "a bare -p must report its refusal on stderr"
    );
}
