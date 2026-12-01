//! End-to-end reachability for the PDF arms of `Read` and the image
//! coordinate note, at the real provider request boundary.
//!
//! The merged lanes (r91-laneC: PDF page images as blocks; r91-laneD: the
//! `[Image: …]` note as a separate `isMeta` user message) both claimed delivery
//! "without a `main.rs` edit". Unit tests inside `rust/tools/file_tools.rs`
//! cannot prove that claim: they call `finish_pdf_pages`/`read_image_result`
//! directly, so a result that never reaches `ToolResult::content_blocks` (or a
//! `compat` adapter that flattens blocks back to a string) still passes them.
//! These tests spawn the real `claudex` binary against a mock Messages endpoint
//! and inspect the `tool_result` / user-message blocks it actually puts on the
//! wire — the same seam `tests/read_image_fixture.rs` uses.
//!
//! The spec this pins, cited from `src/`:
//!
//! * `.pdf` + `pages` — `extractPDFPages` renders the pages (`pdf.ts:282`), the
//!   tool result text is `PDF pages extracted: N page(s) from <path> (<size>)`
//!   (`FileReadTool.ts:679-685`), and the page JPEGs become one
//!   `{type:'image', source:{type:'base64', media_type, data}}` block each
//!   (`:918-940`). Legacy returns those blocks in `newMessages`, so the loop
//!   appends them as a SEPARATE `isMeta` user message after the tool result
//!   (`toolExecution.ts:1566-1570`) and the tool result itself stays a STRING.
//!   This test pins that message structure on the real wire.
//! * whole-document `.pdf` — one `document` block with the file's own bytes
//!   (`:999-1016`), also delivered as its own `isMeta` user message; the tool
//!   result is the `case 'pdf'` metadata string (`:672-678`).
//! * image `Read` — the `[Image: original …]` note is a SEPARATE `isMeta` user
//!   message after the tool result (`:879-890`,
//!   `toolExecution.ts:1566-1570`), never part of the `tool_result`.
//!
//! No poppler is required: `pdftoppm` is a stub `.exe` compiled here with the
//! toolchain Cargo already needs. (A `.cmd` shim does NOT work through this
//! seam: `std::process::Command::new("pdftoppm")` resolves `pdftoppm.exe` via
//! `PATH`, not `pdftoppm.cmd`, so the merged unit test's full-path `.cmd` stub
//! cannot be reproduced from the binary. Measured on this host.)
//!
//! Fixtures live under `target/pdf_wire_fixture/`, never `tempfile::tempdir()`
//! (broken on this host) and never a `TEMP` redirect into the checkout.

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    sync::{OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

// ─── fixtures (target/, never tempdir) ───

/// A fresh `target/pdf_wire_fixture/<name>/` with `work/` and `config/`
/// children. Removed first so a previous run's state cannot leak in.
fn scratch(name: &str) -> (PathBuf, PathBuf) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("pdf_wire_fixture")
        .join(name);
    let _ = fs::remove_dir_all(&root);
    let work = root.join("work");
    let config = root.join("config");
    fs::create_dir_all(&work).expect("create work dir");
    fs::create_dir_all(&config).expect("create config dir");
    (work, config)
}

/// Legacy's image-coordinate note for a 4000x10 image clamped to 2000x5
/// (`FileReadTool.ts:879-890` -> `createImageMetadataText`).
const LEGACY_NOTE: &str = "[Image: original 4000x10, displayed at 2000x5. \
Multiply coordinates by 2.00 to map to original image.]";

/// Build one real JPEG, so the stub's copies decode as JPEG and the block's
/// `media_type` assertion means something. 8x4 is inside every resize cap, so
/// the resizer passes the bytes through untouched (asserted below).
fn jpeg_page() -> Vec<u8> {
    use image::{ExtendedColorType, ImageEncoder, RgbImage};
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90)
        .write_image(
            RgbImage::from_fn(8, 4, |x, y| image::Rgb([x as u8 * 8, y as u8 * 40, 90])).as_raw(),
            8,
            4,
            ExtendedColorType::Rgb8,
        )
        .expect("jpeg encodes");
    bytes
}

fn png_strip() -> Vec<u8> {
    use image::{ExtendedColorType, ImageEncoder, RgbaImage};
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut bytes)
        .write_image(
            RgbaImage::from_fn(4000, 10, |x, _| image::Rgba([x as u8, 20, 200, 255])).as_raw(),
            4000,
            10,
            ExtendedColorType::Rgba8,
        )
        .expect("png encodes");
    bytes
}

/// Compile `source` into `target/pdf_wire_fixture/stub/<name>.exe` and copy
/// the result into a fresh `%TEMP%` directory returned for `PATH`.
///
/// `rustc` is the toolchain Cargo already invoked; if it is not reachable this
/// is a hard failure, not a skip (a skipped test proves nothing).
fn compile_stub(name: &str, source_text: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("pdf_wire_fixture")
        .join("stub");
    fs::create_dir_all(&root).expect("create stub dir");
    let source = root.join(format!("{name}_stub.rs"));
    fs::write(&source, source_text).expect("write stub source");
    let executable = root.join(format!("{name}.exe"));
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    // B14: a cwd-scoped process on this host is denied writes into
    // `%TEMP%`, and `link.exe` puts its scratch `.tmp` there — the stub
    // build then dies with LNK1104 before any test logic runs. Give the
    // linker its own writable scratch directory under `target/`. This
    // is scoped to the rustc invocation, not the test process, so the
    // "never point TEMP inside the checkout" rule still holds for the
    // fixtures that call `tempfile::tempdir()`.
    let scratch = root.join(format!("tmp-{name}"));
    fs::create_dir_all(&scratch).expect("create stub linker scratch dir");
    let output = Command::new(&rustc)
        .arg("--edition")
        .arg("2021")
        .arg("-o")
        .arg(&executable)
        .arg(&source)
        .env("TMP", &scratch)
        .env("TEMP", &scratch)
        .output()
        .unwrap_or_else(|error| panic!("could not run rustc to build the {name} stub: {error}"));
    assert!(
        output.status.success(),
        "the {name} stub did not compile: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // R110: the whole `target/` tree carries a Low mandatory label
    // (OICI, NoWriteUp), so an exe built under it runs Low integrity
    // and cannot write its page JPEGs into the Medium `%TEMP%`
    // `claudex-tool-results` dir the production code targets — every
    // `fs::copy` died with os error 5. Copy the built stub into a
    // fresh `%TEMP%` dir (no Low label, so it runs Medium) and
    // return that dir for `PATH`. The built exe stays under
    // `target/` for the scratch build above; only the copy runs.
    let relocated = std::env::temp_dir()
        .join("claudex-stub")
        .join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&relocated);
    fs::create_dir_all(&relocated).expect("create relocated stub dir");
    let copy_dest = relocated.join(format!("{name}.exe"));
    fs::copy(&executable, &copy_dest).expect("copy stub exe out of the Low-integrity target tree");
    relocated
}

