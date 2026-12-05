//! `--handle-uri` reaches `deep_link` before full CLI init and rejects bad
//! input with the legacy `Deep link error: ` line and exit code 1
//! (`src/main.tsx:653-666`, `src/utils/deepLink/protocolHandler.ts:40-47`).
//!
//! Accepted URIs would launch the TUI through the `--prefill` seam, so this
//! fixture covers the rejection half only; the parse/build corpus is replayed
//! by the `deep_link::tests` unit tests.

use std::path::Path;
use std::process::{Command, Output};

fn run(args: &[&str], config_dir: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .args(args)
        .env("CODENESS_CONFIG_DIR", config_dir)
        .output()
        .expect("codeness binary runs")
}

#[test]
fn handle_uri_rejects_bad_uris_with_legacy_text_and_exit() {
    let dir = tempfile::tempdir().unwrap();
    let cases: &[(&[&str], &str)] = &[
        (
            &["--handle-uri", "http://open"],
            "Deep link error: Invalid deep link: expected claude-cli:// scheme, got \"http://open\"\n",
        ),
        (
            &["--handle-uri", "claude-cli://open?q=a%00b"],
            "Deep link error: Deep link query contains disallowed control characters\n",
        ),
        (
            &["--handle-uri", "claude-cli://open?cwd=relative"],
            "Deep link error: Invalid cwd in deep link: must be an absolute path, got \"relative\"\n",
        ),
        (
            &["--handle-uri", "claude-cli://open:abc"],
            "Deep link error: Invalid deep link URL: \"claude-cli://open:abc\"\n",
        ),
        (
            &["--handle-uri", "claude-cli://nope"],
            "Deep link error: Unknown deep link action: \"nope\"\n",
        ),
        // Legacy scans `process.argv` rather than argv[1], so a `-p` prompt in
        // front must not swallow the trampoline.
        (
            &["-p", "hello", "--handle-uri", "claude-cli://nope"],
            "Deep link error: Unknown deep link action: \"nope\"\n",
        ),
    ];

    for (args, expected_stderr) in cases {
        let output = run(args, dir.path());
        assert_eq!(
            output.status.code(),
            Some(1),
            "exit code for {args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.stdout.is_empty(),
            "trampoline wrote stdout for {args:?}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            *expected_stderr,
            "stderr for {args:?}"
        );
    }
}
