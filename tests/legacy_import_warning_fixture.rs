//! `--resume` / `--continue` must tell the user what a damaged legacy import
//! dropped.
//!
//! `session_jsonl::import` quarantines malformed lines rather than aborting, so
//! the imported conversation can be shorter than the one the user asked to
//! resume. Before this fix only `--migrate-session` printed the resulting
//! `metadata.migration_warnings`; the resume path imported silently, and because
//! `import_legacy` refuses to overwrite an existing native session, the import
//! could not be re-run to find out what was lost.
//!
//! NOT A PARITY CONTRACT. Legacy TypeScript has no Rust-native session concept
//! and no import-on-resume path, so there is no `src/` behaviour being copied
//! here — this is a Rust-side data-safety disclosure. Do not re-file it as a
//! migrated behaviour. The `codeness: migration warning:` PREFIX is shared with
//! `--migrate-session` on purpose so the CLI has exactly one format for this
//! message. The warning TEXT is not shared, and cannot be: `--migrate-session`
//! runs the text-only `convert` reader while the resume path runs the
//! full-fidelity `import` reader, which disagree about what counts as damage.

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::{Value, json};

/// What the full-fidelity `import` reader says about a line it quarantines. The
/// tail of the line is the parser's own reason text, which this file does not
/// own, so the stable prefix (plus a reason substring) is what is pinned.
const IMPORT_QUARANTINE_WARNING_PREFIX: &str =
    "codeness: migration warning: legacy JSONL line 2 was quarantined and not imported:";

/// What `--migrate-session`'s text-only `convert` reader says about a `system`
/// line. The pre-existing output, byte for byte.
const MIGRATE_WARNING_LINE: &str = "codeness: migration warning: legacy JSONL line 2 system metadata was not imported as a conversation message";

/// A transcript the resume-path `import` reader damages: line 2 is not valid
/// JSON, so it is quarantined and the conversation is silently shorter.
///
/// `convert` ABORTS on this file ("not valid JSON; migration aborted"), so it
/// cannot double as the `--migrate-session` fixture.
const QUARANTINED_LEGACY: &str = concat!(
    "{\"type\":\"user\",\"sessionId\":\"4f6f8a2e-11c2-4b3a-8f01-9d2e7a5c6b10\",\"uuid\":\"u1\",\"parentUuid\":null,\"message\":{\"content\":\"keep me\"}}\n{broken}\n"
);

/// A transcript the `--migrate-session` `convert` reader reports but keeps.
///
/// Deliberately NOT used on the resume path: `import` walks the `parentUuid`
/// chain, and an unlinked `system` entry is not part of that chain, so `import`
/// produces no warning for it at all. The two readers disagree about what counts
/// as damage, which is why this file carries two fixtures.
const DAMAGED_LEGACY: &str = concat!(
    "{\"type\":\"user\",\"sessionId\":\"4f6f8a2e-11c2-4b3a-8f01-9d2e7a5c6b10\",\"uuid\":\"u1\",\"parentUuid\":null,\"message\":{\"content\":\"keep me\"}}\n",
    "{\"type\":\"system\",\"uuid\":\"sys-1\",\"sessionId\":\"4f6f8a2e-11c2-4b3a-8f01-9d2e7a5c6b10\"}\n",
);

/// A transcript with nothing to report, for the no-banner direction.
const CLEAN_LEGACY: &str = concat!(
    "{\"type\":\"user\",\"sessionId\":\"4f6f8a2e-11c2-4b3a-8f01-9d2e7a5c6b10\",\"uuid\":\"u1\",\"parentUuid\":null,\"message\":{\"content\":\"keep me\"}}\n",
);

/// One non-streaming Chat Completions reply, consumed per request.
fn reply(text: &str) -> String {
    json!({"choices": [{"message": {"content": text}, "finish_reason": "stop"}]}).to_string()
}

