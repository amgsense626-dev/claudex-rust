//! `--claude-in-chrome-mcp` must refuse HONESTLY, and `--chrome` must never
//! reach for the restored vendor shim.
//!
//! ## Why the refusal is the contract (`.loop/24h/fixplan-chromemcp.md`)
//!
//! The `@ant/claude-for-chrome-mcp` package in this tree is a 113-line restored
//! shim: `createClaudeForChromeMcpServer` connects no transport, registers no
//! `inputSchema`, serves no `tools/list` and has no `tools/call` body. Porting
//! it behind `--claude-in-chrome-mcp` would yield a JSON-RPC endpoint that
//! accepts frames and answers none — and because `--chrome` connects its MCP
//! entry fail-open (`rust/main.rs:9845-9878`), the result would be "0 tools, no
//! error". Failing loudly is the truthful answer until the real protocol stack
//! (stdio JSON-RPC -> length-prefixed frames -> Windows named pipe -> native
//! host) exists, so the stub is pinned here as a black-box contract.
//!
//! ## Observed path (read-only, from source)
//!
//! * `rust/bootstrap.rs:268-273`: `argv[1] == "--claude-in-chrome-mcp"`
//!   classifies as `DispatchTarget::ChromeMcp`; the native host is the separate
//!   `ChromeNativeHost` arm just above it.
//! * `rust/main.rs:1252`: every non-`Main` target other than the ported native
//!   host / computer-use entries goes to `dispatch_fast_path` BEFORE
//!   `Settings::load`, so this run reads no configuration and starts no
//!   service.
//! * `rust/main.rs:5802`: the stub tail bails with
//!   `CodeNess {service} is unavailable in this build`.
//! * `rust/main.rs:354`: `main` routes that error through the generic arm,
//!   which prints `codeness: {error}` on stderr and exits 1. stdout stays empty.
//!
//! ## The `--chrome` half
//!
//! `--chrome` must NOT be a second spelling of the stub (a classification
//! regression there would make every Chrome session die at startup), and an
//! isolated credential-free startup must not advertise or spawn a
//! `claude-in-chrome` server. Note the boundary this fixture cannot cross: the
//! credential gate inside `Settings::load` (`rust/main.rs:1708`) sits BEFORE the
//! Chrome hook (`:1795`), and the hook additionally requires an OAuth
//! subscriber (`rust/chrome.rs:1528-1533`), so a credential-free black-box run
//! reaches the entry connect — which is the safe outcome, but it means the
//! "entry command is `<current exe> --claude-in-chrome-mcp`, never `node
//! <shim>`" guarantee is carried by `test 1` (that argv refuses) plus the
//! `chrome.rs` unit tests, not by a session trace. Documented rather than
//! pretended.
//!
//! ## Containment
//!
//! No Chrome, no provider, no pipe, no stdin. Both runs get `Stdio::null()` for
//! stdin, an isolated `CODENESS_CONFIG_DIR`/`CLAUDE_CONFIG_DIR`, and a scrub of
//! every credential/provider/Chrome-gate variable, so neither can reach the
//! operator's home or the network. Each child is bounded by a deadline and
//! killed on expiry instead of hanging the suite.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Generous bound: these paths return before any session work.
const DEADLINE: Duration = Duration::from_secs(30);

/// Both paths are dispatch plus a config read; anything near the deadline means
/// a transport grew a wait it should not have.
const PROMPT: Duration = Duration::from_secs(15);

struct Observed {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    elapsed: Duration,
}

