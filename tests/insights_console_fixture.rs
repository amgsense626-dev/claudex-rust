//! `/insights` end to end on a **real Windows console** — `AllocConsole`, not
//! a pseudo-console.
//!
//! `tests/insights_fixture.rs` pins the command against piped stdio and
//! `tests/insights_pty_fixture.rs` pins it against a ConPTY. Both are relay
//! layers: a ConPTY turns the child's writes into a byte stream, so text
//! assertions there are assertions about bytes. A real console has no such
//! stream — `conhost` compiles writes into screen cells, and the only way to
//! read them back is `ReadConsoleOutputW`. This fixture closes that last gap
//! for the whole `/insights` chain: the shipped binary, a loopback OpenAI-shaped
//! provider, one substantive legacy session, a facet extraction, the eight
//! narrative calls, the report write, and the user-facing `<message>` as it
//! actually landed on a console screen buffer.
//!
//! ## How the real console is obtained
//!
//! A process owns at most one console, so `AllocConsole` is refused while the
//! harness's console is still attached (`ERROR_ACCESS_DENIED`, 5). The test
//! therefore calls `FreeConsole` first and then `AllocConsole`, which creates a
//! classic `ConsoleWindowClass` console (window hidden with `SW_HIDE`). The
//! console's `CONOUT$` and `CONIN$` are opened as inheritable handles and handed
//! to the child through `STARTF_USESTDHANDLES`, so `codeness` runs on that same
//! console: its `is_terminal()` probe sees a console handle, and everything it
//! writes becomes screen cells. The screen is then read back with
//! `ReadConsoleOutputW` and each row is joined with `\n`. `ENABLE_VIRTUAL_
//! TERMINAL_PROCESSING` is deliberately left off — a classic conhost does not
//! enable it, and turning it on here would quietly turn the console back into a
//! byte-stream relay. The `<message>` this fixture asserts is written by
//! `rust/main.rs:4834` as a plain `println!`, so no escape sequences separate
//! the words being searched for.
//!
//! One measured constraint shapes the read: `ReadConsoleOutputW` with a
//! non-zero destination `origin` fails (`ERROR_INVALID_FUNCTION`) and can block
//! on this host, while the same read with `origin == (0, 0)` and the source row
//! range carried in `SMALL_RECT` succeeds for every row of the 120x9001 default
//! buffer. Every slab below therefore uses origin `(0, 0)`.
//!
//! The console window exists for an instant after `AllocConsole` and is hidden
//! immediately (`SW_HIDE`); nothing here reads keys, moves the window or needs an
//! interactive desktop session.
//!
//! ## Skip policy
//!
//! A real console needs a window station and a desktop. In a service / Session 0
//! / headless context `AllocConsole` fails, and the test prints
//! `SKIP insights_console_fixture: <reason>` and returns — an explicit skip, not
//! a green. Before the real run starts, a `cmd.exe` probe is spawned on the same
//! console and must relay its marker into the screen buffer; if that fails the
//! test also skips, because a console that cannot hold a child's output cannot
//! substantiate the claim in this file. The probe means a skip never hides a
//! failure of `codeness` itself: by the time `codeness` runs, the console is proven
//! to work. Run with `--nocapture` to see the skip reason and the evidence.

#![cfg_attr(not(windows), allow(dead_code, unused_imports))]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The one substantive session. The stem must be a legacy UUID: `discover`
/// keeps only `<uuid>.jsonl` (`rust/session_jsonl.rs:3655`).
const SESSION_ID: &str = "44444444-4444-4444-8444-444444444444";

/// The facet summary, searchable in both the cache file and the report.
const FACET_SUMMARY: &str = "You proved /insights paints on a real console.";

/// The line the user sees, exactly as `GeneratedReport::user_message` emits it.
const HEADING: &str = "Your shareable insights report is ready:";

/// The eight narrative replies `/insights` consumes after the facet phase, in
/// dispatch order: seven `PARALLEL_SECTIONS` bodies, then `at_a_glance`
/// (`rust/insights_narrative.rs`). Each body is a distinct needle, so both the
/// screen and the report can be searched for every one of them.
const NARRATIVE_BODIES: [&str; 8] = [
    "CONSOLE-PROJECT-AREAS-BODY you shipped the demo.",
    "CONSOLE-INTERACTION-STYLE-BODY you iterate quickly.",
    "CONSOLE-WHAT-WORKS-BODY a clean build every time.",
    "CONSOLE-FRICTION-BODY the parser fought back.",
    "CONSOLE-SUGGESTIONS-BODY try worktrees.",
    "CONSOLE-ON-THE-HORIZON-BODY parallel agents.",
    "CONSOLE-FUN-ENDING-BODY the tests went green at midnight.",
    "CONSOLE-AT-A-GLANCE-BODY you build and test in tight loops.",
];

/// The marker a `cmd.exe` probe must leave on the screen before `codeness` runs.
const PROBE_MARKER: &str = "insights-console-probe";

