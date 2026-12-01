//! Lane r80 / WORKSPACE — the shared read-snapshot and encoding layer.
//!
//! ## What this pins
//!
//! Two bugs lived in `rust/tools/workspace.rs` and were compensated for, not
//! fixed, by a local helper in `rust/tools/file_tools.rs`:
//!
//! 1. `verify_unchanged` compared **raw** snapshot bytes against **normalised**
//!    content, so every CRLF file looked stale to every caller but one.
//! 2. `read_utf8` went through `fs::read_to_string`, so a UTF-16 file could never
//!    be *read* — and therefore never edited end to end, because the Read gate
//!    refused before the (already UTF-16-aware) edit path ran.
//!
//! Every case below is driven through the real `claudex` binary against a
//! loopback provider, i.e. mock provider -> permission gate ->
//! `file_tools::execute_capturing_blocks` -> `Workspace` -> bytes on disk, plus
//! the `tool_result` text the model actually sees. That is deliberate: the bugs
//! were both cross-module seams (`Read` records what `Edit`/`Write` compare
//! against), and a unit test of either side alone would have missed them.
//!
//! ## Legacy oracle, re-read from this checkout
//!
//! | case | legacy | expected |
//! |---|---|---|
//! | CRLF file read then edited | `fileRead.ts:94` normalises, `file.ts:91-95` re-expands | not stale; stays CRLF |
//! | genuine change after read | `FileEditTool.ts:452-468` content fallback | stale sentence, file untouched |
//! | line-ending-only change | same fallback compares normalised content | **not** stale |
//! | UTF-16LE **edit** | `fileRead.ts:20-49,75-98` detects `FF FE` | editable, stays UTF-16LE |
//! | UTF-16LE **read** | **not supported** — see below | divergence, deliberate |
//! | surrogate pair | `buffer.toString('utf16le')` yields one scalar | emoji survives an edit |
//! | UTF-16 round trip | `writeTextContent` re-encodes (`file.ts:84-98`) | still `FF FE`, no UTF-8 |
//! | mixed endings | `detectLineEndingsForString`, `crlfCount > lfCount` | majority wins for the whole doc |
//! | UTF-16BE | **not legacy behaviour** — see the test's own docs | read-only addition |
//!
//! ### The one divergence: legacy's *Read* is UTF-8-only
//!
//! Legacy has two decoders, and only the *Edit* one understands UTF-16:
//!
//! * `FileReadTool.call` reads through `readFileInRange`
//!   (`readFileInRange.ts:104` and `:355`), which hard-codes `{ encoding: 'utf8' }`.
//!   Measured with bun 1.4.0 against a `FF FE` fixture:
//!   `"\u{FFFD}\u{FFFD}a\u{0000}l\u{0000}p\u{0000}h\u{0000}a\u{0000}…"` — the BOM
//!   is two replacement characters and every ASCII letter is followed by a NUL.
//!   So legacy's model sees a UTF-16 file as mojibake.
//! * `FileEditTool.validateInput` reads the bytes itself and picks `utf16le` on
//!   `FF FE` (`FileEditTool.ts:207-214`), so an Edit decodes correctly — but it
//!   is only reachable after a Read, which showed the model garbage.
//!
//! This port decodes UTF-16 on the read side too, so the end-to-end flow is
//! *coherent* where legacy's is not. That is a deliberate divergence, not a
//! parity claim: reproducing legacy here would mean shipping the mojibake. The
//! bug closed is real either way — before this change the port could not read OR
//! edit such a file, so the capability existed nowhere.
//!
//! ## Isolation
//!
//! `tempfile::tempdir()` and `tempdir_in("E:\\")` both fail with
//! `Os { code: 5, PermissionDenied }` on this host (measured twice; see
//! `.loop/r80-lanes/TOOLS/REPORT.md` §4). The fixture root is therefore
//! `<manifest>/target/lane-r80-ws`, and every artifact of a test — project,
//! config dir, home dir, the CLI's own state — lives inside a per-test directory
//! below it. Nothing is written outside `target/`.

use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