/// The stub `pdftoppm.exe`: a version probe, then one copied JPEG per page.
fn pdftoppm_stub() -> PathBuf {
    static STUB_DIR: OnceLock<PathBuf> = OnceLock::new();
    STUB_DIR
        .get_or_init(|| {
            compile_stub(
                "pdftoppm",
                r#"
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `isPdftoppmAvailable` (`pdf.ts:160-169`) accepts a zero exit OR any
    // stderr; real poppler prints its version to stderr on some releases.
    if args.iter().any(|arg| arg == "-v") {
        eprintln!("pdftoppm version 24.0.0");
        std::process::exit(0);
    }
    let fixture = std::env::var("PDFQ_WIRE_STUB_SOURCE").expect("PDFQ_WIRE_STUB_SOURCE");
    let pages: usize = std::env::var("PDFQ_WIRE_STUB_PAGES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(2);
    // The invocation is `pdftoppm -jpeg -r 100 [-f A [-l B]] <pdf> <prefix>`.
    let prefix = args.last().expect("the output prefix is the last argument");
    for page in 1..=pages {
        let target = format!("{prefix}-{page:02}.jpg");
        if let Err(error) = std::fs::copy(&fixture, &target) {
            eprintln!("stub pdftoppm could not write {target}: {error}");
            std::process::exit(1);
        }
    }
}
"#,
            )
        })
        .clone()
}

/// The stub `pdfinfo.exe`. Default: a valid `Pages: N` line from
/// `PDFQ_WIRE_PDFINFO_PAGES`. Two filenames select the failure branches
/// without a second process invocation: `fail.pdf` exits non-zero and
/// `garbage.pdf` prints output with no `Pages:` line.
fn pdfinfo_stub() -> PathBuf {
    static STUB_DIR: OnceLock<PathBuf> = OnceLock::new();
    STUB_DIR
        .get_or_init(|| {
            compile_stub(
                "pdfinfo",
                r#"
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args.last().cloned().unwrap_or_default().to_ascii_lowercase();
    if path.ends_with("fail.pdf") {
        eprintln!("Syntax Error: Couldn't read xref table");
        std::process::exit(1);
    }
    if path.ends_with("garbage.pdf") {
        println!("Title:          fixture");
        println!("Pages-Are-Not:  11");
        return;
    }
    // A file named `...-p<N>.pdf` carries its own count; otherwise the shared
    // `PDFQ_WIRE_PDFINFO_PAGES` (default 2) applies.
    let stem = path
        .rsplit(|character| character == '/' || character == '\\')
        .next()
        .unwrap_or_default();
    let per_file = stem
        .strip_suffix(".pdf")
        .and_then(|stem| stem.rsplit_once("-p"))
        .filter(|(_, digits)| {
            !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
        })
        .map(|(_, digits)| digits.to_owned());
    let pages = per_file
        .or_else(|| std::env::var("PDFQ_WIRE_PDFINFO_PAGES").ok())
        .unwrap_or_else(|| "2".to_owned());
    println!("Pages:          {pages}");
}
"#,
            )
        })
        .clone()
}

/// The inherited `PATH` with the stub directories prepended, so the child
/// binary's hardcoded `Command::new("pdfinfo")` / `Command::new("pdftoppm")`
/// resolve our stubs.
fn path_with_stubs(stubs: &[&Path]) -> std::ffi::OsString {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let mut paths: Vec<PathBuf> = stubs.iter().map(|stub| stub.to_path_buf()).collect();
    paths.extend(std::env::split_paths(&inherited));
    std::env::join_paths(paths).expect("PATH entries join")
}

/// A `PATH` with NOTHING on it: a missing-binary proof cannot inherit the
/// host's real poppler.
fn path_without_stubs() -> std::ffi::OsString {
    std::env::join_paths(std::iter::empty::<PathBuf>()).expect("an empty PATH joins")
}

/// Sorted `pdf-*` directories under legacy's tool-results root, inside the
/// test's scratch config: `<config>/projects/<sanitized cwd>/<session>/tool-results/pdf-*`
/// (`toolResultStorage.ts:97-106` + `src/utils/pdf.ts:217-219`). The `cli`
/// helper pins `CLAUDE_CONFIG_DIR` to the same directory.
fn extraction_dirs(config: &Path) -> Vec<PathBuf> {
    let Ok(projects) = fs::read_dir(config.join("projects")) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for project in projects.filter_map(|entry| entry.ok()) {
        let Ok(sessions) = fs::read_dir(project.path()) else {
            continue;
        };
        for session in sessions.filter_map(|entry| entry.ok()) {
            let Ok(entries) = fs::read_dir(session.path().join("tool-results")) else {
                continue;
            };
            for entry in entries.filter_map(|entry| entry.ok()) {
                let path = entry.path();
                if path.is_dir()
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("pdf-"))
                {
                    dirs.push(path);
                }
            }
        }
    }
    dirs.sort();
    dirs
}

// ─── mock Messages endpoint (copied from tests/read_image_fixture.rs) ───

struct Captured {
    body: Value,
}

fn mock(
    replies: Vec<Value>,
) -> (
    String,
    mpsc::Receiver<Vec<Captured>>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut captured = Vec::new();
        for reply in replies {
            let deadline = Instant::now() + Duration::from_secs(30);
            let (mut socket, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("mock accept: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 8192];
            let header_end = loop {
                let count = socket.read(&mut chunk).expect("mock reads the request");
                assert!(count > 0, "request ended before headers were complete");
                data.extend_from_slice(&chunk[..count]);
                if let Some(at) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                    break at + 4;
                }
            };
            let head = String::from_utf8_lossy(&data[..header_end]).to_lowercase();
            let length: usize = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .and_then(|value| value.trim().parse().ok())
                .unwrap_or(0);
            while data.len() < header_end + length {
                let count = socket.read(&mut chunk).expect("mock reads the body");
                assert!(count > 0, "request body truncated mid-read");
                data.extend_from_slice(&chunk[..count]);
            }
            let body = String::from_utf8_lossy(&data[header_end..header_end + length]).to_string();
            captured.push(Captured {
                body: serde_json::from_str(&body).expect("the request body is JSON"),
            });
            let text = serde_json::to_vec(&reply).expect("reply serializes");
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                text.len()
            );
            socket
                .write_all(response.as_bytes())
                .expect("mock writes a reply");
            socket.write_all(&text).expect("mock writes the body");
            let _ = socket.flush();
        }
        let _ = sender.send(captured);
    });
    (address, receiver, handle)
}

fn assistant_tool_use(id: &str, name: &str, input: Value) -> Value {
    json!({
        "id": "msg_r92pdfq", "type": "message", "role": "assistant", "model": "r92-pdfq",
        "content": [{"type": "tool_use", "id": id, "name": name, "input": input}],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 5, "output_tokens": 2}
    })
}

/// One assistant message carrying several `Read` calls, so a batch proves
/// every arm within one round trip (the loop dispatches every call even when
/// one returns `is_error`).
fn assistant_read_batch(calls: &[(&str, Value)]) -> Value {
    let content: Vec<Value> = calls
        .iter()
        .map(|(id, input)| json!({"type": "tool_use", "id": id, "name": "Read", "input": input}))
        .collect();
    json!({
        "id": "msg_r92pdfq", "type": "message", "role": "assistant", "model": "r92-pdfq",
        "content": content,
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 5, "output_tokens": 2}
    })
}

fn final_message(text: &str) -> Value {
    json!({
        "id": "msg_r92pdfq_2", "type": "message", "role": "assistant", "model": "r92-pdfq",
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 7, "output_tokens": 3}
    })
}

