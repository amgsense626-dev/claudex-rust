//! Black-box proof that the shipped binary reaches `session_jsonl` from a
//! production command path — lane r125-session.
//!
//! The in-process tests pin each layer separately: `session_jsonl`'s parser and
//! writer, `SessionLocator::migrate_jsonl`, and the `/color` slash dispatch. The
//! module-level reachability probe is satisfied by any of those, but round 121's
//! remainder was phrased as "`session_jsonl::` has `main=0`", so this file
//! removes the inference: it runs `env!("CARGO_BIN_EXE_claudex")`, the real
//! executable, and asserts the observable result of the chain
//!
//!   `main.rs:752 --migrate-session` -> `migrate_session` (`main.rs:12711`)
//!   -> `SessionLocator::migrate_jsonl` (`session.rs:1993`)
//!   -> `session_jsonl::convert` (`session_jsonl.rs:3117`)
//!
//! with real JSONL fixtures. Every run gets an isolated `CLAUDEX_CONFIG_DIR`
//! and `CLAUDE_CONFIG_DIR`, stdin is null, and credential-like environment is
//! removed, so neither the operator's config nor a network path is involved.

use std::path::{Path, PathBuf};
use std::process::Command;

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    dir: tempfile::TempDir,
}

impl Run {
    fn fixture(&self) -> PathBuf {
        self.dir.path().join("legacy.jsonl")
    }

    fn sessions_dir(&self) -> PathBuf {
        self.dir.path().join("config").join("data").join("sessions")
    }

    fn native_session(&self, id: &str) -> PathBuf {
        self.sessions_dir().join(format!("{id}.json"))
    }
}

fn write_fixture(run: &Run, contents: &str) -> PathBuf {
    let fixture = run.fixture();
    std::fs::write(&fixture, contents).expect("fixture is writable");
    fixture
}

/// An isolated directory without running anything yet, so a fixture can be
/// written before the binary starts.
fn isolated() -> Run {
    Run {
        code: None,
        stdout: String::new(),
        stderr: String::new(),
        dir: tempfile::tempdir().expect("temp dir"),
    }
}

/// Run the binary with the isolated home from [`isolated`]. Only environment
/// and cwd are controlled; argv is passed through unchanged.
fn run_in(probe: Run, args: &[&Path]) -> Run {
    let output = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .current_dir(probe.dir.path())
        .env("CLAUDEX_CONFIG_DIR", probe.dir.path().join("config"))
        .env("CLAUDE_CONFIG_DIR", probe.dir.path().join("legacy-config"))
        .env_remove("CLAUDEX_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("CLAUDEX_BASE_URL")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .env_remove("CLAUDE_CODE_DISABLE_LEGACY_MODEL_REMAP")
        .stdin(std::process::Stdio::null())
        .args(args)
        .output()
        .expect("the claudex binary under test runs");
    Run {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        dir: probe.dir,
    }
}

fn migrate(probe: Run, fixture: &Path) -> Run {
    run_in(probe, &[Path::new("--migrate-session"), fixture])
}

const VALID: &str = concat!(
    "{\"type\":\"user\",\"uuid\":\"u1\",\"parentUuid\":null,\"sessionId\":\"11111111-1111-1111-1111-111111111111\",\"timestamp\":\"2026-11-11T00:00:00.000Z\",\"message\":{\"role\":\"user\",\"content\":\"hello\"}}\n",
    "{\"type\":\"assistant\",\"uuid\":\"a1\",\"parentUuid\":\"u1\",\"sessionId\":\"11111111-1111-1111-1111-111111111111\",\"timestamp\":\"2026-11-11T00:00:01.000Z\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"world\"}]}}\n",
    "{\"type\":\"custom-title\",\"sessionId\":\"11111111-1111-1111-1111-111111111111\",\"customTitle\":\"Imported title\"}\n",
);

#[test]
fn migrate_session_command_imports_a_real_jsonl_transcript() {
    let probe = isolated();
    let fixture = write_fixture(&probe, VALID);
    let result = migrate(probe, &fixture);

    assert_eq!(result.code, Some(0), "stderr={}", result.stderr);
    let expected = format!(
        "Migrated legacy JSONL session {} into Rust-native session 11111111-1111-1111-1111-111111111111",
        fixture.display()
    );
    assert!(
        result.stdout.contains(&expected),
        "stdout={}\nstderr={}",
        result.stdout,
        result.stderr
    );
    assert!(result.stderr.is_empty(), "stderr={}", result.stderr);

    let native = result.native_session("11111111-1111-1111-1111-111111111111");
    let written = std::fs::read_to_string(&native)
        .unwrap_or_else(|error| panic!("{}: {error}", native.display()));
    let session: serde_json::Value = serde_json::from_str(&written).expect("native session JSON");
    assert_eq!(
        session["metadata"]["migration_source"],
        serde_json::Value::String(fixture.display().to_string())
    );
    assert_eq!(session["name"], "Imported title");
    let messages = session["messages"].as_array().expect("messages array");
    assert_eq!(messages.len(), 2, "{session:#}");
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["content"], "hello");
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[1]["content"], "world");

    // The legacy source is read-only across the command.
    assert_eq!(std::fs::read_to_string(&fixture).unwrap(), VALID);
}

#[test]
fn migrate_session_command_refuses_a_malformed_line_and_writes_nothing() {
    let probe = isolated();
    let source = concat!(
        "{\"type\":\"user\",\"uuid\":\"u1\",\"sessionId\":\"22222222-2222-2222-2222-222222222222\",\"message\":{\"content\":\"ok\"}}\n",
        "{not json}\n",
    );
    let fixture = write_fixture(&probe, source);
    let result = migrate(probe, &fixture);

    assert_eq!(result.code, Some(1), "stdout={}", result.stdout);
    assert!(
        result
            .stderr
            .contains("line 2 is not valid JSON; migration aborted"),
        "stderr={}",
        result.stderr
    );
    assert!(
        result.stdout.is_empty(),
        "a refused migration must not claim success: {}",
        result.stdout
    );
    assert!(
        !result
            .native_session("22222222-2222-2222-2222-222222222222")
            .exists(),
        "a failed migration must not materialize a native session"
    );
}

#[test]
fn migrate_session_command_refuses_empty_and_absent_transcripts() {
    let probe = isolated();
    let empty = write_fixture(&probe, "");
    let result = migrate(probe, &empty);
    assert_eq!(result.code, Some(1), "stdout={}", result.stdout);
    assert!(
        result
            .stderr
            .contains("contains no importable user/assistant messages"),
        "stderr={}",
        result.stderr
    );
    assert!(
        std::fs::read_dir(result.sessions_dir())
            .map(|entries| entries.count())
            .unwrap_or(0)
            == 0,
        "an empty transcript must not materialize a native session"
    );

    let absent_probe = isolated();
    let absent = absent_probe.dir.path().join("absent.jsonl");
    let result = migrate(absent_probe, &absent);
    assert_eq!(result.code, Some(1), "stdout={}", result.stdout);
    assert!(
        result
            .stderr
            .contains("could not read legacy JSONL transcript"),
        "stderr={}",
        result.stderr
    );
    assert!(result.stderr.contains("absent.jsonl"), "{}", result.stderr);
    assert!(!absent.exists(), "the command must not create the source");
}