fn fixture(replies: Vec<String>) -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (receiver, handle) = seed(listener, replies);
    (address, receiver, handle)
}

/// Accepts exactly `replies.len()` connections, then reports the request bodies.
fn seed(
    listener: TcpListener,
    replies: Vec<String>,
) -> (mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    listener.set_nonblocking(true).unwrap();
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let deadline = std::time::Instant::now() + Duration::from_secs(12);
            let (mut socket, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("fixture accept: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end = loop {
                let count = socket.read(&mut chunk).unwrap();
                assert!(count > 0, "request ended before headers");
                data.extend_from_slice(&chunk[..count]);
                if let Some(index) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                    break index + 4;
                }
            };
            let headers = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            while data.len() < header_end + length {
                let count = socket.read(&mut chunk).unwrap();
                assert!(count > 0, "request body truncated");
                data.extend_from_slice(&chunk[..count]);
            }
            requests.push(serde_json::from_slice(&data[header_end..header_end + length]).unwrap());
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
            socket.flush().unwrap();
        }
        sender.send(requests).unwrap();
    });
    (receiver, handle)
}

/// Legacy `sanitize_path`: every non-alphanumeric character becomes `-`.
/// Reproduced because an integration test sees only the compiled binary.
fn sanitized_project_name(cwd: &Path) -> String {
    let sanitized: String = cwd
        .to_string_lossy()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect();
    debug_assert!(
        sanitized.len() <= 200,
        "fixture sanitized to {} chars; the legacy hash-suffix branch is not reproduced",
        sanitized.len()
    );
    sanitized
}

/// The two config homes a run needs.
///
/// The Rust-native store is `CODENESS_CONFIG_DIR/data/sessions` and the legacy
/// read is `CLAUDE_CONFIG_DIR`. The two MUST differ: `rust/session.rs` documents
/// that pointing one implementation at the other's home collides on the session
/// lock file.
#[derive(Clone)]
struct Homes {
    rust: PathBuf,
    legacy: PathBuf,
}

/// Lay one UUID-named transcript for `dir`, under every plausible
/// spelling of the sanitized project directory name.
///
/// The binary derives that name from its own `std::env::current_dir()`, which on
/// Windows can expand an 8.3-short temp path differently from the string
/// `tempfile` handed us. At most one spelling can match a given process, so the
/// others are inert directories rather than competing candidates: they hold the
/// identical bytes, and the read-only assertions below check all of them.
fn write_legacy_store(dir: &Path, contents: &str) -> Homes {
    let legacy = dir.join("legacy-doge");
    let mut names = vec![sanitized_project_name(dir)];
    if let Ok(expanded) = dir.canonicalize() {
        let expanded = expanded
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_owned();
        names.push(sanitized_project_name(Path::new(&expanded)));
    }
    for name in names.iter().filter(|name| !name.is_empty()) {
        let project = legacy.join("projects").join(name);
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("4f6f8a2e-11c2-4b3a-8f01-9d2e7a5c6b10.jsonl"),
            contents,
        )
        .unwrap();
    }
    Homes {
        rust: dir.join("rust-home"),
        legacy,
    }
}

/// Every UUID-named `projects/*/*.jsonl` this helper laid down, for read-only checks.
fn legacy_transcripts(homes: &Homes) -> Vec<PathBuf> {
    let projects = homes.legacy.join("projects");
    let mut found = Vec::new();
    for entry in std::fs::read_dir(&projects)
        .unwrap_or_else(|error| panic!("no {} : {error}", projects.display()))
    {
        let candidate = entry
            .unwrap()
            .path()
            .join("4f6f8a2e-11c2-4b3a-8f01-9d2e7a5c6b10.jsonl");
        if candidate.is_file() {
            found.push(candidate);
        }
    }
    found.sort();
    found
}

