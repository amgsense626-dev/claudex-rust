//! Lane r80 / TOOLS — Read/Write/Edit edit-semantics parity, driven through the
//! real `codeness` binary against a loopback provider.
//!
//! ## Why black-box
//!
//! The legacy oracle (`src/tools/FileEditTool/{FileEditTool,utils}.ts`) decides
//! these cases in `validateInput` and then writes through
//! `writeTextContent`; the port could agree with it in a unit-tested helper and
//! still disagree at the seam where the dispatcher, the read-snapshot store and
//! the filesystem meet. Every assertion below therefore goes through
//! `LocalTools::execute_with_cancel`, i.e. the same path a model's `tool_use`
//! takes: mock provider -> permission gate -> `file_tools::execute_capturing_blocks`
//! -> bytes on disk, plus the `tool_result` text the model actually sees.
//!
//! ## What each case pins, with the legacy source line
//!
//! | case | legacy | expected |
//! |---|---|---|
//! | unique match | `FileEditTool.ts:313-361` | applies, success sentence |
//! | no match | `FileEditTool.ts:316-327` | `String to replace not found in file.\nString: <needle>` |
//! | multiple, no `replace_all` | `FileEditTool.ts:329-343` | `Found N matches — but replace_all is false` |
//! | multiple, `replace_all` | `utils.ts:212-216` | all replaced, "All occurrences" sentence |
//! | empty `old_string`, non-empty file | `FileEditTool.ts:249-258` | `Cannot create new file - file already exists.` |
//! | empty `old_string`, new file | `FileEditTool.ts:224-228` | creates the file |
//! | `old_string == new_string` | `FileEditTool.ts:148-156` | `No changes to make: …` |
//! | CRLF file, LF `old_string` | `fileRead.ts:94`, `file.ts:91-95` | matches, stays CRLF |
//! | whole-line delete, no trailing NL | `utils.ts:218-227` | line's newline removed too |
//! | stale read | `FileEditTool.ts:290-311` | `File has been unexpectedly modified. …` |
//! | `.ipynb` | `FileEditTool.ts:266-273` | refuses, names NotebookEdit |
//!
//! ## Isolation
//!
//! Every path is inside a temp dir created next to the manifest (see
//! [`fixture_dir`] for why not `%TEMP%`), the child process is `env_clear`ed down
//! to the Windows runtime essentials plus explicit `CODENESS_CONFIG_DIR` /
//! `HOME` / `USERPROFILE` overrides, and no assertion reads or writes anything in
//! this repository.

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
///
/// Two environment facts, both measured on this host, decide this shape:
///
/// * `tempfile::tempdir()` (i.e. `%TEMP%`) fails with `Os { code: 5,
///   kind: PermissionDenied }` for *every* test in this workspace, including
///   `tools::workspace`'s suites, which this lane did not touch. It is an
///   environment property, not something introduced here.
/// * `tempfile::Builder::tempdir_in("E:\\")` fails the same way, while
///   `tempdir_in(<workspace>/target)` succeeds — the confined child process may
///   write inside the checkout but not outside it.
///
/// So the fixture root is `<manifest>/target/lane-r80-tmp` and every artifact of
/// a test (project files, config dir, home dir, the CLI's own state) lives inside
/// the per-test directory below it. Nothing is written into `src/`, `rust/`, or
/// anywhere else in the repository, and each test gets its own directory that is
/// removed when the guard drops.
fn fixture_dir() -> tempfile::TempDir {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/lane-r80-tmp");
    fs::create_dir_all(&target).expect("the fixture root under target/");
    tempfile::Builder::new()
        .prefix("tools-r80-")
        .tempdir_in(&target)
        .expect("a temp dir under target/lane-r80-tmp")
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).expect("parent dir");
    fs::write(path, bytes).expect("write fixture file");
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).expect("read fixture file")
}

/// One planned mutation of a fixture file, applied when the provider serves
/// request `at` and *before* its reply is sent — which is the only way to make an
/// edit see a file that changed after the model read it.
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