/// Run the real binary. `extra_env` carries the stub wiring per test.
fn cli(
    work_dir: &Path,
    config_dir: &Path,
    base_url: &str,
    extra_env: &[(&str, &str)],
) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command
        .current_dir(work_dir)
        .env("CLAUDEX_CONFIG_DIR", config_dir)
        // `getToolResultsDir()` (`toolResultStorage.ts:97-106`) is built from
        // the LEGACY home (`CLAUDE_CONFIG_DIR`, else `~/.doge`). Pin that home
        // to the test scratch so a PDF extraction side effect lands in the
        // test and never in the user's real `~/.doge`. Auto-memory is
        // disabled because, left on, it defaults to writing inside that home
        // and refuses to start ("auto-memory directory resolves inside the
        // read-only legacy home"); the fixture asserts no prompt text.
        .env("CLAUDE_CONFIG_DIR", config_dir)
        .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
        .env("CLAUDEX_API_KEY", "r92-pdfq-fixture-key")
        .env("DISABLE_PROMPT_CACHING", "0")
        // `rust/context.rs:31-33` suppresses meta context under NODE_ENV=test.
        .env_remove("NODE_ENV")
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        .env("CLAUDEX_MAX_RETRIES", "0")
        // Contain under BOTH names: legacy deletes ANTHROPIC_BASE_URL, so one
        // alone can fall through to the real service.
        .env("CLAUDEX_BASE_URL", base_url)
        .env("ANTHROPIC_BASE_URL", base_url)
        // `read_pdf_document_model` reads these; removing them proves the
        // default (supported) path rather than inheriting a haiku selection.
        .env_remove("CLAUDEX_MODEL")
        .env_remove("ANTHROPIC_MODEL")
        .env_remove("CLAUDE_CODE_FILE_READ_MAX_OUTPUT_TOKENS")
        .args([
            "--api-format",
            "anthropic",
            "--model",
            "claude-opus-5",
            "--output-format",
            "json",
            "--no-session-persistence",
            "-p",
            "read the file",
            "--tools",
            "Read",
            "--allowed-tools",
            "Read",
        ]);
    for (name, value) in extra_env {
        command.env(name, value);
    }
    command.output().expect("the claudex binary runs")
}

fn tool_result(body: &Value) -> Value {
    body["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .filter(|message| message["role"] == "user")
        .flat_map(|message| {
            message["content"]
                .as_array()
                .cloned()
                .unwrap_or_else(|| vec![message["content"].clone()])
        })
        .find(|block| block["type"] == "tool_result")
        .unwrap_or_else(|| panic!("no tool_result block was sent back: {body}"))
}

fn tool_result_with_id(body: &Value, id: &str) -> Value {
    body["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .filter(|message| message["role"] == "user")
        .flat_map(|message| {
            message["content"]
                .as_array()
                .cloned()
                .unwrap_or_else(|| vec![message["content"].clone()])
        })
        .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == id)
        .unwrap_or_else(|| panic!("no tool_result for {id}: {body}"))
}

/// The user turn immediately AFTER the tool-results turn that answered `id`.
///
/// Legacy appends every `newMessages` entry to `resultingMessages` right after
/// the result it belongs to (`toolExecution.ts:1566-1570`), so the meta turn is
/// adjacent and in call order. Panics with the whole body when the port put the
/// blocks somewhere else (the old shape had them inside the tool result).
///
/// Note on "position": this is the message list legacy builds BEFORE API prep.
/// `normalizeMessagesForAPI` later merges adjacent user turns
/// (`src/utils/messages.ts:2187-2195`) and hoists tool_results to the front
/// (`:2470-2479`), so legacy's final request body folds this turn into the
/// results turn as a sibling block. `normalizeMessagesForAPI` runs inside the
/// request function (`src/services/api/claude.ts:1272`), after
/// `toolExecution.ts:1566-1570` appended `newMessages`, so the wire shape is
/// ONE user turn: `[tool_result, document|images…]`. Mining the file itself
/// would pin the pre-normalisation queue, not what the provider receives.
fn merged_turn_after_result<'a>(body: &'a Value, id: &str) -> &'a Value {
    let result_index = result_turn_index(body, id);
    let merged = &body["messages"]
        .as_array()
        .expect("the request has a message array")[result_index];
    assert_eq!(
        merged["role"], "user",
        "the merged newMessages/result turn is a user turn: {merged}"
    );
    let blocks = merged["content"]
        .as_array()
        .unwrap_or_else(|| panic!("the merged turn carries a block array: {merged}"));
    assert_eq!(
        blocks[0]["type"], "tool_result",
        "legacy hoists every tool_result ahead of the newMessages blocks \
         (messages.ts:2470-2483): {merged:#?}"
    );
    assert_eq!(
        blocks[0]["tool_use_id"], id,
        "the first block must answer this tool_use: {merged:#?}"
    );
    merged
}

/// Index of the user turn carrying the `tool_result` block that answers `id`.
fn result_turn_index(body: &Value, id: &str) -> usize {
    body["messages"]
        .as_array()
        .expect("the request has a message array")
        .iter()
        .position(|message| {
            message["content"].as_array().is_some_and(|blocks| {
                blocks
                    .iter()
                    .any(|block| block["type"] == "tool_result" && block["tool_use_id"] == id)
            })
        })
        .unwrap_or_else(|| panic!("no tool-result turn for {id}: {body}"))
}

/// Sorted field names of a JSON object, so a shape assertion does not depend on
/// serde_json's map order.
fn keys_of(value: &Value) -> Vec<&str> {
    let mut keys: Vec<&str> = value
        .as_object()
        .unwrap_or_else(|| panic!("expected a JSON object: {value}"))
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys
}

/// Strip a Windows verbatim prefix exactly as `commit_attribution::strip_verbatim`
/// does, so the expected path is the spelling legacy (Node) uses.
fn plain_path(path: &Path) -> String {
    let text = path.display().to_string();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return rest.to_owned();
    }
    if let Some(rest) = text.strip_prefix(r"\\.\") {
        return rest.to_owned();
    }
    text
}

// ─── (a) `.pdf` + `pages` ───