/// A temp dir for one test, created under `target/` inside the checkout.
fn fixture_dir() -> tempfile::TempDir {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/lane-r80-ws");
    fs::create_dir_all(&target).expect("the fixture root under target/");
    tempfile::Builder::new()
        .prefix("ws-r80-")
        .tempdir_in(&target)
        .expect("a temp dir under target/lane-r80-ws")
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).expect("parent dir");
    fs::write(path, bytes).expect("write fixture file");
}

/// A UTF-16LE fixture with a leading BOM, exactly the bytes legacy detects as
/// `utf16le` (`fileRead.ts:33-35`).
fn utf16le(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xff, 0xfe];
    bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    bytes
}

/// A UTF-16BE fixture with a leading BOM. Legacy does not detect `FE FF`; this
/// port does (see [`a_utf16be_file_is_readable_instead_of_mojibake`]).
fn utf16be(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xfe, 0xff];
    bytes.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
    bytes
}

/// Decode UTF-16LE bytes, BOM included, the way the port must round-trip them.
fn decode_utf16le(bytes: &[u8]) -> String {
    assert_eq!(&bytes[..2], &[0xff, 0xfe], "a UTF-16LE file keeps its BOM");
    let units: Vec<u16> = bytes[2..]
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    String::from_utf16(&units).expect("valid UTF-16LE")
}

/// One planned mutation of a fixture file, applied when the provider serves
/// request `at` and *before* its reply is sent — the only way to make an edit
/// see a file that changed after the model read it.
struct ExternalWrite {
    at: usize,
    path: PathBuf,
    bytes: Vec<u8>,
}

fn tool_use(id: &str, name: &str, input: Value) -> Value {
    json!({"type":"tool_use", "id":id, "name":name, "input":input})
}

fn calls(blocks: Vec<Value>) -> Value {
    json!({"content": blocks, "stop_reason": "tool_use"})
}

fn done() -> Value {
    json!({"content":[{"type":"text", "text":"done"}], "stop_reason":"end_turn"})
}

/// Serve `replies` in order, capturing each request body, applying `external`
/// when its request index comes up.
fn provider(
    replies: Vec<Value>,
    external: Vec<ExternalWrite>,
) -> (String, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut requests: Vec<Value> = Vec::new();
        let mut external: Vec<Option<ExternalWrite>> = external.into_iter().map(Some).collect();
        for reply in replies {
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "fixture provider timed out");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("accept failed: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0u8; 8192];
            let end = loop {
                let count = socket.read(&mut buffer).expect("read the request");
                assert!(count > 0, "request ended before headers were complete");
                bytes.extend_from_slice(&buffer[..count]);
                if let Some(index) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                    break index + 4;
                }
            };
            let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap_or("0")
                .trim()
                .parse()
                .unwrap_or(0);
            while bytes.len() < end + length {
                let count = socket.read(&mut buffer).expect("read the request body");
                assert!(count > 0, "request body truncated");
                bytes.extend_from_slice(&buffer[..count]);
            }
            let index = requests.len();
            // Mutate BEFORE replying: the reply is what asks for the edit, so the
            // write lands between the Read turn and the Edit turn.
            for slot in &mut external {
                if slot.as_ref().is_some_and(|plan| plan.at == index) {
                    let plan = slot.take().unwrap();
                    fs::write(&plan.path, &plan.bytes).expect("external write");
                }
            }
            requests.push(serde_json::from_slice(&bytes[end..end + length]).expect("request JSON"));
            let body = reply.to_string();
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .expect("write reply");
        }
        requests
    });
    (url, server)
}