/// Serve `replies` in order, capturing each request body, applying
/// `external` when its request index comes up.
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

/// Run the real binary with the environment reduced to what the process actually
/// needs. Inherited `HOME`/`CLAUDE_CONFIG_DIR` would let the operator's own
/// settings and instructions leak into a fixture that asserts on tool behaviour.
fn cli(root: &Path, url: &str, prompt: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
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
        .env("CODENESS_CONFIG_DIR", root.join("config"))
        .env("CLAUDE_CONFIG_DIR", root.join("legacy"))
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("LOCALAPPDATA", root.join("home"))
        .env("APPDATA", root.join("home"))
        .env("CODENESS_API_KEY", "tools-lane-r80-fixture-key")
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
    command.output().expect("the codeness binary runs")
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The `tool_result` block for `id`, scanning every captured request.
///
/// A tool result reaches the provider on the request *after* the one that asked
/// for it, so the block's position is a function of how many tool_use blocks were
/// scheduled together — indexing by hand is what made this file's first run
/// search a request that could not contain it yet.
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

// ─── successful edits: unique match, replace_all, creation ──────────────────

#[test]
fn unique_and_replace_all_edits_apply_and_speak_legacys_two_success_sentences() {
    let dir = fixture_dir();
    let root = dir.path();
    let work = project(&dir);
    write(&work.join("unique.txt"), b"alpha beta gamma");
    write(&work.join("multi.txt"), b"x\ny\nx\n");

    let (url, server) = provider(
        vec![
            calls(vec![
                tool_use("r-unique", "Read", json!({"file_path":"unique.txt"})),
                tool_use("r-multi", "Read", json!({"file_path":"multi.txt"})),
            ]),
            calls(vec![
                tool_use(
                    "e-unique",
                    "Edit",
                    json!({"file_path":"unique.txt","old_string":"beta","new_string":"BETA"}),
                ),
                tool_use(
                    "e-all",
                    "Edit",
                    json!({"file_path":"multi.txt","old_string":"x","new_string":"X","replace_all":true}),
                ),
            ]),
            done(),
        ],
        vec![],
    );
    let output = cli(&work, &url, "edit two files");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "e-unique"),
        "{}",
        content(&requests, "e-unique")
    );
    // `FileEditTool.ts:589-592` — the non-replace_all mapper, verbatim.
    assert_eq!(
        content(&requests, "e-unique"),
        "The file unique.txt has been updated successfully."
    );
    assert_eq!(read(&work.join("unique.txt")), "alpha BETA gamma");

    assert!(
        !is_error(&requests, "e-all"),
        "{}",
        content(&requests, "e-all")
    );
    // `FileEditTool.ts:581-586` — a *different* sentence when every occurrence
    // was replaced; the old port returned "File updated" for both.
    assert_eq!(
        content(&requests, "e-all"),
        "The file multi.txt has been updated. All occurrences were successfully replaced."
    );
    assert_eq!(read(&work.join("multi.txt")), "X\ny\nX\n");
}

#[test]
fn an_empty_old_string_creates_a_missing_file_and_is_refused_on_an_existing_one() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(&work.join("existing.txt"), b"already here");

    let (url, server) = provider(
        vec![
            calls(vec![tool_use(
                "r-existing",
                "Read",
                json!({"file_path":"existing.txt"}),
            )]),
            calls(vec![
                // `FileEditTool.ts:224-228`: a missing file plus an empty
                // old_string is the creation form.
                tool_use(
                    "e-create",
                    "Edit",
                    json!({"file_path":"brand-new.txt","old_string":"","new_string":"hello\n"}),
                ),
                // `FileEditTool.ts:249-258`: the same shape against a file with
                // content is a refusal, not an overwrite.
                tool_use(
                    "e-refuse",
                    "Edit",
                    json!({"file_path":"existing.txt","old_string":"","new_string":"clobbered"}),
                ),
            ]),
            done(),
        ],
        vec![],
    );
    let output = cli(&work, &url, "create one file");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "e-create"),
        "{}",
        content(&requests, "e-create")
    );
    assert_eq!(read(&work.join("brand-new.txt")), "hello\n");

    assert!(is_error(&requests, "e-refuse"));
    assert_eq!(
        content(&requests, "e-refuse"),
        "Cannot create new file - file already exists."
    );
    assert_eq!(
        read(&work.join("existing.txt")),
        "already here",
        "a refused creation must not touch the file"
    );
}