/// A `.pdf` Read with `pages` sends legacy's summary STRING as the whole
/// `tool_result` content (`FileReadTool.ts:679-685`) and the extracted page
/// images as a SEPARATE user turn — legacy's `newMessages` (`:916-945`,
/// appended after the result at `toolExecution.ts:1566-1570`). The images are
/// never inside `tool_result.content`.
///
/// The stub copies the same 8x4 JPEG twice, so the payload is deterministic and
/// the resizer's passthrough (`image_needs_no_processing`) keeps it byte-equal
/// to the source's base64 — an assertion a flattened/string result cannot pass.
#[test]
fn pdf_pages_read_sends_legacy_text_and_page_image_blocks_on_the_wire() {
    use base64::Engine;

    let (work, config) = scratch("pdf_pages");
    let stub = pdftoppm_stub();
    let page = jpeg_page();
    let source = work.join("page.jpg");
    fs::write(&source, &page).unwrap();
    // The `pages` arm only stats the PDF and hands it to pdftoppm; the stub
    // never parses it, so any non-empty file reaches the same code path.
    let pdf = work.join("doc.pdf");
    fs::write(&pdf, b"not really a pdf").unwrap();
    let pdf_len = fs::metadata(&pdf).unwrap().len();

    let (url, rx, handle) = mock(vec![
        assistant_tool_use(
            "tu_pdf_pages",
            "Read",
            json!({"file_path": "doc.pdf", "pages": "1-2"}),
        ),
        final_message("read it").clone(),
    ]);
    let path = path_with_stubs(&[&stub]);
    let source_text = source.display().to_string();
    let output = cli(
        &work,
        &config,
        &url,
        &[
            ("PATH", path.to_str().expect("PATH is UTF-8")),
            ("PDFQ_WIRE_STUB_SOURCE", &source_text),
            ("PDFQ_WIRE_STUB_PAGES", "2"),
        ],
    );
    let requests = rx
        .recv_timeout(Duration::from_secs(120))
        .expect("no request");
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 2, "one tool round trip is two requests");

    let result = tool_result_with_id(&requests[1].body, "tu_pdf_pages");

    // Field by field: legacy's `case 'parts'` block is exactly its mapper's
    // three keys, with the summary in `content` as a STRING
    // (`FileReadTool.ts:679-685`). A `content` ARRAY would be the pre-r121
    // shape that carried the page images inside the tool result, and an
    // `is_error` key would mean this read failed.
    assert_eq!(
        keys_of(&result),
        ["content", "tool_use_id", "type"],
        "the pages tool_result drifted from legacy's mapper: {result:#?}"
    );
    assert_eq!(result["tool_use_id"], "tu_pdf_pages", "{result}");

    // The results turn carries this one block and NOTHING else: the page
    // images are a separate `newMessages` turn (`:916-945`).
    let result_turn =
        &requests[1].body["messages"][result_turn_index(&requests[1].body, "tu_pdf_pages")];
    let result_turn_blocks = result_turn["content"]
        .as_array()
        .unwrap_or_else(|| panic!("the tool-results turn is a block array: {result_turn:#?}"));
    // Legacy's `newMessages` turn (`FileReadTool.ts:916-945`) is appended after
    // the result (`toolExecution.ts:1566-1570`) and then folded into it by
    // `normalizeMessagesForAPI` (`messages.ts:2187-2195`), with tool_results
    // hoisted first (`:2470-2483`). The wire is therefore ONE user turn:
    // `[tool_result, image, image]`.
    assert_eq!(
        result_turn_blocks.len(),
        3,
        "tool_result + one image block per page in the same merged turn \
         (`FileReadTool.ts:916-945` + `messages.ts:2187-2195`): {result_turn:#?}"
    );
    assert_eq!(
        result_turn_blocks[0]["type"], "tool_result",
        "{result_turn:#?}"
    );

    // Legacy's `case 'parts'` text (`FileReadTool.ts:679-685`), with the
    // resolved path in the spelling legacy uses. `Workspace::resolve_file`
    // canonicalizes, which on Windows yields `\\?\…`; a verbatim prefix here is
    // a real wire divergence, so `plain_path` is the expectation and the
    // absence check below names the failure directly.
    let expected_path = plain_path(&pdf);
    let expected_text = format!(
        "PDF pages extracted: 2 page(s) from {expected_path} ({} bytes)",
        pdf_len
    );
    // The tool_result is the summary STRING and nothing else: legacy maps a
    // `parts` result to `content: '<summary>'`, never to a block array
    // (`FileReadTool.ts:679-685`).
    assert!(
        result["content"].is_string(),
        "the pages tool_result must stay legacy's summary string, not a block \
         array: {result:#?}"
    );
    let text = result["content"].as_str().expect("content is a string");
    assert_eq!(
        text, expected_text,
        "the PDF pages text drifted from FileReadTool.ts:679-685"
    );
    assert!(
        !text.contains(r"\\?\"),
        "a Windows verbatim path reached the model; legacy's resolved path has \
         the plain spelling: {text}"
    );

    // The page images are siblings of the result inside that merged turn; no
    // `isMeta` key (transcript-only) and no text block ride with them.
    let merged = merged_turn_after_result(&requests[1].body, "tu_pdf_pages");
    assert!(
        merged.get("isMeta").is_none(),
        "`isMeta` is legacy's transcript flag, not a Messages API field and no \
         adapter serializes `RichMessage::is_meta` (`rust/context.rs:174-178`): {merged}"
    );
    let blocks = &result_turn_blocks[1..];
    assert_eq!(
        blocks.len(),
        2,
        "one image block per page, and NO text block: legacy's newMessages \
         content is exactly `imageBlocks` (`:916-945`): {blocks:#?}"
    );

    // One image block per page, legacy's exact shape (`:918-940`): each block
    // is `{type, source}`, each source is `{type, media_type, data}`, and the
    // payload is the extracted JPEG's own bytes. The LAST block of the request
    // may also carry `cache_control`, because legacy's `addCacheBreakpoints`
    // puts exactly one message-level marker on the last message
    // (`claude.ts:3201-3220`); nothing else may appear.
    let encoded_page = base64::engine::general_purpose::STANDARD.encode(&page);
    for (index, block) in blocks.iter().enumerate() {
        let block_keys = keys_of(block);
        assert!(
            block_keys.contains(&"source") && block_keys.contains(&"type"),
            "page {index}: an image block is {{type, source}}: {block}"
        );
        assert!(
            block_keys
                .iter()
                .all(|key| ["cache_control", "source", "type"].contains(key)),
            "page {index}: unexpected image-block field: {block}"
        );
        assert_eq!(
            keys_of(&block["source"]),
            ["data", "media_type", "type"],
            "page {index}: {block}"
        );
        assert_eq!(block["type"], "image", "page {index}: {block}");
        assert_eq!(block["source"]["type"], "base64", "page {index}: {block}");
        assert_eq!(
            block["source"]["media_type"], "image/jpeg",
            "page {index}: an extracted page is always JPEG: {block}"
        );
        let data = block["source"]["data"]
            .as_str()
            .unwrap_or_else(|| panic!("page {index} has no base64 payload: {block}"));
        assert_eq!(
            data,
            encoded_page.as_str(),
            "page {index} must deliver the extracted image's own bytes"
        );
    }

    // The payloads are on the wire exactly twice — once per page — as sibling
    // blocks of the merged turn. The tool_result block itself never carries
    // them.
    let body_text = requests[1].body.to_string();
    assert_eq!(
        body_text.matches(encoded_page.as_str()).count(),
        2,
        "one page payload per extracted page, and nowhere else"
    );
    assert!(
        !result_turn_blocks[0]
            .to_string()
            .contains(encoded_page.as_str()),
        "a page payload reached the tool_result block: {:#?}",
        result_turn_blocks[0]
    );

    // The summary stays inside the tool_result block; the removed per-path
    // disclosure stays gone from the whole request.
    assert!(
        result_turn_blocks[0]
            .to_string()
            .contains("PDF pages extracted:"),
        "the summary belongs to the tool_result: {:#?}",
        result_turn_blocks[0]
    );
    assert!(
        blocks
            .iter()
            .all(|block| !block.to_string().contains("PDF pages extracted:")),
        "the summary bled into an image block: {blocks:#?}"
    );
    let whole = requests[1].body.to_string();
    assert!(
        !whole.contains("Extracted page images:"),
        "the removed per-path disclosure is back on the wire: {whole}"
    );
    assert_eq!(result.get("is_error"), None, "{result}");
}

// ─── (b) whole-document `.pdf` ───