struct Run {
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

/// A `--resume`/`--continue` run against the mock provider.
fn resume_run(dir: &Path, homes: &Homes, url: &str, args: &[&str]) -> Run {
    let output = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", &homes.rust)
        .env("CLAUDE_CONFIG_DIR", &homes.legacy)
        .env("CODENESS_API_KEY", "fixture-key")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            "fixture",
        ])
        .args(args)
        .output()
        .unwrap();
    Run {
        status: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// `--migrate-session` is a standalone verb: `rust/validation.rs` rejects it
/// alongside `--print`, a prompt, OR any provider option, so this passes none.
fn migrate_run(dir: &Path, homes: &Homes, source: &Path) -> Run {
    let output = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", &homes.rust)
        .env("CLAUDE_CONFIG_DIR", &homes.legacy)
        .arg("--migrate-session")
        .arg(source)
        .output()
        .unwrap();
    Run {
        status: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn warning_lines(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter(|line| line.starts_with("codeness: migration warning:"))
        .collect()
}

/// Exactly one quarantine warning, and nothing else on stderr.
fn assert_one_quarantine_warning(result: &Run, context: &str) {
    let warnings = warning_lines(&result.stderr);
    assert_eq!(
        warnings.len(),
        1,
        "{context}: expected exactly one migration warning\nstderr={:?}\nstdout={:?}",
        result.stderr,
        result.stdout
    );
    let line = warnings[0];
    assert!(
        line.starts_with(IMPORT_QUARANTINE_WARNING_PREFIX),
        "{context}: expected a quarantine warning, got {line:?}"
    );
    assert!(
        line.contains("invalid JSON"),
        "{context}: the warning should say why: {line:?}"
    );
    assert!(
        !result.stderr.contains("Error:"),
        "{context}: unexpected error: {:?}",
        result.stderr
    );
}

fn saved_session(homes: &Homes, id: &str) -> Value {
    let path = homes.rust.join("data/sessions").join(format!("{id}.json"));
    serde_json::from_slice(
        &std::fs::read(&path).unwrap_or_else(|error| {
            panic!("expected native session at {}: {error}", path.display())
        }),
    )
    .unwrap()
}

/// Consume the fixture's expected request and join its thread, so a test that
/// passed still proves the run reached the provider exactly `replies.len()`
/// times rather than warning and exiting early.
fn drain_fixture(requests: mpsc::Receiver<Vec<Value>>, handle: thread::JoinHandle<()>) {
    requests.recv_timeout(Duration::from_secs(10)).unwrap();
    handle.join().unwrap();
}

/// The regression, in the direction the brief calls the bug: a damaged legacy
/// transcript resumed by id imported, quarantined, and printed nothing.
#[test]
fn resume_by_id_reports_what_the_legacy_import_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let homes = write_legacy_store(dir.path(), QUARANTINED_LEGACY);
    let (url, requests, handle) = fixture(vec![reply("resumed")]);

    let result = resume_run(
        dir.path(),
        &homes,
        &url,
        &[
            "-p",
            "--resume",
            "4f6f8a2e-11c2-4b3a-8f01-9d2e7a5c6b10",
            "hello",
        ],
    );

    assert_eq!(
        result.status,
        Some(0),
        "resume should succeed; stderr={}",
        result.stderr
    );
    assert_one_quarantine_warning(&result, "--resume <id>");
    // It really imported rather than merely warning: the native session exists
    // and holds the message that survived.
    let saved = saved_session(&homes, "4f6f8a2e-11c2-4b3a-8f01-9d2e7a5c6b10");
    assert!(
        saved["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["content"] == json!("keep me")),
        "the surviving message should have been imported; got {saved}"
    );
    assert!(
        !saved["metadata"]["migration_warnings"]
            .as_array()
            .unwrap()
            .is_empty(),
        "the import should have recorded what it lost; got {saved}"
    );
    let transcripts = legacy_transcripts(&homes);
    assert!(
        !transcripts.is_empty(),
        "the fixture laid no transcript, so the read-only check below is vacuous"
    );
    for transcript in transcripts {
        assert_eq!(
            std::fs::read_to_string(&transcript).unwrap(),
            QUARANTINED_LEGACY,
            "the legacy store is read-only: {}",
            transcript.display()
        );
    }
    drain_fixture(requests, handle);
}

/// Bare `-r` ("the newest session here") also imports the legacy store, through
/// a different branch of `SessionState::open` than `--resume <id>`.
#[test]
fn bare_resume_reports_what_the_legacy_import_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let homes = write_legacy_store(dir.path(), QUARANTINED_LEGACY);
    let (url, requests, handle) = fixture(vec![reply("resumed")]);

    // `-r` precedes `-p` so clap cannot steal "hello" as `-r`'s value
    // (`resume` is `num_args = 0..=1` with `default_missing_value = ""`).
    let result = resume_run(dir.path(), &homes, &url, &["-r", "-p", "hello"]);

    assert_eq!(
        result.status,
        Some(0),
        "bare -r should succeed; stderr={}",
        result.stderr
    );
    assert_one_quarantine_warning(&result, "bare -r");
    drain_fixture(requests, handle);
}

/// `--continue` reaches the same importer through `latest_legacy_for_cwd`, a
/// third branch with its own listability filter.
#[test]
fn continue_reports_what_the_legacy_import_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let homes = write_legacy_store(dir.path(), QUARANTINED_LEGACY);
    let (url, requests, handle) = fixture(vec![reply("resumed")]);

    let result = resume_run(dir.path(), &homes, &url, &["-p", "--continue", "hello"]);

    assert_eq!(
        result.status,
        Some(0),
        "--continue should succeed; stderr={}",
        result.stderr
    );
    assert_one_quarantine_warning(&result, "--continue");
    drain_fixture(requests, handle);
}

/// `--resume <path/to/transcript.jsonl>` is the fourth import branch, and the
/// only one that needs no legacy project-directory match.
#[test]
fn resume_by_explicit_path_reports_what_the_legacy_import_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let homes = write_legacy_store(dir.path(), CLEAN_LEGACY);
    let source = dir.path().join("explicit.jsonl");
    std::fs::write(&source, QUARANTINED_LEGACY).unwrap();
    let (url, requests, handle) = fixture(vec![reply("resumed")]);

    let result = resume_run(
        dir.path(),
        &homes,
        &url,
        &["-p", "--resume", source.to_str().unwrap(), "hello"],
    );

    assert_eq!(
        result.status,
        Some(0),
        "path resume should succeed; stderr={}",
        result.stderr
    );
    assert_one_quarantine_warning(&result, "--resume <path>");
    assert_eq!(
        std::fs::read_to_string(&source).unwrap(),
        QUARANTINED_LEGACY,
        "an explicit-path import must not consume its source"
    );
    drain_fixture(requests, handle);
}