// ─── refusals: no match, multiple matches, no-op, notebook ──────────────────

#[test]
fn missing_and_ambiguous_matches_are_refused_with_legacys_wording_and_leave_the_file_alone() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(&work.join("ambiguous.txt"), b"x\nx\n");
    write(&work.join("plain.txt"), b"one two three");
    write(&work.join("book.ipynb"), b"{\"cells\":[]}");

    let (url, server) = provider(
        vec![
            calls(vec![
                tool_use("r-amb", "Read", json!({"file_path":"ambiguous.txt"})),
                tool_use("r-plain", "Read", json!({"file_path":"plain.txt"})),
                tool_use("r-book", "Read", json!({"file_path":"book.ipynb"})),
            ]),
            calls(vec![
                tool_use(
                    "e-missing",
                    "Edit",
                    json!({"file_path":"plain.txt","old_string":"not-present","new_string":"x"}),
                ),
                tool_use(
                    "e-ambiguous",
                    "Edit",
                    json!({"file_path":"ambiguous.txt","old_string":"x","new_string":"y"}),
                ),
                tool_use(
                    "e-noop",
                    "Edit",
                    json!({"file_path":"plain.txt","old_string":"two","new_string":"two"}),
                ),
                // `FileEditTool.ts:266-273`.
                tool_use(
                    "e-book",
                    "Edit",
                    json!({"file_path":"book.ipynb","old_string":"cells","new_string":"cellz"}),
                ),
            ]),
            done(),
        ],
        vec![],
    );
    let output = cli(&work, &url, "try the hostile edits");
    success(&output);
    let requests = server.join().expect("provider thread");

    // `FileEditTool.ts:316-327` — needle echoed after a newline, not a generic
    // "edit failed".
    assert!(is_error(&requests, "e-missing"));
    assert_eq!(
        content(&requests, "e-missing"),
        "String to replace not found in file.\nString: not-present"
    );

    // `FileEditTool.ts:329-343` — the count, the flag, and both remedies.
    assert!(is_error(&requests, "e-ambiguous"));
    let ambiguous = content(&requests, "e-ambiguous");
    assert_eq!(
        ambiguous,
        "Found 2 matches of the string to replace, but replace_all is false. To replace all occurrences, set replace_all to true. To replace only one occurrence, please provide more context to uniquely identify the instance.\nString: x"
    );

    // `FileEditTool.ts:148-156`.
    assert!(is_error(&requests, "e-noop"));
    assert_eq!(
        content(&requests, "e-noop"),
        "No changes to make: old_string and new_string are exactly the same."
    );

    assert!(is_error(&requests, "e-book"));
    assert_eq!(
        content(&requests, "e-book"),
        "File is a Jupyter Notebook. Use the NotebookEdit tool to edit this file."
    );

    // Nothing moved: the three refusals are pure validation failures.
    assert_eq!(read(&work.join("ambiguous.txt")), "x\nx\n");
    assert_eq!(read(&work.join("plain.txt")), "one two three");
    assert_eq!(read(&work.join("book.ipynb")), "{\"cells\":[]}");
}

// ─── line endings and the whole-line delete ─────────────────────────────────