/// A whole-document `.pdf` Read sends legacy's one `document` block carrying
/// the file's own bytes (`FileReadTool.ts:999-1016`).
#[test]
fn whole_pdf_read_sends_legacys_document_block_on_the_wire() {
    use base64::Engine;

    let (work, config) = scratch("pdf_document");
    // `readPDF` refuses bytes without the magic header (`pdf.ts:70-85`); the
    // rest of the body is never parsed.
    let mut pdf_bytes = b"%PDF-1.4\n% r92-pdfq fixture\n".to_vec();
    pdf_bytes.extend_from_slice(&[0u8, 1, 2, 3, 0xFF]);
    fs::write(work.join("whole.pdf"), &pdf_bytes).unwrap();

    let (url, rx, handle) = mock(vec![
        assistant_tool_use("tu_pdf_doc", "Read", json!({"file_path": "whole.pdf"})),
        final_message("read it").clone(),
    ]);
    let output = cli(&work, &config, &url, &[]);
    let requests = rx
        .recv_timeout(Duration::from_secs(120))
        .expect("no request");
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 2, "one tool round trip is two requests");

    let result = tool_result_with_id(&requests[1].body, "tu_pdf_doc");
    // Field by field: `case 'pdf'` maps to a block with the mapper's three keys
    // and the metadata STRING as its content — the document itself is a
    // supplemental block, never tool-result content (`FileReadTool.ts:672-678`).
    assert_eq!(
        keys_of(&result),
        ["content", "tool_use_id", "type"],
        "the whole-document tool_result drifted from legacy's mapper: {result:#?}"
    );
    assert_eq!(result["tool_use_id"], "tu_pdf_doc", "{result}");
    assert!(
        result["content"].is_string(),
        "the whole-document tool_result must stay legacy's metadata string: {result:#?}"
    );
    assert_eq!(
        result["content"].as_str().expect("content is a string"),
        format!(
            "PDF file read: {} ({} bytes)",
            plain_path(&work.join("whole.pdf")),
            pdf_bytes.len()
        ),
        "the whole-document tool_result drifted from FileReadTool.ts:672-678"
    );

    // The document block is legacy's `newMessages` entry (`:999-1016`) appended
    // after the result (`toolExecution.ts:1566-1570`) and then folded into it by
    // `normalizeMessagesForAPI` (`messages.ts:2187-2195`), tool_result first
    // (`:2470-2483`). The wire is ONE user turn: `[tool_result, document]`.
    let result_turn =
        &requests[1].body["messages"][result_turn_index(&requests[1].body, "tu_pdf_doc")];
    let result_turn_blocks = result_turn["content"]
        .as_array()
        .unwrap_or_else(|| panic!("the merged turn is a block array: {result_turn:#?}"));
    assert_eq!(
        result_turn_blocks.len(),
        2,
        "tool_result + document in the same merged turn \
         (`FileReadTool.ts:999-1016` + `messages.ts:2187-2195`): {result_turn:#?}"
    );
    assert_eq!(
        result_turn_blocks[0]["type"], "tool_result",
        "{result_turn:#?}"
    );

    let merged = merged_turn_after_result(&requests[1].body, "tu_pdf_doc");
    assert!(
        merged.get("isMeta").is_none(),
        "`isMeta` is legacy's transcript flag, not a Messages API field and no \
         adapter serializes `RichMessage::is_meta` (`rust/context.rs:174-178`): {merged}"
    );
    let content = &result_turn_blocks[1..];
    assert_eq!(
        content.len(),
        1,
        "legacy sends exactly one document block (`:999-1016`): {content:#?}"
    );
    let block = &content[0];
    // Same `cache_control` allowance as the page blocks: legacy's breakpoint
    // marker lands on the last message's last block (`claude.ts:3201-3220`).
    let block_keys = keys_of(block);
    assert!(
        block_keys.contains(&"source") && block_keys.contains(&"type"),
        "a document block is {{type, source}}: {block}"
    );
    assert!(
        block_keys
            .iter()
            .all(|key| ["cache_control", "source", "type"].contains(key)),
        "unexpected document-block field: {block}"
    );
    assert_eq!(
        keys_of(&block["source"]),
        ["data", "media_type", "type"],
        "{block}"
    );
    assert_eq!(block["type"], "document", "{block}");
    assert_eq!(block["source"]["type"], "base64", "{block}");
    assert_eq!(block["source"]["media_type"], "application/pdf", "{block}");
    let encoded_pdf = base64::engine::general_purpose::STANDARD.encode(&pdf_bytes);
    assert_eq!(
        block["source"]["data"],
        json!(encoded_pdf),
        "the document block must carry the file's own bytes"
    );
    // The file payload travels exactly once, as the sibling document block. The
    // tool_result block itself never carries it.
    let body_text = requests[1].body.to_string();
    assert_eq!(
        body_text.matches(encoded_pdf.as_str()).count(),
        1,
        "the document payload must appear once, in the document block"
    );
    assert!(
        !result_turn_blocks[0]
            .to_string()
            .contains(encoded_pdf.as_str()),
        "the document payload reached the tool_result block: {:#?}",
        result_turn_blocks[0]
    );
    assert!(
        result_turn_blocks[0].to_string().contains("PDF file read:"),
        "the metadata summary belongs to the tool_result: {:#?}",
        result_turn_blocks[0]
    );
    assert!(
        !block.to_string().contains("PDF file read:"),
        "the metadata summary bled into the document block: {block}"
    );
    let whole = requests[1].body.to_string();
    assert!(
        !whole.contains("requires UTF-8"),
        "the PDF fell through to the text reader: {whole}"
    );
    assert_eq!(result.get("is_error"), None, "{result}");
}

// ─── (b2) both PDF arms in one batch ───