/// Run the real binary with the environment reduced to what it actually needs:
/// inherited `HOME`/`CLAUDE_CONFIG_DIR` would leak the operator's settings into a
/// fixture that asserts on tool behaviour.
fn cli(root: &Path, url: &str, prompt: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command.env_clear();
    for name in [
        "PATH",
        "PATHEXT",
        "SystemRoot",
        "WINDIR",
        "TEMP",
        "TMP",
        "COMSPEC",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(root)
        .env("CLAUDEX_CONFIG_DIR", root.join("config"))
        .env("CLAUDE_CONFIG_DIR", root.join("legacy"))
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("LOCALAPPDATA", root.join("home"))
        .env("APPDATA", root.join("home"))
        .env("CLAUDEX_API_KEY", "workspace-lane-r80-fixture-key")
        .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "true")
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS", "false")
        .env("API_TIMEOUT_MS", "5000")
        .args([
            "--api-format",
            "anthropic",
            "--base-url",
            url,
            "--model",
            "claude-sonnet-4-6",
            "--system-prompt",
            "Fixture system",
            "--allowed-tools",
            "Read,Edit,Write",
            "-p",
            "--max-turns",
            "20",
            "--no-session-persistence",
            "--",
            prompt,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.output().expect("the claudex binary runs")
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The `tool_result` block for `id`, scanning every captured request.
fn result<'a>(requests: &'a [Value], id: &str) -> &'a Value {
    for body in requests {
        for message in body["messages"].as_array().into_iter().flatten() {
            for block in message["content"].as_array().into_iter().flatten() {
                if block["type"] == "tool_result" && block["tool_use_id"] == id {
                    return block;
                }
            }
        }
    }
    panic!(
        "no tool_result for {id}; captured requests: {}",
        requests.len()
    )
}

fn content(requests: &[Value], id: &str) -> String {
    result(requests, id)["content"]
        .as_str()
        .unwrap_or_else(|| panic!("tool result {id} is not text: {}", result(requests, id)))
        .to_owned()
}

fn is_error(requests: &[Value], id: &str) -> bool {
    result(requests, id)["is_error"].as_bool().unwrap_or(false)
}

/// A project root with the config/home dirs the CLI insists on.
fn project(dir: &tempfile::TempDir) -> PathBuf {
    let root = dir.path().to_path_buf();
    for name in ["project", "config", "legacy", "home"] {
        fs::create_dir_all(root.join(name)).expect("fixture dir");
    }
    root.join("project")
}

const EDIT_STALE: &str =
    "File has been unexpectedly modified. Read it again before attempting to write it.";

// ─── (1) CRLF must not be falsely stale ─────────────────────────────────────

/// The core bug. `Read` records the file's raw CRLF text; the edit path decodes
/// to LF before matching (`fileRead.ts:94`). `verify_unchanged` used to compare
/// the raw snapshot against the normalised current text, so *every* CRLF file
/// was reported stale and could never be edited.
///
/// Legacy applies the edit: `FileEditTool.ts:452-468` compares
/// `originalFileContents === lastRead.content`, and both sides went through
/// `readFileSyncWithMetadata`, i.e. both were normalised.
#[test]
fn a_crlf_file_read_then_edited_is_not_falsely_stale() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(&work.join("crlf.txt"), b"first\r\nsecond\r\nthird\r\n");

    let (url, server) = provider(
        vec![
            calls(vec![tool_use(
                "r-crlf",
                "Read",
                json!({"file_path":"crlf.txt"}),
            )]),
            calls(vec![tool_use(
                "e-crlf",
                "Edit",
                json!({"file_path":"crlf.txt","old_string":"second","new_string":"SECOND"}),
            )]),
            done(),
        ],
        vec![],
    );
    let output = cli(&work, &url, "read then edit the crlf file");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "e-crlf"),
        "a CRLF file must not look stale: {}",
        content(&requests, "e-crlf")
    );
    assert_ne!(
        content(&requests, "e-crlf"),
        EDIT_STALE,
        "the pre-fix bug reported this for every CRLF file"
    );
    assert_eq!(
        fs::read(work.join("crlf.txt")).expect("read bytes"),
        b"first\r\nSECOND\r\nthird\r\n",
        "the whole document keeps CRLF (`file.ts:91-95`)"
    );
    assert!(
        content(&requests, "e-crlf").ends_with("has been updated successfully."),
        "{}",
        content(&requests, "e-crlf")
    );
    assert!(!is_error(&requests, "e-crlf"));
}

// ─── (2) a genuine modification IS still detected ───────────────────────────