#[test]
fn a_crlf_file_matches_lf_needles_and_is_written_back_as_crlf() {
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
                // A multi-line needle with LF separators. `readFileSyncWithMetadata`
                // normalises the file to LF before matching (`fileRead.ts:94`), so
                // legacy finds this; matching raw bytes did not.
                json!({"file_path":"crlf.txt","old_string":"first\nsecond","new_string":"FIRST\nSECOND"}),
            )]),
            done(),
        ],
        vec![],
    );
    let output = cli(&work, &url, "edit the crlf file");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "e-crlf"),
        "{}",
        content(&requests, "e-crlf")
    );
    // `src/utils/file.ts:90-95`: the WHOLE document is rewritten with the
    // original endings, so the untouched third line stays CRLF too. Mixed
    // endings here would be the silent-corruption case.
    assert_eq!(
        fs::read(work.join("crlf.txt")).expect("read bytes"),
        b"FIRST\r\nSECOND\r\nthird\r\n"
    );
    let text = read(&work.join("crlf.txt"));
    assert!(!text.contains("\n\r"), "no doubled CR: {text:?}");
}

#[test]
fn deleting_a_whole_line_also_deletes_its_newline() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(&work.join("mid.txt"), b"l1\nl2\nl3\n");
    write(&work.join("tail.txt"), b"l1\nl2");

    let (url, server) = provider(
        vec![
            calls(vec![
                tool_use("r-mid", "Read", json!({"file_path":"mid.txt"})),
                tool_use("r-tail", "Read", json!({"file_path":"tail.txt"})),
            ]),
            calls(vec![
                tool_use(
                    "e-mid",
                    "Edit",
                    json!({"file_path":"mid.txt","old_string":"l2","new_string":""}),
                ),
                // No trailing newline in the file: `old_string + "\n"` is absent,
                // so only the text itself is removed (`utils.ts:222-227`).
                tool_use(
                    "e-tail",
                    "Edit",
                    json!({"file_path":"tail.txt","old_string":"l2","new_string":""}),
                ),
            ]),
            done(),
        ],
        vec![],
    );
    let output = cli(&work, &url, "delete two lines");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "e-mid"),
        "{}",
        content(&requests, "e-mid")
    );
    // The blank line the old port left behind (`replacen("l2", "", 1)` on
    // `l1\nl2\nl3\n` yields `l1\n\nl3\n`) is exactly what legacy does not do.
    assert_eq!(read(&work.join("mid.txt")), "l1\nl3\n");
    assert!(
        !is_error(&requests, "e-tail"),
        "{}",
        content(&requests, "e-tail")
    );
    assert_eq!(read(&work.join("tail.txt")), "l1\n");
}

// ─── the read-before-write guards ───────────────────────────────────────────

#[test]
fn an_edit_without_a_prior_read_is_refused_before_any_write() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(&work.join("unread.txt"), b"never read");

    let (url, server) = provider(
        vec![
            calls(vec![tool_use(
                "e-unread",
                "Edit",
                json!({"file_path":"unread.txt","old_string":"never","new_string":"always"}),
            )]),
            done(),
        ],
        vec![],
    );
    let output = cli(&work, &url, "edit without reading");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(is_error(&requests, "e-unread"));
    assert_eq!(
        content(&requests, "e-unread"),
        "File has not been read yet. Read it first before writing to it."
    );
    assert_eq!(read(&work.join("unread.txt")), "never read");
}

#[test]
fn a_file_that_changed_after_the_read_is_refused_with_the_edit_specific_sentence() {
    let dir = fixture_dir();
    let work = project(&dir);
    let target = work.join("moving.txt");
    write(&target, b"original body");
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
        // Between the Read turn and the Edit turn, as a user's editor or a
        // formatter would.
        vec![ExternalWrite {
            at: 1,
            path: external,
            bytes: b"changed by someone else".to_vec(),
        }],
    );
    let output = cli(&work, &url, "edit a file that moved");
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(is_error(&requests, "e-moving"));
    // `FileEditTool/constants.ts:10-11` via `FileEditTool.ts:290-311`. The Write
    // tool has a different sentence for the same condition, so this string is
    // tool-specific and must not be shared.
    assert_eq!(
        content(&requests, "e-moving"),
        "File has been unexpectedly modified. Read it again before attempting to write it."
    );
    assert_eq!(
        read(&work.join("moving.txt")),
        "changed by someone else",
        "the stale edit must not overwrite the newer content"
    );
}