/// Legacy appends `newMessages` per tool call, AFTER that call's result
/// (`toolExecution.ts:1566-1570`), and `normalizeMessagesForAPI` then merges
/// every adjacent user turn and hoists all `tool_result` blocks to the front
/// (`messages.ts:2187-2195`, `:2470-2483`). A batch holding one whole-document
/// Read and one paginated Read therefore reaches the provider as ONE user turn:
/// `[tool_result(whole), tool_result(pages), document, image, image]`.
/// Measured against the base-commit oracle (`normalizeMessagesForAPI` over the
/// same five messages), not inferred.
///
/// The single-call tests above cannot prove order ACROSS arms, that no
/// media-only meta turn survives into the request, or that neither block set
/// was nested inside a `tool_result.content`.
#[test]
fn mixed_pdf_batch_orders_tool_results_then_document_then_page_images() {
    use base64::Engine;

    let (work, config) = scratch("pdf_mixed_batch");
    let info = pdfinfo_stub();
    let ppm = pdftoppm_stub();
    let page = jpeg_page();
    let source = work.join("page.jpg");
    fs::write(&source, &page).unwrap();
    let whole = pdf_bytes(b"whole-document-batch");
    let pages = pdf_bytes(b"pages-document-batch");
    fs::write(work.join("whole.pdf"), &whole).unwrap();
    fs::write(work.join("pages.pdf"), &pages).unwrap();
    let pages_len = fs::metadata(work.join("pages.pdf")).unwrap().len();

    let (url, rx, handle) = mock(vec![
        assistant_read_batch(&[
            ("tu_batch_doc", json!({"file_path": "whole.pdf"})),
            (
                "tu_batch_pages",
                json!({"file_path": "pages.pdf", "pages": "1-2"}),
            ),
        ]),
        final_message("done").clone(),
    ]);
    let path = path_with_stubs(&[&info, &ppm]);
    let source_text = source.display().to_string();
    let output = cli(
        &work,
        &config,
        &url,
        &[
            ("PATH", path.to_str().expect("PATH is UTF-8")),
            ("PDFQ_WIRE_STUB_SOURCE", &source_text),
            ("PDFQ_WIRE_STUB_PAGES", "2"),
        ],
    );
    let requests = rx
        .recv_timeout(Duration::from_secs(120))
        .expect("no request");
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 2, "one tool round trip is two requests");
    let body = &requests[1].body;

    // Both results are STRINGS, exactly as legacy's two mappers emit
    // (`FileReadTool.ts:672-678`, `:679-685`). If either block set had stayed
    // inside its tool_result, these would be arrays.
    let doc_result = tool_result_with_id(body, "tu_batch_doc");
    assert_eq!(
        keys_of(&doc_result),
        ["content", "tool_use_id", "type"],
        "the whole-document result drifted: {doc_result:#?}"
    );
    assert_eq!(
        doc_result["content"].as_str().unwrap(),
        format!(
            "PDF file read: {} ({} bytes)",
            plain_path(&work.join("whole.pdf")),
            whole.len()
        )
    );
    let pages_result = tool_result_with_id(body, "tu_batch_pages");
    assert_eq!(
        keys_of(&pages_result),
        ["content", "tool_use_id", "type"],
        "the pages result drifted: {pages_result:#?}"
    );
    assert_eq!(
        pages_result["content"].as_str().unwrap(),
        format!(
            "PDF pages extracted: 2 page(s) from {} ({} bytes)",
            plain_path(&work.join("pages.pdf")),
            pages_len
        )
    );

    // The merged turn: both results first, in call order, then the document and
    // the two page images in the order the calls produced them.
    let merged = merged_turn_after_result(body, "tu_batch_doc");
    let blocks = merged["content"].as_array().expect("block array");
    let types: Vec<&str> = blocks
        .iter()
        .map(|block| block["type"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        types,
        ["tool_result", "tool_result", "document", "image", "image"],
        "legacy hoists both results, then appends the calls' newMessages \
         blocks in call order: {merged:#?}"
    );
    assert_eq!(blocks[0]["tool_use_id"], "tu_batch_doc");
    assert_eq!(blocks[1]["tool_use_id"], "tu_batch_pages");

    // `isMeta` is a transcript flag; no adapter serializes it
    // (`claude.ts:594-632` maps a user message to `{role, content}` only).
    assert!(
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|message| message.get("isMeta").is_none()),
        "`isMeta` is a transcript flag, not a Messages API field: {body:#?}"
    );

    // Exactly one user turn carries media. A second, media-only meta turn
    // would be the pre-merge structure; the provider never receives it.
    let media_turns = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "user")
        .filter(|message| {
            message["content"].as_array().is_some_and(|blocks| {
                blocks
                    .iter()
                    .any(|block| matches!(block["type"].as_str(), Some("document" | "image")))
            })
        })
        .count();
    assert_eq!(
        media_turns, 1,
        "all media blocks belong to the one merged result turn: {body:#?}"
    );

    // The document block is legacy's exact shape (`:999-1016`) and carries the
    // file's own bytes. `cache_control` is allowed only as legacy's single
    // end-of-message breakpoint (`claude.ts:3201-3220`).
    let document = &blocks[2];
    assert!(
        keys_of(document)
            .iter()
            .all(|key| ["cache_control", "source", "type"].contains(key)),
        "unexpected document-block field: {document}"
    );
    assert_eq!(document["type"], "document", "{document}");
    assert_eq!(keys_of(&document["source"]), ["data", "media_type", "type"]);
    assert_eq!(document["source"]["type"], "base64", "{document}");
    assert_eq!(
        document["source"]["media_type"], "application/pdf",
        "{document}"
    );
    assert_eq!(
        document["source"]["data"],
        json!(base64::engine::general_purpose::STANDARD.encode(&whole)),
        "the document block carries the whole PDF's bytes"
    );

    // One image block per page, each the extracted JPEG's own bytes.
    let encoded_page = base64::engine::general_purpose::STANDARD.encode(&page);
    for (index, block) in blocks[3..].iter().enumerate() {
        assert!(
            keys_of(block)
                .iter()
                .all(|key| ["cache_control", "source", "type"].contains(key)),
            "page {index}: unexpected image-block field: {block}"
        );
        assert_eq!(block["type"], "image", "page {index}: {block}");
        assert_eq!(keys_of(&block["source"]), ["data", "media_type", "type"]);
        assert_eq!(block["source"]["type"], "base64", "page {index}: {block}");
        assert_eq!(
            block["source"]["media_type"], "image/jpeg",
            "page {index}: {block}"
        );
        assert_eq!(
            block["source"]["data"],
            json!(encoded_page),
            "page {index}: the block carries the extracted JPEG's bytes"
        );
    }

    // Payload accounting: the whole PDF appears once in its document block (the
    // pages PDF is only ever a path in the tool_result text), and the page JPEG
    // appears once per extracted page. Neither payload may be inside a
    // tool_result.
    let body_text = body.to_string();
    assert_eq!(
        body_text.matches(&base64(&whole)).count(),
        1,
        "the whole-document payload appears once"
    );
    assert_eq!(
        body_text.matches(encoded_page.as_str()).count(),
        2,
        "one page payload per extracted page"
    );
    for result in [&doc_result, &pages_result] {
        assert!(
            !result.to_string().contains(&base64(&whole))
                && !result.to_string().contains(encoded_page.as_str()),
            "a payload reached a tool_result block: {result:#?}"
        );
    }
    assert!(
        !body_text.contains("Extracted page images:"),
        "the removed per-path disclosure is back on the wire"
    );
}

// ─── (c) image coordinate note ───

/// An image Read appends the `[Image: …]` coordinate note as legacy's
/// `newMessages` meta message (`FileReadTool.ts:879-890`), which
/// `normalizeMessagesForAPI` folds into the preceding tool-result turn
/// (`messages.ts:2187-2195`) with every tool_result hoisted first
/// (`:2470-2483`). The wire is ONE user turn: `[tool_result, text note]`.
#[test]
fn image_read_delivers_the_coordinate_note_in_the_merged_turn() {
    let (work, config) = scratch("image_note");
    fs::write(work.join("strip.png"), png_strip()).unwrap();

    let (url, rx, handle) = mock(vec![
        assistant_tool_use("tu_img_note", "Read", json!({"file_path": "strip.png"})),
        final_message("noted").clone(),
    ]);
    let output = cli(&work, &config, &url, &[]);
    let requests = rx
        .recv_timeout(Duration::from_secs(120))
        .expect("no request");
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 2, "one tool round trip is two requests");

    // Premise: the 4000x10 strip is over IMAGE_MAX_WIDTH, so the resize arm ran
    // and the image block reached the wire.
    let result = tool_result_with_id(&requests[1].body, "tu_img_note");
    let content = result["content"]
        .as_array()
        .unwrap_or_else(|| panic!("the image arm must send legacy's array: {result}"));
    assert_eq!(content.len(), 1, "{content:#?}");
    assert_eq!(content[0]["type"], "image", "{content:#?}");

    // The note is NOT folded into the tool result's content array.
    let result_text = result.to_string();
    assert!(
        !result_text.contains("[Image: original") && !result_text.contains("Multiply coordinates"),
        "legacy never puts the coordinate note inside the tool_result \
         (FileReadTool.ts:879-890): {result_text}"
    );

    let messages = requests[1].body["messages"]
        .as_array()
        .expect("the second request has a message array");
    let result_index = messages
        .iter()
        .position(|message| {
            message["content"]
                .as_array()
                .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "tool_result"))
        })
        .expect("the second request carries the tool_result answering the tool_use");
    let merged = &messages[result_index];
    assert_eq!(merged["role"], "user", "{merged}");
    let merged_blocks = merged["content"]
        .as_array()
        .expect("the merged turn carries a block array");
    assert_eq!(
        merged_blocks.len(),
        2,
        "the merged turn is `[tool_result, note]`, not a separate meta \
         message (messages.ts:2187-2195): {merged:#?}"
    );
    assert_eq!(merged_blocks[0]["type"], "tool_result", "{merged:#?}");
    assert_eq!(merged_blocks[1]["type"], "text", "{merged:#?}");
    assert_eq!(
        merged_blocks[1]["text"], LEGACY_NOTE,
        "the note must be legacy's line and nothing else: {merged:#?}"
    );

    // ORDERING: the note is the block AFTER the tool_result, so the model sees
    // the image before the multiplier. `cache_control` is allowed on the last
    // block of the request (`claude.ts:3201-3220`), never on the result.
    assert!(
        merged_blocks[1].get("text").is_some(),
        "the note is the trailing text block: {merged:#?}"
    );
    // No separate note-only user turn may also exist: the note travels once.
    let note_only_turns = messages
        .iter()
        .filter(|message| message["role"] == "user")
        .filter(|message| {
            message["content"].as_array().is_some_and(|blocks| {
                blocks.len() == 1
                    && blocks[0]["text"]
                        .as_str()
                        .is_some_and(|text| text.starts_with("[Image: original 4000x10"))
            })
        })
        .count();
    assert_eq!(
        note_only_turns, 0,
        "the note is folded into the result turn, not repeated as its own: {messages:#?}"
    );
}