/// Run the real binary with stdin closed and an isolated home.
///
/// `stdin` is null on purpose: the whole point is that none of these argv
/// shapes waits for a JSON-RPC handshake on a pipe. The child is polled to
/// [`DEADLINE`] so a regression that blocks on stdin fails this test instead of
/// wedging the runner.
fn run(args: &[&str]) -> (Observed, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir");
    let started = Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .args(args)
        .current_dir(dir.path())
        .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.path().join("legacy-config"))
        .env_remove("CODENESS_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("CODENESS_BASE_URL")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("OPENAI_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .env_remove("DOGE_API_KEY")
        .env_remove("USER_TYPE")
        .env_remove("CLAUDE_CODE_ENABLE_CFC")
        .env_remove("CLAUDE_CHROME_PERMISSION_MODE")
        .env_remove("NODE_ENV")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the codeness binary under test");

    let status = loop {
        if let Some(status) = child.try_wait().expect("poll codeness child") {
            break status;
        }
        if started.elapsed() >= DEADLINE {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "codeness {args:?} did not exit within {DEADLINE:?}; it is probably waiting on \
                 stdin or on an MCP transport that has no peer"
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let elapsed = started.elapsed();

    let mut stdout = String::new();
    let mut stderr = String::new();
    child
        .stdout
        .take()
        .expect("piped stdout")
        .read_to_string(&mut stdout)
        .expect("read stdout");
    child
        .stderr
        .take()
        .expect("piped stderr")
        .read_to_string(&mut stderr)
        .expect("read stderr");

    (
        Observed {
            code: status.code(),
            stdout,
            stderr,
            elapsed,
        },
        dir,
    )
}

/// `codeness --claude-in-chrome-mcp` is the honest refusal, not a zombie MCP
/// server.
///
/// The refusal is a run error, so it carries the CLI's `codeness:` prefix
/// (`rust/main.rs:354`), lands on stderr, prints NOTHING on stdout (an MCP
/// server would put its JSON-RPC frames there), and exits 1. The legacy text
/// inside the sentence is the stub's own (`rust/main.rs:5802`); pinning it
/// keeps a future port from silently answering `0` here without a tool table.
#[test]
fn claude_in_chrome_mcp_stub_refuses_honestly_and_keeps_stdout_empty() {
    let (run, _dir) = run(&["--claude-in-chrome-mcp"]);

    assert_eq!(
        run.code,
        Some(1),
        "the stubbed server must fail, not exit 0: stdout={:?} stderr={:?}",
        run.stdout,
        run.stderr
    );
    assert!(
        run.stdout.is_empty(),
        "an unavailable MCP server must not emit JSON-RPC frames on stdout: {:?}",
        run.stdout
    );

    let expected = "codeness: CodeNess Chrome MCP server is unavailable in this build";
    let lines: Vec<&str> = run.stderr.lines().filter(|line| !line.is_empty()).collect();
    assert_eq!(
        lines,
        vec![expected],
        "the stub's stderr must be exactly the one honest refusal line: {:?}",
        run.stderr
    );
    assert!(
        run.stderr
            .contains("Chrome MCP server is unavailable in this build"),
        "the named refusal text is the contract: {:?}",
        run.stderr
    );
    assert!(
        !run.stderr.contains("panicked"),
        "the refusal must be an error, not a panic: {:?}",
        run.stderr
    );
    // The stub returns before any blocking work; a long run would mean it grew
    // a transport that waits for a client that is not there.
    assert!(
        run.elapsed < PROMPT,
        "the stub took {:?}; it should refuse immediately",
        run.elapsed
    );
}

/// `--chrome` is the session flag, NOT the stub entrypoint, and an isolated
/// startup starts no `claude-in-chrome` server.
///
/// In legacy `--chrome` installs the native host and merges a dynamic MCP entry
/// (`src/main.tsx:1531-1583`); it does not run the server inline. The two facts
/// a credential-free run can pin:
///
/// 1. the run stops at the credential gate (`rust/config.rs:936`) — so it was
///    parsed as the session flag and not diverted into `ChromeMcp`, whose only
///    output is the refusal above;
/// 2. nothing named `claude-in-chrome` is advertised or spawned — the restored
///    vendor shim would be a `node`/`bun` child whose stdio stays open, and
///    neither its name nor the stub sentence may appear here.
///
/// The fail-open behaviour itself (`log_debug` on a failed connect,
/// `rust/main.rs:9875-9877`) is out of reach of this run because the Chrome
/// hook runs only after credentials load and only for an OAuth subscriber; see
/// the module doc for why that is stated instead of simulated.
#[test]
fn chrome_flag_does_not_divert_into_the_stub_or_start_a_shim() {
    let (run, _dir) = run(&["--chrome", "-p", "hi"]);

    assert_eq!(
        run.code,
        Some(1),
        "--chrome without a credential must fail at the credential gate: stdout={:?} stderr={:?}",
        run.stdout,
        run.stderr
    );
    assert!(
        run.stdout.is_empty(),
        "--chrome must not print a server banner or JSON-RPC on stdout: {:?}",
        run.stdout
    );
    assert!(
        run.stderr.contains("CODENESS_API_KEY"),
        "expected legacy's credential refusal, got {:?}",
        run.stderr
    );
    assert!(
        !run.stderr
            .contains("Chrome MCP server is unavailable in this build"),
        "--chrome was misrouted into the `--claude-in-chrome-mcp` stub: {:?}",
        run.stderr
    );
    assert!(
        !run.stderr.contains("claude-in-chrome"),
        "--chrome must not advertise or start the Chrome MCP server in this run: {:?}",
        run.stderr
    );
    assert!(
        !run.stderr.contains("unexpected argument"),
        "the parser must accept the flag; this fixture is about runtime routing: {:?}",
        run.stderr
    );
    assert!(
        !run.stderr.contains("panicked"),
        "--chrome must not panic: {:?}",
        run.stderr
    );
    assert!(
        run.elapsed < PROMPT,
        "--chrome took {:?}; a stdio server waiting on a pipe would block here",
        run.elapsed
    );
}