/// Normalising both sides must not turn the staleness check into a no-op: a CRLF
/// file whose *content* changed between Read and Edit is exactly the silent data
/// loss the check exists to stop.
#[test]
fn a_genuine_crlf_modification_after_the_read_is_still_detected() {
    let dir = fixture_dir();
    let work = project(&dir);
    let target = work.join("moving.txt");
    write(&target, b"original\r\nbody\r\n");
    let external = target.clone();

    let (url, server) = provider(
        vec![
            calls(vec![tool_use(
                "r-moving",
                "Read",
                json!({"file_path":"moving.txt"}),
            )]),
            calls(vec![tool_use(
                "e-moving",
                "Edit",
                json!({"file_path":"moving.txt","old_string":"original","new_string":"edited"}),
            )]),
            done(),
        ],
        // Same endings, different words: normalisation cannot hide this.
        vec![ExternalWrite {
            at: 1,
            path: external,
            bytes: b"changed by someone else\r\n".to_vec(),
        }],
    );
    let output = cli(&work, &url, "edit a file that moved");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(is_error(&requests, "e-moving"));
    assert_eq!(content(&requests, "e-moving"), EDIT_STALE);
    assert_eq!(
        fs::read(work.join("moving.txt")).expect("read bytes"),
        b"changed by someone else\r\n",
        "the stale edit must not overwrite the newer content"
    );
}

/// The other side of the same coin, and the reason the comparison normalises
/// rather than hashing bytes: a change that touches ONLY line endings leaves the
/// text identical, so legacy's content fallback does not fire
/// (`FileEditTool.ts:462-466`, both sides normalised). It is not staleness.
#[test]
fn a_line_ending_only_change_is_not_staleness() {
    let dir = fixture_dir();
    let work = project(&dir);
    let target = work.join("normalising.txt");
    write(&target, b"alpha\r\nbeta\r\n");
    let external = target.clone();

    let (url, server) = provider(
        vec![
            calls(vec![tool_use(
                "r-norm",
                "Read",
                json!({"file_path":"normalising.txt"}),
            )]),
            calls(vec![tool_use(
                "e-norm",
                "Edit",
                json!({"file_path":"normalising.txt","old_string":"beta","new_string":"BETA"}),
            )]),
            done(),
        ],
        // A formatter rewrote the file LF-only; the text is unchanged.
        vec![ExternalWrite {
            at: 1,
            path: external,
            bytes: b"alpha\nbeta\n".to_vec(),
        }],
    );
    let output = cli(&work, &url, "edit a file whose endings moved");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "e-norm"),
        "a line-ending-only change must not be reported as staleness: {}",
        content(&requests, "e-norm")
    );
    // The edit was applied to the file as it now is: majority ending is LF, so
    // the document is written back LF-only.
    assert_eq!(
        fs::read(work.join("normalising.txt")).expect("read bytes"),
        b"alpha\nBETA\n"
    );
}

// ─── (3) UTF-16LE must be readable ──────────────────────────────────────────

/// `read_utf8` used `fs::read_to_string`, so this Read failed outright and the
/// file could never be edited end to end — even though the edit path already
/// decoded it. Legacy reads it: `detectEncodingForResolvedPath` returns
/// `utf16le` for `FF FE` (`fileRead.ts:33-35`) and `readFileSyncWithMetadata`
/// decodes with it (`:88`).
#[test]
fn a_utf16le_file_is_readable() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(
        &work.join("wide.txt"),
        &utf16le("alpha\r\nbeta\r\ngamma\r\n"),
    );

    let (url, server) = provider(
        vec![
            calls(vec![tool_use(
                "r-wide",
                "Read",
                json!({"file_path":"wide.txt"}),
            )]),
            done(),
        ],
        vec![],
    );
    let output = cli(&work, &url, "read the utf16 file");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "r-wide"),
        "a UTF-16LE file must be readable: {}",
        content(&requests, "r-wide")
    );
    let text = content(&requests, "r-wide");
    assert!(
        !text.contains("requires UTF-8 text"),
        "the pre-fix refusal leaked into the result: {text}"
    );
    // Legacy's Read strips a leading BOM (`readFileInRange.ts:137-139`) and the
    // r143 range-reader port reproduces that (`attachments.rs:2970`). This test
    // previously asserted the port's old deviation (BOM kept as U+FEFF for the
    // edit path's comparison input); the range reader now feeds the same
    // stripped text to both sides, and the edit cases below prove that path.
    assert!(
        text.starts_with("1\talpha"),
        "numbered view, BOM stripped as legacy does: {text:?}"
    );
    assert!(text.contains("2\tbeta"), "{text:?}");
    assert!(text.contains("3\tgamma"), "{text:?}");
}