// ─── (d) no-`pages`: the pdfinfo gate and the extraction side effect ───

/// Legacy's `PDF_EXTRACT_SIZE_THRESHOLD` (`src/constants/apiLimits.ts:66`).
/// The integration test cannot see the crate-private constant, so the value
/// is pinned here with its citation.
const PDF_EXTRACT_SIZE_THRESHOLD: usize = 3 * 1024 * 1024;

/// Legacy's unsupported-model sentence (`FileReadTool.ts:980-984`), verbatim.
const PDF_UNSUPPORTED: &str = "Reading full PDFs is not supported with this model. Use a newer model (Sonnet 3.5 v2 or later), \
     or use the pages parameter to read specific page ranges (e.g., pages: \"1-5\", maximum 20 pages per request). \
     Page extraction requires poppler-utils: install with `brew install poppler` on macOS or `apt-get install poppler-utils` on Debian/Ubuntu.";

/// Bytes `readPDF` accepts: the `%PDF-` header it checks (`pdf.ts:70-85`)
/// followed by a unique marker so payload-presence assertions cannot collide.
fn pdf_bytes(marker: &[u8]) -> Vec<u8> {
    let mut bytes = b"%PDF-1.4\n% r125-pdfext fixture\n".to_vec();
    bytes.extend_from_slice(marker);
    bytes
}

/// A valid-header PDF of exactly `len` bytes.
fn pdf_of_len(len: usize) -> Vec<u8> {
    let mut bytes = pdf_bytes(b"");
    assert!(bytes.len() <= len, "the fixture header must fit");
    bytes.resize(len, b' ');
    bytes
}

fn base64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn extraction_page_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .expect("the extraction directory is readable")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    files.sort();
    files
}

/// `getPDFPageCount`'s gate (`FileReadTool.ts:948-955`): a `Pages:` count is
/// refused only when it is STRICTLY greater than
/// `PDF_AT_MENTION_INLINE_THRESHOLD` (10). One batch reads a 2-page, a
/// 10-page and an 11-page PDF: the first two deliver legacy's document block,
/// the third delivers legacy's sentence and no block at all.
#[test]
fn whole_pdf_page_count_gate_refuses_only_above_ten_pages() {
    let (work, config) = scratch("pdf_page_gate");
    let info = pdfinfo_stub();
    let below = pdf_bytes(b"below");
    let at = pdf_bytes(b"at");
    let above = pdf_bytes(b"above-the-limit");
    fs::write(work.join("below-p2.pdf"), &below).unwrap();
    fs::write(work.join("at-p10.pdf"), &at).unwrap();
    fs::write(work.join("above-p11.pdf"), &above).unwrap();

    let (url, rx, handle) = mock(vec![
        assistant_read_batch(&[
            ("tu_below", json!({"file_path": "below-p2.pdf"})),
            ("tu_at", json!({"file_path": "at-p10.pdf"})),
            ("tu_above", json!({"file_path": "above-p11.pdf"})),
        ]),
        final_message("done").clone(),
    ]);
    let path = path_with_stubs(&[&info]);
    let output = cli(
        &work,
        &config,
        &url,
        &[("PATH", path.to_str().expect("PATH is UTF-8"))],
    );
    let requests = rx
        .recv_timeout(Duration::from_secs(120))
        .expect("no request");
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 2, "one tool round trip is two requests");
    let body = &requests[1].body;
    let body_text = body.to_string();

    for (id, name, bytes) in [
        ("tu_below", "below-p2.pdf", &below),
        ("tu_at", "at-p10.pdf", &at),
    ] {
        let result = tool_result_with_id(body, id);
        assert_eq!(result.get("is_error"), None, "{result}");
        assert!(
            result["content"].is_string(),
            "a whole-document result stays legacy's metadata string: {result}"
        );
        assert_eq!(
            result["content"].as_str().unwrap(),
            format!(
                "PDF file read: {} ({} bytes)",
                plain_path(&work.join(name)),
                bytes.len()
            ),
            "{result}"
        );
        let encoded = base64(bytes);
        assert_eq!(
            body_text.matches(encoded.as_str()).count(),
            1,
            "{name} must still be delivered as one document block"
        );
    }

    let above_result = tool_result_with_id(body, "tu_above");
    assert_eq!(above_result["is_error"], true, "{above_result}");
    assert_eq!(
        above_result["content"].as_str().unwrap(),
        "This PDF has 11 pages, which is too many to read at once. \
         Use the pages parameter to read specific page ranges (e.g., pages: \"1-5\"). \
         Maximum 20 pages per request.",
        "legacy's exact refusal (FileReadTool.ts:950-954)"
    );
    assert_eq!(
        body_text.matches(base64(&above).as_str()).count(),
        0,
        "a gated PDF must not be sent as a document block"
    );
    assert_eq!(
        extraction_dirs(&config).len(),
        0,
        "no file in this batch is over the 3 MiB extraction threshold"
    );
}