/// The other direction: an always-printed banner would itself be a bug, so a
/// clean import must stay silent.
#[test]
fn resume_of_a_clean_legacy_import_prints_no_warning() {
    let dir = tempfile::tempdir().unwrap();
    let homes = write_legacy_store(dir.path(), CLEAN_LEGACY);
    let (url, requests, handle) = fixture(vec![reply("resumed")]);

    let result = resume_run(
        dir.path(),
        &homes,
        &url,
        &[
            "-p",
            "--resume",
            "4f6f8a2e-11c2-4b3a-8f01-9d2e7a5c6b10",
            "hello",
        ],
    );

    assert_eq!(
        result.status,
        Some(0),
        "clean resume should succeed; stderr={}",
        result.stderr
    );
    // The import happened, so the silence is about a clean transcript and not
    // about the resume path never having run.
    let saved = saved_session(&homes, "4f6f8a2e-11c2-4b3a-8f01-9d2e7a5c6b10");
    assert!(
        saved["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["content"] == json!("keep me")),
        "the clean import must still import, or the silence proves nothing; got {saved}"
    );
    assert!(
        saved["metadata"]["migration_warnings"].is_null()
            || saved["metadata"]["migration_warnings"]
                .as_array()
                .unwrap()
                .is_empty(),
        "a clean import must record no warnings; got {saved}"
    );
    assert!(
        !result.stderr.contains("migration warning"),
        "a clean import has nothing to report; stderr={:?}",
        result.stderr
    );
    assert_eq!(warning_lines(&result.stderr), Vec::<&str>::new());
    drain_fixture(requests, handle);
}

/// `migration_warnings` is persisted into the native session file (that field
/// has no `skip_serializing_if`), so reporting must key off "this run imported",
/// not off the loaded metadata — otherwise a user who resumed once would be
/// shown the same stale warning on every later resume.
#[test]
fn resuming_an_already_imported_session_does_not_repeat_the_warning() {
    let dir = tempfile::tempdir().unwrap();
    let homes = write_legacy_store(dir.path(), QUARANTINED_LEGACY);
    let (url, requests, handle) = fixture(vec![reply("first"), reply("second")]);

    let first = resume_run(
        dir.path(),
        &homes,
        &url,
        &[
            "-p",
            "--resume",
            "4f6f8a2e-11c2-4b3a-8f01-9d2e7a5c6b10",
            "hello",
        ],
    );
    assert_eq!(
        first.status,
        Some(0),
        "the import run should succeed; stderr={}",
        first.stderr
    );
    assert_one_quarantine_warning(&first, "the import itself must report");

    // The warning really is on disk, which is what makes the LOAD path a risk.
    let saved = saved_session(&homes, "4f6f8a2e-11c2-4b3a-8f01-9d2e7a5c6b10");
    assert!(
        !saved["metadata"]["migration_warnings"]
            .as_array()
            .unwrap()
            .is_empty(),
        "expected a persisted migration_warnings array; got {saved}"
    );

    let second = resume_run(
        dir.path(),
        &homes,
        &url,
        &[
            "-p",
            "--resume",
            "4f6f8a2e-11c2-4b3a-8f01-9d2e7a5c6b10",
            "again",
        ],
    );
    assert_eq!(
        second.status,
        Some(0),
        "a second resume loads the native copy; stderr={}",
        second.stderr
    );
    assert!(
        !second.stderr.contains("migration warning"),
        "a stale warning from a completed import must not repeat; stderr={:?}",
        second.stderr
    );
    assert_eq!(warning_lines(&second.stderr), Vec::<&str>::new());
    drain_fixture(requests, handle);
}

/// `--migrate-session`'s output is unchanged by routing both paths through one
/// helper: exact stdout, exact stderr, byte for byte, in the original order.
#[test]
fn migrate_session_output_is_byte_identical_to_the_pre_helper_format() {
    let dir = tempfile::tempdir().unwrap();
    let homes = write_legacy_store(dir.path(), CLEAN_LEGACY);
    let source = dir.path().join("to-migrate.jsonl");
    std::fs::write(&source, DAMAGED_LEGACY).unwrap();

    let result = migrate_run(dir.path(), &homes, &source);

    assert_eq!(
        result.status,
        Some(0),
        "migration should succeed; stderr={}",
        result.stderr
    );
    assert_eq!(
        result.stdout,
        format!(
            "Migrated legacy JSONL session {} into Rust-native session 4f6f8a2e-11c2-4b3a-8f01-9d2e7a5c6b10\n",
            source.display()
        )
    );
    assert_eq!(result.stderr, format!("{MIGRATE_WARNING_LINE}\n"));
    // The source is untouched, as it was before the helper existed.
    assert_eq!(
        std::fs::read_to_string(&source).unwrap(),
        DAMAGED_LEGACY,
        "migration must not consume its source"
    );
}