/// `buffer.toString('utf16le')` decodes a surrogate PAIR to one scalar value, so
/// an edit elsewhere in the file must not split or drop the pair.
#[test]
fn a_utf16le_surrogate_pair_survives_an_edit() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(
        &work.join("emoji.txt"),
        &utf16le("alpha\r\nbeta 😀 gamma\r\ndelta\r\n"),
    );

    let (url, server) = provider(
        vec![
            calls(vec![tool_use(
                "r-emoji",
                "Read",
                json!({"file_path":"emoji.txt"}),
            )]),
            calls(vec![tool_use(
                "e-emoji",
                "Edit",
                // Deliberately edits a line WITHOUT the emoji: if the decoder
                // split the pair, the untouched line is what gets corrupted.
                json!({"file_path":"emoji.txt","old_string":"delta","new_string":"DELTA"}),
            )]),
            done(),
        ],
        vec![],
    );
    let output = cli(&work, &url, "edit around the emoji");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "e-emoji"),
        "{}",
        content(&requests, "e-emoji")
    );
    assert!(
        content(&requests, "r-emoji").contains("beta 😀 gamma"),
        "the read must show one scalar, not two lone surrogates: {:?}",
        content(&requests, "r-emoji")
    );

    let bytes = fs::read(work.join("emoji.txt")).expect("read bytes");
    assert_eq!(
        decode_utf16le(&bytes),
        "alpha\r\nbeta 😀 gamma\r\nDELTA\r\n",
        "the surrogate pair must survive byte-for-byte"
    );
    // The pair is the UTF-16LE encoding of U+1F600: D83D DE00.
    assert!(
        bytes
            .windows(4)
            .any(|window| window == [0x3d, 0xd8, 0x00, 0xde]),
        "expected the little-endian surrogate pair in {bytes:02x?}"
    );
}

// ─── (4) the round trip preserves the encoding ─────────────────────────────

/// Without an encoder the decoded text would land on disk as UTF-8, doubling the
/// byte count of every ASCII character: the corruption case. `writeTextContent`
/// re-encodes in the file's own encoding (`file.ts:84-98`).
#[test]
fn a_utf16le_edit_round_trip_preserves_the_encoding() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(&work.join("round.txt"), &utf16le("one\r\ntwo\r\n"));

    let (url, server) = provider(
        vec![
            calls(vec![tool_use(
                "r-round",
                "Read",
                json!({"file_path":"round.txt"}),
            )]),
            calls(vec![tool_use(
                "e-round",
                "Edit",
                json!({"file_path":"round.txt","old_string":"two","new_string":"TWO"}),
            )]),
            done(),
        ],
        vec![],
    );
    let output = cli(&work, &url, "edit the utf16 file");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "e-round"),
        "{}",
        content(&requests, "e-round")
    );
    let bytes = fs::read(work.join("round.txt")).expect("read bytes");
    assert_eq!(&bytes[..2], &[0xff, 0xfe], "still UTF-16LE");
    // Not UTF-8 either: `FF` can never begin a UTF-8 sequence, and the ASCII
    // text of the document is interleaved with NUL bytes when read as UTF-8.
    assert!(
        String::from_utf8(bytes.clone()).is_err(),
        "the file must not have been rewritten as UTF-8"
    );
    assert_eq!(decode_utf16le(&bytes), "one\r\nTWO\r\n");
    // Exact byte count: 2 BOM + 2 per code unit. A UTF-8 rewrite would be 7.
    assert_eq!(bytes.len(), 2 + "one\r\nTWO\r\n".encode_utf16().count() * 2);
}