/// `shouldExtractPages` (`FileReadTool.ts:959-977`) is a SIDE EFFECT: on a
/// supported model it runs only when `stats.size > PDF_EXTRACT_SIZE_THRESHOLD`
/// (strictly above 3 MiB), and its output is never used. One batch reads a
/// small file, a file of EXACTLY 3 MiB, and 3 MiB + 1 byte; exactly one
/// `pdf-*` directory with one rendered page must exist afterwards.
#[test]
fn whole_pdf_extraction_side_effect_runs_only_above_three_mib() {
    let (work, config) = scratch("pdf_extract_gate");
    let info = pdfinfo_stub();
    let ppm = pdftoppm_stub();
    let page = jpeg_page();
    let source = work.join("page.jpg");
    fs::write(&source, &page).unwrap();
    let small = pdf_bytes(b"small");
    let at = pdf_of_len(PDF_EXTRACT_SIZE_THRESHOLD);
    let above = pdf_of_len(PDF_EXTRACT_SIZE_THRESHOLD + 1);
    assert_eq!(at.len(), PDF_EXTRACT_SIZE_THRESHOLD);
    assert_eq!(above.len(), PDF_EXTRACT_SIZE_THRESHOLD + 1);
    fs::write(work.join("small.pdf"), &small).unwrap();
    fs::write(work.join("at.pdf"), &at).unwrap();
    fs::write(work.join("above.pdf"), &above).unwrap();

    let (url, rx, handle) = mock(vec![
        assistant_read_batch(&[
            ("tu_small", json!({"file_path": "small.pdf"})),
            ("tu_at", json!({"file_path": "at.pdf"})),
            ("tu_above", json!({"file_path": "above.pdf"})),
        ]),
        final_message("done").clone(),
    ]);
    let path = path_with_stubs(&[&info, &ppm]);
    let source_text = source.display().to_string();
    let output = cli(
        &work,
        &config,
        &url,
        &[
            ("PATH", path.to_str().expect("PATH is UTF-8")),
            ("PDFQ_WIRE_STUB_SOURCE", &source_text),
            ("PDFQ_WIRE_STUB_PAGES", "1"),
        ],
    );
    let requests = rx
        .recv_timeout(Duration::from_secs(120))
        .expect("no request");
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 2);
    let body = &requests[1].body;

    // The extraction never changes what the model receives: all three reads
    // still deliver legacy's metadata string and one document block. Legacy's
    // `formatFileSize` (`src/utils/format.ts:9-23`) renders both large files
    // as "3MB". `small.pdf` keeps the raw-bytes spelling.
    for (id, name, bytes, size_text) in [
        (
            "tu_small",
            "small.pdf",
            &small,
            format!("{} bytes", small.len()),
        ),
        ("tu_at", "at.pdf", &at, "3MB".to_owned()),
        ("tu_above", "above.pdf", &above, "3MB".to_owned()),
    ] {
        let result = tool_result_with_id(body, id);
        assert_eq!(result.get("is_error"), None, "{result}");
        assert_eq!(
            result["content"].as_str().unwrap(),
            format!(
                "PDF file read: {} ({size_text})",
                plain_path(&work.join(name))
            ),
            "{result}"
        );
        assert!(body.to_string().contains(&base64(bytes)), "{name}");
    }

    let dirs = extraction_dirs(&config);
    assert_eq!(
        dirs.len(),
        1,
        "only the 3 MiB + 1 byte file triggers the extraction side effect: {dirs:#?}"
    );
    let files = extraction_page_files(&dirs[0]);
    assert_eq!(
        files.len(),
        1,
        "PDFQ_WIRE_STUB_PAGES=1 renders one page: {files:#?}"
    );
    assert_eq!(
        files[0].file_name().and_then(|name| name.to_str()),
        Some("page-01.jpg"),
        "legacy renders `<prefix>-NN.jpg` under `pdf-<uuid>`"
    );
    assert_eq!(
        fs::read(&files[0]).unwrap(),
        page,
        "the written page is the stub's real output"
    );
}

/// `pdfinfo` failures are silent (`src/utils/pdf.ts:122-128`): a non-zero exit
/// and output without a `Pages:` line both yield `null`, so the page-count
/// gate is skipped and the read proceeds. This is the branch that would
/// otherwise let a broken poppler install refuse a legal read.
#[test]
fn pdfinfo_failure_or_unparseable_output_skips_the_page_count_gate() {
    let (work, config) = scratch("pdf_page_gate_failure");
    let info = pdfinfo_stub();
    let failing = pdf_bytes(b"failing");
    let garbage = pdf_bytes(b"garbage");
    fs::write(work.join("fail.pdf"), &failing).unwrap();
    fs::write(work.join("garbage.pdf"), &garbage).unwrap();

    let (url, rx, handle) = mock(vec![
        assistant_read_batch(&[
            ("tu_fail", json!({"file_path": "fail.pdf"})),
            ("tu_garbage", json!({"file_path": "garbage.pdf"})),
        ]),
        final_message("done").clone(),
    ]);
    let path = path_with_stubs(&[&info]);
    let output = cli(
        &work,
        &config,
        &url,
        &[("PATH", path.to_str().expect("PATH is UTF-8"))],
    );
    let requests = rx
        .recv_timeout(Duration::from_secs(120))
        .expect("no request");
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 2);
    for (id, name, bytes) in [
        ("tu_fail", "fail.pdf", &failing),
        ("tu_garbage", "garbage.pdf", &garbage),
    ] {
        let result = tool_result_with_id(&requests[1].body, id);
        assert_eq!(result.get("is_error"), None, "{result}");
        assert_eq!(
            result["content"].as_str().unwrap(),
            format!(
                "PDF file read: {} ({} bytes)",
                plain_path(&work.join(name)),
                bytes.len()
            ),
            "a failed pdfinfo must not refuse the read: {result}"
        );
    }
}

/// A missing `pdfinfo` binary is the same `null` as a failing one: the gate is
/// skipped and the whole-document read succeeds. `PATH` is emptied so the
/// host's real poppler cannot make this test pass by accident.
#[test]
fn missing_pdfinfo_binary_does_not_fail_the_whole_document_read() {
    let (work, config) = scratch("pdf_no_pdfinfo");
    let bytes = pdf_bytes(b"no pdfinfo anywhere");
    fs::write(work.join("doc.pdf"), &bytes).unwrap();

    let (url, rx, handle) = mock(vec![
        assistant_tool_use("tu_no_info", "Read", json!({"file_path": "doc.pdf"})),
        final_message("done").clone(),
    ]);
    let path = path_without_stubs();
    let output = cli(
        &work,
        &config,
        &url,
        &[("PATH", path.to_str().expect("PATH is UTF-8"))],
    );
    let requests = rx
        .recv_timeout(Duration::from_secs(120))
        .expect("no request");
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let result = tool_result_with_id(&requests[1].body, "tu_no_info");
    assert_eq!(result.get("is_error"), None, "{result}");
    assert_eq!(
        result["content"].as_str().unwrap(),
        format!(
            "PDF file read: {} ({} bytes)",
            plain_path(&work.join("doc.pdf")),
            bytes.len()
        ),
        "{result}"
    );
    assert!(
        requests[1].body.to_string().contains(&base64(&bytes)),
        "the read still delivers the document block"
    );
}

/// `FileReadTool.ts:959-985` order: the extraction side effect runs BEFORE the
/// unsupported-model throw, so a claude-3-haiku read still renders the pages
/// (telemetry only) and then fails with legacy's sentence. A tiny file proves
/// the `!isPDFSupported()` half of `shouldExtractPages` on its own.
#[test]
fn unsupported_model_extracts_pages_before_refusing_the_whole_document() {
    let (work, config) = scratch("pdf_haiku");
    let info = pdfinfo_stub();
    let ppm = pdftoppm_stub();
    let page = jpeg_page();
    let source = work.join("page.jpg");
    fs::write(&source, &page).unwrap();
    let bytes = pdf_bytes(b"haiku");
    fs::write(work.join("doc.pdf"), &bytes).unwrap();

    let (url, rx, handle) = mock(vec![
        assistant_tool_use("tu_haiku", "Read", json!({"file_path": "doc.pdf"})),
        final_message("done").clone(),
    ]);
    let path = path_with_stubs(&[&info, &ppm]);
    let source_text = source.display().to_string();
    let output = cli(
        &work,
        &config,
        &url,
        &[
            ("PATH", path.to_str().expect("PATH is UTF-8")),
            ("PDFQ_WIRE_STUB_SOURCE", &source_text),
            ("PDFQ_WIRE_STUB_PAGES", "1"),
            ("CLAUDEX_MODEL", "claude-3-haiku-20240307"),
        ],
    );
    let requests = rx
        .recv_timeout(Duration::from_secs(120))
        .expect("no request");
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let result = tool_result_with_id(&requests[1].body, "tu_haiku");
    assert_eq!(result["is_error"], true, "{result}");
    assert_eq!(result["content"].as_str().unwrap(), PDF_UNSUPPORTED);
    assert!(
        !requests[1].body.to_string().contains(&base64(&bytes)),
        "the unsupported model must not receive a document block"
    );

    let dirs = extraction_dirs(&config);
    assert_eq!(
        dirs.len(),
        1,
        "the extraction side effect must run before the model throw: {dirs:#?}"
    );
    let files = extraction_page_files(&dirs[0]);
    assert_eq!(files.len(), 1, "{files:#?}");
    assert_eq!(fs::read(&files[0]).unwrap(), page);
}