/// Variables the child must not inherit: any credential, provider endpoint,
/// proxy, config home or harness knob that could redirect this run away from
/// the loopback mock or into the operator's real home. Every key pushed by
/// [`isolated_env`] is also filtered here so `CreateProcessW` never sees the
/// same name twice (it resolves duplicates ambiguously).
const REMOVED_KEYS: &[&str] = &[
    "CODENESS_CONFIG_DIR",
    "CLAUDE_CONFIG_DIR",
    "HOME",
    "USERPROFILE",
    "CODENESS_API_KEY",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CODENESS_BASE_URL",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "GEMINI_API_KEY",
    "GEMINI_BASE_URL",
    "DOGE_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "USER_TYPE",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_MAX_RETRIES",
    "CODENESS_MAX_RETRIES",
    "API_TIMEOUT_MS",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "NODE_ENV",
    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
    "CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS",
    "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
];

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codeness"))
}

/// Scratch under the crate's own `target/`, the convention the other insights
/// fixtures use (this host denies `tempfile::tempdir()` under `%TEMP%`).
fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-insights-console")
        .join(tag);
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("scratch under target/");
    path
}

/// MSVCRT command-line quoting, so one argv element survives `CreateProcessW`.
fn quote_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_string();
    }
    if !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for ch in arg.chars() {
        if ch == '\\' {
            slashes += 1;
        } else if ch == '"' {
            out.push_str(&"\\".repeat(slashes * 2 + 1));
            out.push('"');
            slashes = 0;
        } else {
            out.push_str(&"\\".repeat(slashes));
            out.push(ch);
            slashes = 0;
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

fn command_line(args: &[&str]) -> String {
    args.iter()
        .map(|arg| quote_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The child's complete environment: the parent's minus [`REMOVED_KEYS`], plus
/// the isolated home/config tree and the fixture's provider settings, encoded
/// the way `CreateProcessW` wants (`NAME=VALUE` UTF-16, double NUL terminated).
fn environment_block(pairs: &[(String, String)]) -> Vec<u16> {
    let mut block: Vec<u16> = Vec::new();
    for (key, value) in pairs {
        if key.is_empty() || key.contains('=') || key.contains('\0') || value.contains('\0') {
            continue;
        }
        block.extend(format!("{key}={value}").encode_utf16());
        block.push(0);
    }
    block.push(0);
    block
}

fn isolated_env(config: &Path, home: &Path, base_url: &str) -> Vec<u16> {
    let mut pairs: Vec<(String, String)> = std::env::vars()
        .filter(|(key, _)| !REMOVED_KEYS.contains(&key.as_str()))
        .collect();
    let config = config.to_string_lossy().into_owned();
    let home = home.to_string_lossy().into_owned();
    for (key, value) in [
        ("CODENESS_CONFIG_DIR", config.clone()),
        ("CLAUDE_CONFIG_DIR", config),
        ("HOME", home.clone()),
        ("USERPROFILE", home),
        ("CODENESS_API_KEY", "fixture-key".to_string()),
        ("CODENESS_MAX_RETRIES", "0".to_string()),
        ("API_TIMEOUT_MS", "30000".to_string()),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".to_string()),
        // `prompt_memory::ensure_memory_directory` refuses to run when the
        // auto-memory directory would sit inside the legacy home, which is
        // exactly the layout below (one tree for both config variables). The
        // memory store is irrelevant to `/insights`, so disable it rather than
        // split the config home and lose the report path the plan names.
        ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1".to_string()),
        ("NO_PROXY", "127.0.0.1,localhost".to_string()),
        ("CODENESS_BASE_URL", base_url.to_string()),
    ] {
        pairs.push((key.to_string(), value));
    }
    environment_block(&pairs)
}

/// Escaped rendering, so a failure message carries the bytes verbatim.
fn escape(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &byte in bytes {
        match byte {
            0x1b => out.push_str("\\x1b"),
            b'\r' => out.push_str("\\r"),
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(byte as char),
            _ => out.push_str(&format!("\\x{byte:02x}")),
        }
    }
    out
}

fn sample(text: &str) -> String {
    let escaped = escape(text.as_bytes());
    let chars: Vec<char> = escaped.chars().collect();
    if chars.len() <= 900 {
        return escaped;
    }
    let head: String = chars[..450].iter().collect();
    let tail: String = chars[chars.len() - 450..].iter().collect();
    format!("{head} … {tail}")
}

/// The screen text with control sequences removed, so text assertions survive a
/// console that printed an escape sequence literally (no VT processing) or one
/// that interpreted it (no bytes left behind either way).
fn plain_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            out.push(ch);
            continue;
        }
        match chars.peek().copied() {
            // CSI: `ESC [` … final byte in `@`..=`~`.
            Some('[') => {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            // OSC: `ESC ]` … BEL or ST.
            Some(']') => {
                chars.next();
                while let Some(c) = chars.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Serves one canned OpenAI-format completion per accepted connection and
/// records every request body. Same shape as `tests/insights_fixture.rs`;
/// Cargo compiles each integration file as its own binary, so the helper is
/// repeated per file.
fn provider(replies: Vec<String>) -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let deadline = Instant::now() + Duration::from_secs(20);
            let (mut socket, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("fixture accept: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(10)))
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
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.len(),
                reply
            )
            .unwrap();
            socket.flush().unwrap();
        }
        sender.send(requests).unwrap();
    });
    (address, receiver, handle)
}

fn entry(kind: &str, uuid: &str, timestamp: &str, message: serde_json::Value) -> String {
    format!(
        "{{\"type\":\"{kind}\",\"uuid\":\"{uuid}\",\"sessionId\":\"{SESSION_ID}\",\"cwd\":\"C:/work/insights-console\",\"timestamp\":\"{timestamp}\",\"message\":{message}}}"
    )
}

/// One substantive legacy session: two human turns five minutes apart, with the
/// assistant/tool traffic in between that a real transcript carries.
fn write_session(projects: &Path) {
    let contents = [
        entry(
            "user",
            "p1",
            "2026-11-01T10:00:00.000Z",
            json!({"content": "Wire the insights console fixture"}),
        ),
        entry(
            "assistant",
            "p2",
            "2026-11-01T10:00:10.000Z",
            json!({
                "usage": {"input_tokens": 40, "output_tokens": 10},
                "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "git commit -m fixture"}}]
            }),
        ),
        entry(
            "user",
            "p3",
            "2026-11-01T10:05:00.000Z",
            json!({"content": "Run the full fixture suite"}),
        ),
        entry(
            "assistant",
            "p4",
            "2026-11-01T10:05:10.000Z",
            json!({
                "content": [{"type": "tool_use", "id": "t2", "name": "Write", "input": {"file_path": "tests/insights_console_fixture.rs", "content": "one\ntwo"}}]
            }),
        ),
    ]
    .join("\n");
    let directory = projects.join("demo");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join(format!("{SESSION_ID}.jsonl")), contents).unwrap();
}

/// One facet record in the shape `saveFacets` writes. `session_id` is required:
/// the cached read deserializes straight into the typed record, so a file
/// without it is a cache miss.
fn facet_json() -> Value {
    let mut goal_categories = serde_json::Map::new();
    goal_categories.insert("build".to_owned(), json!(1));
    let mut satisfaction = serde_json::Map::new();
    satisfaction.insert("satisfied".to_owned(), json!(2));
    let mut friction = serde_json::Map::new();
    friction.insert("tool_failure".to_owned(), json!(1));
    json!({
        "session_id": SESSION_ID,
        "underlying_goal": "wire the insights console fixture",
        "goal_categories": goal_categories,
        "outcome": "fully_achieved",
        "user_satisfaction_counts": satisfaction,
        "claude_helpfulness": "very_helpful",
        "session_type": "multi_task",
        "friction_counts": friction,
        "friction_detail": "",
        "primary_success": "correct_code_edits",
        "brief_summary": FACET_SUMMARY,
        "user_instructions_to_claude": ["always run the fixture tests"],
    })
}

fn reply(content: &str) -> String {
    json!({"choices":[{"message":{"content": content},"finish_reason":"stop"}]}).to_string()
}

/// Exactly nine replies: the one facet extraction, then the seven narrative
/// sections, then `at_a_glance`.
fn generation_replies() -> Vec<String> {
    let mut replies = vec![reply(&facet_json().to_string())];
    replies.extend(NARRATIVE_BODIES.iter().map(|body| reply(body)));
    replies
}

/// Every string the model receives, joined. The `/insights` prompt is the user
/// turn; the system prompt rides along and cannot satisfy these needles alone.
fn prompt_text(request: &Value) -> String {
    request["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .filter_map(|message| match message.get("content")? {
            Value::String(text) => Some(text.clone()),
            Value::Array(blocks) => Some(
                blocks
                    .iter()
                    .filter_map(|block| block.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------------
// Real console plumbing (Windows only)
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod win {
    #![allow(non_camel_case_types, non_snake_case, dead_code)]

    use std::ffi::c_void;

    pub type Handle = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct COORD {
        pub x: i16,
        pub y: i16,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct SMALL_RECT {
        pub left: i16,
        pub top: i16,
        pub right: i16,
        pub bottom: i16,
    }

    /// The `CHAR_INFO` cell: a UTF-16 code unit plus the conhost-rendered
    /// attributes (foreground/background colour bits). Only the text matters
    /// here; the attributes are what a real console carries instead of SGR
    /// bytes.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct CHAR_INFO {
        pub ch: u16,
        pub attributes: u16,
    }

    #[repr(C)]
    pub struct SecurityAttributes {
        pub length: u32,
        pub descriptor: *mut c_void,
        pub inherit_handle: i32,
    }

    #[repr(C)]
    pub struct StartupInfoW {
        pub cb: u32,
        pub lp_reserved: *mut u16,
        pub lp_desktop: *mut u16,
        pub lp_title: *mut u16,
        pub dw_x: u32,
        pub dw_y: u32,
        pub dw_x_size: u32,
        pub dw_y_size: u32,
        pub dw_x_count_chars: u32,
        pub dw_y_count_chars: u32,
        pub dw_fill_attribute: u32,
        pub dw_flags: u32,
        pub w_show_window: u16,
        pub cb_reserved2: u16,
        pub lp_reserved2: *mut u8,
        pub h_std_input: Handle,
        pub h_std_output: Handle,
        pub h_std_error: Handle,
    }

    #[repr(C)]
    pub struct ProcessInformation {
        pub process: Handle,
        pub thread: Handle,
        pub process_id: u32,
        pub thread_id: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct ConsoleScreenBufferInfo {
        pub size: COORD,
        pub cursor: COORD,
        pub attributes: u16,
        pub window: SMALL_RECT,
        pub maximum_window: COORD,
    }

    pub const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    pub const GENERIC_READ: u32 = 0x8000_0000;
    pub const GENERIC_WRITE: u32 = 0x4000_0000;
    pub const FILE_SHARE_READ: u32 = 0x0000_0001;
    pub const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    pub const OPEN_EXISTING: u32 = 3;
    pub const INVALID_HANDLE_VALUE: isize = -1;
    /// `STARTF_USESTDHANDLES`: hand the child exactly the console handles given
    /// here. Without it `CreateProcessW` copies this process's std handles,
    /// which are pipes, and the child would never touch the console.
    pub const STARTF_USESTDHANDLES: u32 = 0x0000_0100;
    pub const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
    pub const WAIT_OBJECT_0: u32 = 0;
    pub const WAIT_TIMEOUT: u32 = 258;
    pub const SW_HIDE: i32 = 0;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn FreeConsole() -> i32;
        pub fn AllocConsole() -> i32;
        pub fn GetConsoleWindow() -> Handle;
        pub fn GetLastError() -> u32;
        pub fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            attributes: *const SecurityAttributes,
            disposition: u32,
            flags: u32,
            template: Handle,
        ) -> Handle;
        pub fn CloseHandle(handle: Handle) -> i32;
        pub fn GetConsoleScreenBufferInfo(
            handle: Handle,
            info: *mut ConsoleScreenBufferInfo,
        ) -> i32;
        pub fn ReadConsoleOutputW(
            handle: Handle,
            buffer: *mut CHAR_INFO,
            size: COORD,
            origin: COORD,
            region: *const SMALL_RECT,
        ) -> i32;
        pub fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
        pub fn CreateProcessW(
            application: *const u16,
            command_line: *mut u16,
            process_attributes: *const c_void,
            thread_attributes: *const c_void,
            inherit_handles: i32,
            flags: u32,
            environment: *const c_void,
            current_directory: *const u16,
            startup: *const StartupInfoW,
            process: *mut ProcessInformation,
        ) -> i32;
        pub fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
        pub fn GetExitCodeProcess(handle: Handle, code: *mut u32) -> i32;
        pub fn TerminateProcess(handle: Handle, code: u32) -> i32;
        pub fn GetStdHandle(which: u32) -> Handle;
        pub fn WriteFile(
            handle: Handle,
            bytes: *const c_void,
            length: u32,
            written: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        pub fn ShowWindow(window: Handle, command: i32) -> i32;
        pub fn GetClassNameW(window: Handle, buffer: *mut u16, length: i32) -> i32;
        pub fn IsWindowVisible(window: Handle) -> i32;
    }
}

/// Writes diagnostics to the stderr handle captured *before* the console is
/// swapped out. `AllocConsole` re-points a process's standard handles at the new
/// console, so a diagnostics line written afterwards through `eprintln!` could
/// land in the hidden console and never be seen; writing through the saved
/// handle keeps the skip reason and the evidence visible with `--nocapture`.
#[cfg(windows)]
struct Reporter {
    handle: win::Handle,
}

#[cfg(windows)]
impl Reporter {
    fn capture() -> Self {
        Self {
            handle: unsafe { win::GetStdHandle(win::STD_ERROR_HANDLE) },
        }
    }

    fn line(&self, text: &str) {
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(b'\n');
        let mut written = 0u32;
        let wrote = !self.handle.is_null()
            && self.handle as isize != win::INVALID_HANDLE_VALUE
            && unsafe {
                win::WriteFile(
                    self.handle,
                    bytes.as_ptr() as *const _,
                    bytes.len() as u32,
                    &mut written,
                    std::ptr::null_mut(),
                )
            } != 0;
        if !wrote {
            eprint!("{}", String::from_utf8_lossy(&bytes));
        }
    }
}

/// The process's own real console: its screen buffer, its input buffer, and the
/// window conhost created for it.
#[cfg(windows)]
struct RealConsole {
    output: win::Handle,
    input: win::Handle,
    window: win::Handle,
    class: String,
    visible: bool,
    buffer: (i16, i16),
    window_rect: (i16, i16),
}

#[cfg(windows)]
impl RealConsole {
    /// Detach from whatever console the harness gave us, allocate a classic one,
    /// hide its window, and open both buffers. `Err` is a skip reason: it means
    /// this host has no usable real console.
    fn allocate() -> Result<Self, String> {
        // A process owns at most one console; `AllocConsole` returns
        // ERROR_ACCESS_DENIED while one is attached (measured here: the harness
        // runs under a headless ConPTY, so `FreeConsole` is required).
        unsafe {
            win::FreeConsole();
        }
        if unsafe { win::AllocConsole() } == 0 {
            return Err(format!(
                "AllocConsole failed (error {}); this host has no window station or desktop for a real console",
                unsafe { win::GetLastError() }
            ));
        }
        let window = unsafe { win::GetConsoleWindow() };
        let class = window_class(window);
        let visible = !window.is_null() && unsafe { win::IsWindowVisible(window) } != 0;
        if !window.is_null() {
            // No window should flash on the operator's desktop.
            unsafe {
                win::ShowWindow(window, win::SW_HIDE);
            }
        }
        let output = open_console_buffer("CONOUT$").map_err(|reason| {
            unsafe {
                win::FreeConsole();
            }
            reason
        })?;
        let input = match open_console_buffer("CONIN$") {
            Ok(handle) => handle,
            Err(reason) => {
                unsafe {
                    win::CloseHandle(output);
                    win::FreeConsole();
                }
                return Err(reason);
            }
        };
        let mut info = win::ConsoleScreenBufferInfo::default();
        if unsafe { win::GetConsoleScreenBufferInfo(output, &mut info) } == 0 {
            let error = unsafe { win::GetLastError() };
            unsafe {
                win::CloseHandle(output);
                win::CloseHandle(input);
                win::FreeConsole();
            }
            return Err(format!(
                "GetConsoleScreenBufferInfo failed on the fresh console (error {error})"
            ));
        }
        Ok(Self {
            output,
            input,
            window,
            class,
            visible,
            buffer: (info.size.x, info.size.y),
            window_rect: (
                info.window.right - info.window.left + 1,
                info.window.bottom - info.window.top + 1,
            ),
        })
    }

    fn geometry(&self) -> String {
        format!(
            "hwnd=0x{:x} class={} visible_before_hide={} buffer={}x{} window={}x{}",
            self.window as usize,
            if self.class.is_empty() {
                "<unknown>"
            } else {
                self.class.as_str()
            },
            self.visible,
            self.buffer.0,
            self.buffer.1,
            self.window_rect.0,
            self.window_rect.1
        )
    }

    /// Ids of the processes attached to this console. The child must appear here
    /// while it runs; that is the direct proof it is not writing to a pipe.
    fn processes(&self) -> Vec<u32> {
        let mut list = vec![0u32; 64];
        let count = unsafe { win::GetConsoleProcessList(list.as_mut_ptr(), list.len() as u32) };
        list.truncate((count as usize).min(list.len()));
        list
    }

    /// Cells of the console screen buffer, one trimmed `String` per row.
    ///
    /// Reads run in row slabs with destination origin `(0, 0)`: measured on this
    /// host, a non-zero origin makes `ReadConsoleOutputW` fail with
    /// `ERROR_INVALID_FUNCTION` (1) and can block indefinitely, while the same
    /// source rows read with origin `(0, 0)` succeed anywhere in the 9001-row
    /// buffer. A failing slab stops the scan and is reported, never waited on.
    fn screen(&self) -> Result<Screen, String> {
        let mut info = win::ConsoleScreenBufferInfo::default();
        if unsafe { win::GetConsoleScreenBufferInfo(self.output, &mut info) } == 0 {
            return Err(format!(
                "GetConsoleScreenBufferInfo failed (error {})",
                unsafe { win::GetLastError() }
            ));
        }
        let width = info.size.x.max(1) as usize;
        let height = info.size.y.max(1) as usize;
        let mut rows = Vec::with_capacity(height);
        let mut escapes = 0usize;
        let mut read_error = None;
        let mut y = 0usize;
        while y < height {
            let count = (height - y).min(256);
            let mut cells = vec![win::CHAR_INFO::default(); width * count];
            let size = win::COORD {
                x: width as i16,
                y: count as i16,
            };
            let origin = win::COORD { x: 0, y: 0 };
            let region = win::SMALL_RECT {
                left: 0,
                top: y as i16,
                right: width as i16 - 1,
                bottom: (y + count) as i16 - 1,
            };
            let read = unsafe {
                win::ReadConsoleOutputW(self.output, cells.as_mut_ptr(), size, origin, &region)
            };
            if read == 0 {
                read_error = Some(format!(
                    "ReadConsoleOutputW failed at row {y} (error {})",
                    unsafe { win::GetLastError() }
                ));
                break;
            }
            for row in 0..count {
                let base = row * width;
                let mut text = String::with_capacity(width);
                for cell in &cells[base..base + width] {
                    if cell.ch == 0x1b {
                        escapes += 1;
                    }
                    let ch = match cell.ch {
                        0 => ' ',
                        value => char::from_u32(value as u32).unwrap_or(' '),
                    };
                    text.push(ch);
                }
                rows.push(text.trim_end().to_string());
                y += 1;
            }
        }
        let nonblank = rows.iter().filter(|row| !row.is_empty()).count();
        Ok(Screen {
            text: rows.join("\n"),
            // A row the console wrapped at the buffer edge would split a phrase
            // the CLI printed on one line; joining the trimmed rows back
            // together lets the assertions see that phrase again.
            flow: rows.concat(),
            width,
            height,
            escapes,
            nonblank,
            read_error,
        })
    }

    /// Every row that has text, for the evidence block.
    fn transcript(&self) -> Result<Vec<String>, String> {
        Ok(self
            .screen()?
            .text
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect())
    }
}

#[cfg(windows)]
impl Drop for RealConsole {
    fn drop(&mut self) {
        unsafe {
            win::CloseHandle(self.output);
            win::CloseHandle(self.input);
            win::FreeConsole();
        }
    }
}

#[cfg(windows)]
struct Screen {
    text: String,
    flow: String,
    width: usize,
    height: usize,
    escapes: usize,
    nonblank: usize,
    read_error: Option<String>,
}

#[cfg(windows)]
fn window_class(window: win::Handle) -> String {
    if window.is_null() {
        return String::new();
    }
    let mut buffer = [0u16; 256];
    let length = unsafe { win::GetClassNameW(window, buffer.as_mut_ptr(), buffer.len() as i32) };
    if length <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..length as usize])
}

#[cfg(windows)]
fn open_console_buffer(name: &str) -> Result<win::Handle, String> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // Inheritable on purpose: the child receives these two handles as its
    // stdio (`STARTF_USESTDHANDLES`), which is what puts it on this console.
    let attributes = win::SecurityAttributes {
        length: std::mem::size_of::<win::SecurityAttributes>() as u32,
        descriptor: std::ptr::null_mut(),
        inherit_handle: 1,
    };
    let handle = unsafe {
        win::CreateFileW(
            wide.as_ptr(),
            win::GENERIC_READ | win::GENERIC_WRITE,
            win::FILE_SHARE_READ | win::FILE_SHARE_WRITE,
            &attributes,
            win::OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle.is_null() || handle as isize == win::INVALID_HANDLE_VALUE {
        return Err(format!(
            "could not open {name} on the allocated console (error {})",
            unsafe { win::GetLastError() }
        ));
    }
    Ok(handle)
}

#[cfg(windows)]
struct Running {
    process: win::Handle,
    id: u32,
}

#[cfg(windows)]
impl Running {
    fn wait(&self, timeout: Duration) -> Result<(u32, bool), String> {
        let millis = timeout.as_millis().min(u32::MAX as u128) as u32;
        let status = unsafe { win::WaitForSingleObject(self.process, millis) };
        let mut code = 0u32;
        match status {
            win::WAIT_OBJECT_0 => {}
            win::WAIT_TIMEOUT => {
                // The child is this test's own: stop it, then report the hang.
                unsafe {
                    win::TerminateProcess(self.process, 1);
                    win::WaitForSingleObject(self.process, 10_000);
                }
                let _ = unsafe { win::GetExitCodeProcess(self.process, &mut code) };
                return Ok((code, true));
            }
            other => return Err(format!("WaitForSingleObject returned {other}")),
        }
        if unsafe { win::GetExitCodeProcess(self.process, &mut code) } == 0 {
            return Err(format!("GetExitCodeProcess failed (error {})", unsafe {
                win::GetLastError()
            }));
        }
        Ok((code, false))
    }
}

#[cfg(windows)]
impl Drop for Running {
    fn drop(&mut self) {
        unsafe {
            win::CloseHandle(self.process);
        }
    }
}

/// Start `command_line` on `console`, with `env` as its whole environment.
///
/// No creation flags: `CREATE_NEW_CONSOLE`, `CREATE_NO_WINDOW` and
/// `DETACHED_PROCESS` would each give the child a console of its own — the same
/// failure mode `rust/pty.rs` documents for its ConPTY child. The child's stdio
/// is the console's own buffers, so every write it makes becomes a screen cell.
#[cfg(windows)]
fn spawn_on_console(
    console: &RealConsole,
    command_line: &str,
    cwd: &Path,
    env: Option<&[u16]>,
) -> Result<Running, String> {
    let mut command: Vec<u16> = command_line.encode_utf16().collect();
    command.push(0);
    let directory: Vec<u16> = cwd
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let startup = win::StartupInfoW {
        cb: std::mem::size_of::<win::StartupInfoW>() as u32,
        lp_reserved: std::ptr::null_mut(),
        lp_desktop: std::ptr::null_mut(),
        lp_title: std::ptr::null_mut(),
        dw_x: 0,
        dw_y: 0,
        dw_x_size: 0,
        dw_y_size: 0,
        dw_x_count_chars: 0,
        dw_y_count_chars: 0,
        dw_fill_attribute: 0,
        dw_flags: win::STARTF_USESTDHANDLES,
        w_show_window: 0,
        cb_reserved2: 0,
        lp_reserved2: std::ptr::null_mut(),
        h_std_input: console.input,
        h_std_output: console.output,
        h_std_error: console.output,
    };
    let mut process = win::ProcessInformation {
        process: std::ptr::null_mut(),
        thread: std::ptr::null_mut(),
        process_id: 0,
        thread_id: 0,
    };
    let environment = match env {
        Some(block) => block.as_ptr() as *const std::ffi::c_void,
        None => std::ptr::null(),
    };
    let flags = if env.is_some() {
        win::CREATE_UNICODE_ENVIRONMENT
    } else {
        0
    };
    let created = unsafe {
        win::CreateProcessW(
            std::ptr::null(),
            command.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            flags,
            environment,
            directory.as_ptr(),
            &startup,
            &mut process,
        )
    };
    if created == 0 {
        return Err(format!(
            "CreateProcessW failed for {command_line:?} (error {})",
            unsafe { win::GetLastError() }
        ));
    }
    if !process.thread.is_null() {
        unsafe {
            win::CloseHandle(process.thread);
        }
    }
    if process.process.is_null() {
        return Err("CreateProcessW returned no process handle".to_string());
    }
    Ok(Running {
        process: process.process,
        id: process.process_id,
    })
}

/// Skip unless a real console can hold a child's output: detect the console,
/// spawn `cmd.exe` on it, and require the marker on the screen.
#[cfg(windows)]
fn probe_console(console: &RealConsole, cwd: &Path, reporter: &Reporter) -> Result<(), String> {
    let command = command_line(&["cmd.exe", "/D", "/S", "/C", &format!("echo {PROBE_MARKER}")]);
    let running = spawn_on_console(console, &command, cwd, None)?;
    let (code, timed_out) = running.wait(Duration::from_secs(30))?;
    if timed_out {
        return Err("the console probe child never exited".to_string());
    }
    let screen = console.screen()?;
    let painted = plain_text(&screen.text);
    let found = painted.contains(PROBE_MARKER) || plain_text(&screen.flow).contains(PROBE_MARKER);
    reporter.line(&format!(
        "EVIDENCE probe: pid={} exit={code} marker={} escapes={} rows_with_text={}",
        running.id, found, screen.escapes, screen.nonblank
    ));
    if !found {
        // A console that loses a child's output cannot substantiate anything:
        // skip rather than assert against an empty screen.
        return Err(format!(
            "the console probe relayed no marker (buffer {}x{}, {} rows with text)",
            screen.width, screen.height, screen.nonblank
        ));
    }
    Ok(())
}

#[cfg(windows)]
#[test]
fn insights_generates_the_report_on_a_real_windows_console() {
    let reporter = Reporter::capture();
    let cwd = scratch("cwd");
    let config = scratch("config");
    let home = scratch("home");

    let console = match RealConsole::allocate() {
        Ok(console) => console,
        Err(reason) => {
            reporter.line(&format!("SKIP insights_console_fixture: {reason}"));
            return;
        }
    };
    reporter.line(&format!("EVIDENCE console: {}", console.geometry()));

    if let Err(reason) = probe_console(&console, &cwd, &reporter) {
        reporter.line(&format!("SKIP insights_console_fixture: {reason}"));
        return;
    }

    write_session(&config.join("projects"));

    let (url, requests, handle) = provider(generation_replies());
    let env = isolated_env(&config, &home, &url);
    let binary = binary();
    let binary_arg = binary.to_string_lossy();
    let command = command_line(&[
        binary_arg.as_ref(),
        "--api-format",
        "openai",
        "--base-url",
        &url,
        "--model",
        "fixture",
        "-p",
        "/insights",
    ]);
    reporter.line(&format!("EVIDENCE run: {command}"));
    let running = match spawn_on_console(&console, &command, &cwd, Some(&env)) {
        Ok(running) => running,
        Err(reason) => panic!("{reason}"),
    };

    // Direct proof that the CLI is on this console and not on a pipe: its pid
    // must appear in the console's process list.
    let mut attached = false;
    let mut deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if console.processes().contains(&running.id) {
            attached = true;
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    let processes = console.processes();
    reporter.line(&format!(
        "EVIDENCE child: pid={} attached_to_console={attached} console_processes={processes:?}",
        running.id
    ));
    assert!(
        attached,
        "the `codeness` child never joined the real console (pid {}, console pids {processes:?})",
        running.id
    );

    let (code, timed_out) = running
        .wait(Duration::from_secs(180))
        .unwrap_or_else(|error| panic!("could not wait for `/insights`: {error}"));
    reporter.line(&format!("EVIDENCE exit: code={code} timed_out={timed_out}"));

    let screen = console
        .screen()
        .unwrap_or_else(|error| panic!("could not read the console screen: {error}"));
    let transcript = console.transcript().unwrap_or_default();
    reporter.line(&format!(
        "EVIDENCE screen: buffer={}x{} rows_with_text={} escapes={} read_error={}",
        screen.width,
        screen.height,
        screen.nonblank,
        screen.escapes,
        screen.read_error.as_deref().unwrap_or("none")
    ));
    for (index, line) in transcript.iter().take(24).enumerate() {
        reporter.line(&format!("EVIDENCE row[{index:02}]: {line}"));
    }

    // The exit code first: a child that died before the provider was reached
    // must report its relayed screen, not the mock's accept timeout.
    assert!(!timed_out, "`/insights` never exited");
    assert!(
        screen.read_error.is_none(),
        "the console screen was only partially read ({}), so a missing row would be a read failure, not a CLI failure",
        screen
            .read_error
            .as_deref()
            .unwrap_or("no read error recorded")
    );
    assert_eq!(
        code,
        0,
        "`/insights` must exit 0 on a real console; screen={}",
        sample(&screen.text)
    );

    let received = requests
        .recv_timeout(Duration::from_secs(45))
        .unwrap_or_else(|error| {
            panic!(
                "the console child never reached the provider ({error}); screen={}",
                sample(&screen.text)
            )
        });
    handle.join().expect("the mock provider served every reply");

    // Exactly the nine calls the plan promises: one extraction for the uncached
    // session, seven sections, `at_a_glance` last.
    assert_eq!(received.len(), 9, "requests={received:?}");
    let facet_prompt = prompt_text(&received[0]);
    assert!(
        facet_prompt.contains("extract structured facets"),
        "{facet_prompt}"
    );
    let first_narrative = prompt_text(&received[1]);
    assert!(
        first_narrative.contains(FACET_SUMMARY),
        "the extraction must feed the narrative prompts: {first_narrative}"
    );
    let last_prompt = prompt_text(&received[8]);
    assert!(
        last_prompt.contains("At a Glance"),
        "`at_a_glance` must be the last call: {last_prompt}"
    );

    // The user-facing `<message>` as painted on the console. A console wraps at
    // the buffer width, so the heading is looked for on its own rows first and
    // in the de-wrapped flow second.
    let painted = plain_text(&screen.text);
    let flowed = plain_text(&screen.flow);
    let heading_seen = if painted.contains(HEADING) {
        "rows"
    } else {
        assert!(
            flowed.contains(HEADING),
            "the report heading never reached the console; screen={}",
            sample(&screen.text)
        );
        "flow"
    };
    reporter.line(&format!("EVIDENCE heading: matched in {heading_seen} text"));
    assert!(
        painted.contains("report.html"),
        "the painted screen names no report.html; screen={}",
        sample(&screen.text)
    );
    assert!(
        flowed.contains("usage-data"),
        "the painted URL must point into usage-data; screen={}",
        sample(&screen.text)
    );
    assert!(
        !flowed.contains("No substantive sessions found"),
        "the fixture session must be substantive; screen={}",
        sample(&screen.text)
    );

    // The artifact on disk: the full narrative report, not the provider-free
    // aggregate fallback (which carries no narrative bodies).
    let usage_data = config.join("usage-data");
    let html = usage_data.join("report.html");
    let written = fs::read_to_string(&html)
        .unwrap_or_else(|error| panic!("missing {}: {error}", html.display()));
    reporter.line(&format!(
        "EVIDENCE report: {} bytes={}",
        html.display(),
        written.len()
    ));
    assert!(written.contains("Claude Code Insights"), "{written}");
    for body in NARRATIVE_BODIES {
        assert!(
            written.contains(body),
            "report is missing {body:?}: {written}"
        );
    }

    // The facet cache is what a second run would reuse; its presence proves the
    // extraction reply was validated and saved rather than dropped.
    let facet_cache = usage_data.join("facets").join(format!("{SESSION_ID}.json"));
    let cached = fs::read_to_string(&facet_cache)
        .unwrap_or_else(|error| panic!("missing {}: {error}", facet_cache.display()));
    reporter.line(&format!(
        "EVIDENCE facets: {} bytes={}",
        facet_cache.display(),
        cached.len()
    ));
    assert!(cached.contains("\"brief_summary\""), "{cached}");
    assert!(cached.contains(FACET_SUMMARY), "{cached}");
}

/// Non-Windows hosts have no `AllocConsole`/`ReadConsoleOutputW`, so the claim
/// this file makes cannot be exercised. Print the reason and return: an explicit
/// skip, never a green.
#[cfg(not(windows))]
#[test]
fn insights_generates_the_report_on_a_real_windows_console() {
    eprintln!(
        "SKIP insights_console_fixture: a real Windows console test needs AllocConsole and \
         ReadConsoleOutputW, which this host does not provide"
    );
}