/// A genuine change to a UTF-16 file after the read is still staleness — the
/// decoder must not turn the check off for exactly the files it unlocked.
#[test]
fn a_genuine_utf16le_modification_after_the_read_is_detected() {
    let dir = fixture_dir();
    let work = project(&dir);
    let target = work.join("wide-moving.txt");
    write(&target, &utf16le("original body\r\n"));
    let external = target.clone();

    let (url, server) = provider(
        vec![
            calls(vec![tool_use(
                "r-wide-moving",
                "Read",
                json!({"file_path":"wide-moving.txt"}),
            )]),
            calls(vec![tool_use(
                "e-wide-moving",
                "Edit",
                json!({"file_path":"wide-moving.txt","old_string":"original","new_string":"edited"}),
            )]),
            done(),
        ],
        vec![ExternalWrite {
            at: 1,
            path: external,
            bytes: utf16le("changed by someone else\r\n"),
        }],
    );
    let output = cli(&work, &url, "edit a utf16 file that moved");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(is_error(&requests, "e-wide-moving"));
    assert_eq!(content(&requests, "e-wide-moving"), EDIT_STALE);
    assert_eq!(
        decode_utf16le(&fs::read(work.join("wide-moving.txt")).expect("read bytes")),
        "changed by someone else\r\n"
    );
}

// ─── (5) mixed / newline edge cases ────────────────────────────────────────

/// `detectLineEndingsForString` (`fileRead.ts:51-66`) uses a strict majority
/// (`crlfCount > lfCount`) and `writeTextContent` then rewrites the WHOLE
/// document in that ending (`file.ts:91-95`). So a mostly-CRLF file with one LF
/// line becomes uniformly CRLF on save — including the line the edit never
/// touched.
#[test]
fn a_mostly_crlf_document_becomes_uniformly_crlf_on_save() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(&work.join("mixed-crlf.txt"), b"a\r\nb\r\nc\nd\r\n");

    let (url, server) = provider(
        vec![
            calls(vec![tool_use(
                "r-mixed-crlf",
                "Read",
                json!({"file_path":"mixed-crlf.txt"}),
            )]),
            calls(vec![tool_use(
                "e-mixed-crlf",
                "Edit",
                json!({"file_path":"mixed-crlf.txt","old_string":"b","new_string":"B"}),
            )]),
            done(),
        ],
        vec![],
    );
    let output = cli(&work, &url, "edit the mostly-crlf file");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "e-mixed-crlf"),
        "{}",
        content(&requests, "e-mixed-crlf")
    );
    assert_eq!(
        fs::read(work.join("mixed-crlf.txt")).expect("read bytes"),
        b"a\r\nB\r\nc\r\nd\r\n",
        "3 CRLF vs 1 LF: the majority wins and the LF line is re-ended too"
    );
}

/// The mirror case: one stray CRLF in a mostly-LF document must NOT flip the file
/// to CRLF, and — because the match buffer was normalised — the stray CRLF is
/// rewritten as LF, which is legacy's `writeTextContent` with `endings === 'LF'`
/// writing the already-normalised content verbatim.
#[test]
fn a_mostly_lf_document_stays_lf_on_save() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(&work.join("mixed-lf.txt"), b"a\nb\nc\r\nd\n");

    let (url, server) = provider(
        vec![
            calls(vec![tool_use(
                "r-mixed-lf",
                "Read",
                json!({"file_path":"mixed-lf.txt"}),
            )]),
            calls(vec![tool_use(
                "e-mixed-lf",
                "Edit",
                json!({"file_path":"mixed-lf.txt","old_string":"b","new_string":"B"}),
            )]),
            done(),
        ],
        vec![],
    );
    let output = cli(&work, &url, "edit the mostly-lf file");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "e-mixed-lf"),
        "{}",
        content(&requests, "e-mixed-lf")
    );
    assert_eq!(
        fs::read(work.join("mixed-lf.txt")).expect("read bytes"),
        b"a\nB\nc\nd\n",
        "3 LF vs 1 CRLF: LF wins and no CR survives"
    );
    let text = fs::read_to_string(work.join("mixed-lf.txt")).expect("utf8");
    assert!(!text.contains('\r'), "{text:?}");
}

/// A CRLF document with NO trailing newline — the `apply_line_endings` join must
/// not invent one, and the edit must still not look stale.
#[test]
fn a_crlf_document_without_a_trailing_newline_keeps_that_shape() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(&work.join("tail.txt"), b"one\r\ntwo");

    let (url, server) = provider(
        vec![
            calls(vec![tool_use(
                "r-tail",
                "Read",
                json!({"file_path":"tail.txt"}),
            )]),
            calls(vec![tool_use(
                "e-tail",
                "Edit",
                json!({"file_path":"tail.txt","old_string":"two","new_string":"TWO"}),
            )]),
            done(),
        ],
        vec![],
    );
    let output = cli(&work, &url, "edit the unterminated file");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "e-tail"),
        "{}",
        content(&requests, "e-tail")
    );
    assert_eq!(
        fs::read(work.join("tail.txt")).expect("read bytes"),
        b"one\r\nTWO",
        "no trailing newline is added"
    );
}

// ─── (6) UTF-16BE: a read-side addition, deliberately not a legacy claim ────

/// Legacy detects only `FF FE` (`fileRead.ts:33-35`); a `FE FF` file falls to
/// `buffer.toString('utf8')`, which cannot represent `FE`/`FF` and yields
/// replacement characters — the model sees mojibake and an edit writes it back.
///
/// This port recognises the big-endian BOM. `FF`/`FE` cannot begin a valid UTF-8
/// sequence, so this can only change files legacy already renders as garbage; it
/// cannot disagree with legacy about a UTF-8 file. Pinned here as an ADDITION,
/// not as parity.
#[test]
fn a_utf16be_file_is_readable_instead_of_mojibake() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(&work.join("big-endian.txt"), &utf16be("alpha\r\nbeta\r\n"));

    let (url, server) = provider(
        vec![
            calls(vec![tool_use(
                "r-be",
                "Read",
                json!({"file_path":"big-endian.txt"}),
            )]),
            done(),
        ],
        vec![],
    );
    let output = cli(&work, &url, "read the big-endian file");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "r-be"),
        "a UTF-16BE file must decode rather than fall to UTF-8: {}",
        content(&requests, "r-be")
    );
    let text = content(&requests, "r-be");
    assert!(
        !text.contains('\u{fffd}'),
        "replacement characters mean the bytes were decoded as UTF-8: {text:?}"
    );
    assert!(text.contains("alpha"), "{text:?}");
    assert!(text.contains("beta"), "{text:?}");
}

/// The write half of UTF-16BE is deliberately NOT wired: `FileEncoding` in
/// `rust/tools/file_tools.rs` (LANE-TOOLS' file) knows `Utf8` and `Utf16Le`
/// only, which is exactly what `detectEncodingForResolvedPath` returns. So a
/// big-endian file that decodes now is REFUSED on edit instead of being rewritten
/// as UTF-8. A loud refusal is the acceptable half-measure; silent re-encoding
/// would be corruption. This test exists so that "we support BE reads" cannot be
/// misread as "BE files are editable".
#[test]
fn a_utf16be_edit_is_refused_rather_than_silently_rewritten_as_utf8() {
    let dir = fixture_dir();
    let work = project(&dir);
    let original = utf16be("alpha\r\nbeta\r\n");
    write(&work.join("big-endian-edit.txt"), &original);

    let (url, server) = provider(
        vec![
            calls(vec![tool_use(
                "r-be-edit",
                "Read",
                json!({"file_path":"big-endian-edit.txt"}),
            )]),
            calls(vec![tool_use(
                "e-be-edit",
                "Edit",
                json!({"file_path":"big-endian-edit.txt","old_string":"beta","new_string":"BETA"}),
            )]),
            done(),
        ],
        vec![],
    );
    let output = cli(&work, &url, "try to edit the big-endian file");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        is_error(&requests, "e-be-edit"),
        "a UTF-16BE edit is not supported yet and must say so: {}",
        content(&requests, "e-be-edit")
    );
    assert_eq!(
        fs::read(work.join("big-endian-edit.txt")).expect("read bytes"),
        original,
        "a refused edit must leave the big-endian file byte-identical"
    );
}
