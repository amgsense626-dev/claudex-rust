//! Wire-level pin for the descriptions the Rust binary ADVERTISES to the model.
//!
//! ## Why a spawned binary and a mock provider, and not a unit test on the constant
//!
//! Legacy's advertised text is `tool.prompt()`
//! (`src/utils/api.ts:169-178` → `await tool.prompt({…})`), and what Rust sends is
//! `ToolDefinition::description` on Anthropic and an optional tool-supplied brief
//! on the OpenAI function-calling providers. Two indirections, so a unit test on
//! the constant proves the constant, not the request. Every assertion here therefore
//! reads the `tools[]` array out of a real request body an in-process mock provider
//! received — the same shape `tests/tool_pool_fixture.rs` uses, and the same method
//! r56-imgread used to measure text off a live body.
//!
//! ## The spec is the capture, not the source
//!
//! `tests/golden/tool_descriptions_legacy.txt` holds legacy's measured wire text for
//! every tool advertised in the headless default cell, produced by
//! `assembleToolPool(...)` + `toolToAPISchema(...)` under bun against a clean `src/`.
//! Its own header records the exact cell and provenance.
//!
//! ## The mix this file exists to measure
//!
//! At the base revision the advertised text was neither uniformly faithful nor
//! uniformly wrong: eight tools were already byte-equal to legacy's prompt, and four
//! — `Read`, `Edit`, `Write`, `Grep` — carried hand-written abbreviations of
//! 37/38/50/63 bytes where legacy sends 1680/1095/620/866. `rust/tools/mod.rs` also
//! carried a comment claiming "byte-for-byte", which was true of `Glob` only. That is
//! why the per-tool verdict is spelled out in code (`VERIFIED_FAITHFUL`,
//! `FIXED_BY_THIS_LANE`, `ROSTER_DEPENDENT`) instead of a blanket equality loop: a
//! blanket loop would be red for the divergences that live in files the lane may
//! not write, and a red suite is not a report.
//!
//! `ROSTER_DEPENDENT` replaces the original `KNOWN_DIVERGENT` anti-silence list, which
//! pinned an under-claim's CURRENT wire bytes so it could not drift unremarked. Its last
//! entry (`Agent`) became faithful in lane r63-agentdesc while remaining
//! roster-varying, so exact-byte pinning became impossible in this file — see the
//! comment on that list for what replaced it and why byte equality is asserted elsewhere.
//!
//! ## Vacuity guards
//!
//! A fixture iterating an empty list passes forever, so
//! `golden_is_non_empty_and_covers_the_advertised_set` runs first and asserts the
//! golden has ≥19 rows, that every row's recorded byte count equals the utf-8 length
//! of its own text (a truncated or re-encoded row fails here), and that the golden's
//! name set equals the name set observed on the wire.

use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const GOLDEN: &str = include_str!("golden/tool_descriptions_legacy.txt");

/// Tools whose advertised text already equalled legacy's wire capture BEFORE any
/// edit by this lane, asserted byte-equal.
const VERIFIED_FAITHFUL: [&str; 8] = [
    "AskUserQuestion",
    "Glob",
    "NotebookEdit",
    "TaskOutput",
    "TaskStop",
    "TodoWrite",
    "WebFetch",
    "WebSearch",
];

/// Tools that were under-claiming abbreviations and now send legacy's verbatim
/// capture. The constants themselves live in `file_tools.rs` / `search_tools.rs`
/// (off-limits to this lane as FILES — referenced, never edited); the literals in
/// `rust/tools/mod.rs` were the defect.
const FIXED_BY_THIS_LANE: [&str; 4] = ["Read", "Edit", "Write", "Grep"];

/// The five abbreviations lane r62-toolface fixed later, each a
/// `description()`-getter string pasted where legacy's `prompt()` belongs
/// (`src/utils/api.ts:169-178`). Kept separate from `FIXED_BY_THIS_LANE` so the
/// provenance of every entry in this file stays literally true: the four above were
/// literals in `rust/tools/mod.rs`, these five were at the `ToolDefinition::new`
/// sites of `plan_mode.rs`, `worktree_session.rs` and `skill.rs`.
///
/// The byte figures that were wrong when this fixture was written:
///   EnterPlanMode   89 -> 4022   ExitPlanMode   51 -> 1849
///   EnterWorktree   91 -> 1337   ExitWorktree   93 -> 1929   Skill  668 -> 1272
// Skill now follows the user's explicit tool preference; it has its own wire assertions.
const FIXED_BY_LANE_R62: [&str; 4] = [
    "EnterPlanMode",
    "ExitPlanMode",
    "EnterWorktree",
    "ExitWorktree",
];

/// A tool whose advertised text is faithful but whose exact bytes depend on the agent
/// roster, so they cannot be pinned byte-for-byte in THIS file: legacy renders
/// `effectiveAgents.map(formatAgentLine).join('\n')` into the prompt
/// (`src/tools/AgentTool/prompt.ts:198-200`), and `wire()` here lets the ambient roster
/// through — the same correct code measured 7135 bytes in lane r63-agentdesc's run and
/// 5244 for an empty roster.
///
/// Byte-equality for `Agent` is NOT given up: it lives in
/// `tests/agent_description_fixture.rs`, which drives a FIXED roster from
/// `tests/golden/agent_roster_fixture.json` and asserts both arms of the port against
/// legacy's own capture. What this list keeps guarding is the cheap regression the
/// division of labour would otherwise leave open — the description silently reverting to
/// the 18-byte `description()` GETTER string, which is the defect lanes r62-toolface and
/// r63-agentdesc removed from five and one tools respectively.
struct RosterDependent {
    name: &'static str,
    /// Legacy's opening clause, which no roster change may disturb.
    head: &'static str,
    /// Every real `Agent` prompt is far above this (the empty-roster golden is 5244
    /// bytes); the abbreviation it replaced was 18. A floor, not a target.
    min_bytes: usize,
    /// The exact string that must never come back.
    abbreviation: &'static str,
}

/// `Bash` is deliberately NOT here — it is normalized instead, see `bash_matches`.
///
/// This list replaces `KNOWN_DIVERGENT`, which held one entry: `Agent`, pinned to the
/// 18-byte abbreviation. Lane r63-agentdesc ported legacy's `prompt()` body and wired it
/// at the advertise seam (`rust/tools/mod.rs:3438`), so that byte pin could only fail or
/// be deleted — a pin whose only legal values are "the defect" and "gone" is not a
/// guard. It became a length-and-head guard instead, keeping the anti-silence purpose
/// (`reason`-style prose lives in the failure text) without asserting environment-dependent
/// bytes. `EnterPlanMode`, `ExitPlanMode`, `EnterWorktree`, `ExitWorktree` and `Skill`
/// left the old list when r62-toolface landed them byte-exact. The four mode/worktree
/// descriptions remain byte-equal. `Skill` now honors the user's skill preference.
const ROSTER_DEPENDENT: [RosterDependent; 1] = [RosterDependent {
    name: "Agent",
    head: "Launch a new agent to handle complex, multi-step tasks autonomously.",
    min_bytes: 1000,
    abbreviation: "Launch a new agent",
}];

// --------------------------------------------------------------------------------
// golden parsing
// --------------------------------------------------------------------------------

/// One parsed golden row.
struct Golden {
    name: String,
    bytes: usize,
    description: String,
}

fn golden_rows() -> Vec<Golden> {
    let mut rows = Vec::new();
    for line in GOLDEN.lines() {
        // core.autocrlf=true with no .gitattributes means git may hand the working
        // copy CRLF: tests/golden/colour_bytes_oracle.txt holds 16 CR in the worktree
        // vs 12 in the index. Row records are single-line by construction, so only the
        // line terminator can be affected.
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.splitn(3, '\t');
        let name = fields.next().expect("golden row missing name");
        let bytes: usize = fields
            .next()
            .unwrap_or_else(|| panic!("golden row for {name} missing byte count"))
            .parse()
            .unwrap_or_else(|error| panic!("golden row for {name}: {error}"));
        let quoted = fields
            .next()
            .unwrap_or_else(|| panic!("golden row for {name} missing description"));
        let description: String = serde_json::from_str(quoted)
            .unwrap_or_else(|error| panic!("golden row for {name}: bad JSON ({error})"));
        rows.push(Golden {
            name: name.to_owned(),
            bytes,
            description,
        });
    }
    rows
}

fn golden_for<'a>(rows: &'a [Golden], name: &str) -> &'a Golden {
    rows.iter()
        .find(|row| row.name == name)
        .unwrap_or_else(|| panic!("golden has no row for {name}"))
}

// --------------------------------------------------------------------------------
// the two `Bash` normalizations — see `bash_matches` for why they are not a pass
// --------------------------------------------------------------------------------

/// Collapse the two commit-trailer sites of the Bash description to sentinels
/// and report how many commit and PR trailers were found.
///
/// `Bash`'s text is rendered by `rust/tools/bash_prompt.rs` from legacy's
/// `getCommitAndPRInstructions()` (`src/tools/BashTool/prompt.ts:42-161`), which
/// interpolates BOTH fields of `getAttributionTexts()`
/// (`src/utils/attribution.ts:52-98`):
///
/// * `commit` — `Co-Authored-By: <model> <noreply@anthropic.com>`, where `<model>` is
///   `getPublicModelName(getMainLoopModel())`. The capture machine resolved it to one
///   public name, this build resolves it from its own session model, and both sides
///   interpolate it at TWO sites (`prompt.ts:107`, `:122`). The site count is
///   structural and asserted; the name inside is session state, not a porting
///   decision.
/// * `pr` — the `🤖 Generated with [Claude Code](<url>)` trailer at `prompt.ts:150`.
///   It carries no session-dependent name, so it is left IN the compared text and
///   required to be present exactly once on both sides.
///
/// With the commit sites normalized the two texts are byte-equal — asserted,
/// along with the pre-condition that each normalization had something to
/// normalize, so this cannot quietly degenerate into "ignore whatever differs".
fn bash_matches(legacy: &str, advertised: &str) -> bool {
    let (want, want_trailers, want_pr) = normalize_bash(legacy);
    let (got, got_trailers, got_pr) = normalize_bash(advertised);
    assert_eq!(
        want_trailers, 2,
        "legacy capture lost a commit-trailer site"
    );
    assert_eq!(
        want_pr, 1,
        "legacy capture lost the PR attribution trailer (`prompt.ts:150`)"
    );
    assert_eq!(
        got_trailers, 2,
        "Rust must interpolate the commit trailer at both legacy sites \
         (`prompt.ts:107`, `:122`)"
    );
    assert_eq!(
        got_pr, 1,
        "Rust must interpolate the PR attribution trailer inside the \
         `gh pr create` HEREDOC (`prompt.ts:150`)"
    );
    want == got
}

fn normalize_bash(text: &str) -> (String, usize, usize) {
    let mut trailers = 0;
    let mut pr_lines = 0;
    let mut kept: Vec<&str> = Vec::new();
    for line in text.split('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with("Co-Authored-By: ") && trimmed.ends_with("<noreply@anthropic.com>") {
            trailers += 1;
            kept.push("@@COMMIT_TRAILER@@");
            continue;
        }
        if trimmed.starts_with("\u{1f916} Generated with [Claude Code](") && trimmed.ends_with(')')
        {
            pr_lines += 1;
        }
        kept.push(line);
    }
    (kept.join("\n"), trailers, pr_lines)
}

// --------------------------------------------------------------------------------
// mock provider, as in tests/tool_pool_fixture.rs
// --------------------------------------------------------------------------------

/// Outcome of one non-blocking `accept` attempt with its wait budget.
enum Accepted {
    Socket(TcpStream),
    /// The wait budget ran out before anything connected.
    TimedOut,
}

fn accept_now(listener: &TcpListener, until: Instant) -> Accepted {
    loop {
        match listener.accept() {
            Ok((socket, _)) => {
                // Generous enough for a loaded box, short enough that a stalled
                // connection cannot outlast the client's own exit by much.
                socket
                    .set_read_timeout(Some(Duration::from_secs(15)))
                    .unwrap();
                return Accepted::Socket(socket);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= until {
                    return Accepted::TimedOut;
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("tool-description fixture accept: {error}"),
        }
    }
}

/// One request read off `socket`, or `Err(why)` if the peer sent nothing parseable.
///
/// `Err` is NOT automatically a failure. A keep-alive socket that the client abandons
/// when it exits (reqwest pools connections) reads as a timeout, and a connection
/// closed before any byte is a client-side abort; both are normal after the body we
/// care about has already been captured. `wire()` therefore only treats `Err` as fatal
/// if it happens BEFORE the first body arrives — that case means the CLI never
/// advertised at all, which is exactly what this fixture exists to detect.
fn try_read_request(socket: &mut TcpStream) -> Result<Value, String> {
    read_request(socket)
}

fn read_request(socket: &mut TcpStream) -> Result<Value, String> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let count = match socket.read(&mut chunk) {
            Ok(0) if data.is_empty() => return Err("empty".to_owned()),
            Ok(0) => return Err("request ended mid-headers".to_owned()),
            Ok(count) => count,
            Err(error) => {
                return Err(format!("read failed after {} bytes: {error}", data.len()));
            }
        };
        data.extend_from_slice(&chunk[..count]);
        if let Some(index) = data.windows(4).position(|part| part == b"\r\n\r\n") {
            break index + 4;
        }
    };
    let headers = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
    let Some(length) = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map(|value| value.trim().parse::<usize>())
    else {
        return Err(format!("no content-length in headers: {headers}"));
    };
    let length = length.map_err(|error| format!("bad content-length: {error}"))?;
    while data.len() < header_end + length {
        let count = socket
            .read(&mut chunk)
            .map_err(|error| format!("read failed at {}: {error}", data.len()))?;
        if count == 0 {
            return Err(format!(
                "request body truncated at {} of {length}",
                data.len() - header_end
            ));
        }
        data.extend_from_slice(&chunk[..count]);
    }
    serde_json::from_slice(&data[header_end..header_end + length])
        .map_err(|error| format!("request body is not JSON: {error}"))
}

fn reply(socket: &mut TcpStream, format: &str) {
    let body = match format {
        "anthropic" => json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": "fixture",
            "content": [{"type": "text", "text": "description probe done"}],
            "stop_reason": "end_turn", "usage": {"input_tokens": 1, "output_tokens": 1}
        }),
        "openai" => json!({
            "id": "chat_1", "choices": [{"index": 0, "finish_reason": "stop",
                "message": {"role": "assistant", "content": "description probe done"}}]
        }),
        "openai-responses" => json!({
            "id": "resp_1", "status": "completed", "output": [{"type": "message",
                "role": "assistant", "content": [{"type": "output_text", "text": "description probe done"}]}]
        }),
        other => panic!("unsupported provider format {other}"),
    }
    .to_string();
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
    .unwrap();
    socket.flush().unwrap();
}

/// `name -> description` as observed on the wire, in name order.
struct WireTools(Vec<(String, String)>);

impl WireTools {
    fn get(&self, name: &str) -> Option<&String> {
        self.0.iter().find(|(key, _)| key == name).map(|(_, v)| v)
    }
    fn names(&self) -> BTreeSet<String> {
        self.0
            .iter()
            .map(|(name, _)| name.clone())
            .collect::<BTreeSet<String>>()
    }
}

/// The advertised `name -> description` pairs from a captured Anthropic-format
/// request.
///
/// The Anthropic shape is `tools[].{name,description,input_schema}` — literally what
/// legacy's `toolToAPISchema` returns, hence directly comparable to the golden. The
/// `function`-nested Chat shape is accepted too so a wire-format change fails loudly
/// instead of reading as "nothing advertised".
fn names_and_descriptions(request: &Value) -> WireTools {
    let tools = request["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("no tools array in the advertised request: {request}"));
    let mut out = Vec::new();
    for tool in tools {
        let name = tool["name"]
            .as_str()
            .or_else(|| tool["function"]["name"].as_str())
            .unwrap_or_else(|| panic!("tool entry has no name: {tool}"));
        let description = tool["description"]
            .as_str()
            .or_else(|| tool["function"]["description"].as_str())
            .unwrap_or_else(|| panic!("tool {name} has no description on the wire"));
        out.push((name.to_owned(), description.to_owned()));
    }
    WireTools(out)
}

/// Spawn the CLI against a loopback mock provider and return what it advertised.
///
/// `env_clear()` is load-bearing: the advertised SET is env-driven (`USER_TYPE` opens
/// `Config`, `CLAUDE_CODE_USE_POWERSHELL_TOOL` opens `PowerShell`,
/// `CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS` opens the swarm trio) and the golden cell
/// pins all three off. Inherited values would change membership and the coverage
/// assertion would then compare two different cells.
fn wire() -> (tempfile::TempDir, WireTools) {
    wire_with("anthropic", &[], &[])
}

fn wire_with(
    format: &'static str,
    extra_args: &[&str],
    extra_env: &[(&str, &str)],
) -> (tempfile::TempDir, WireTools) {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    // The provider serves until the CLIENT is done, not until it has answered one
    // request. `done` is set by the main thread right after `wait_with_output`.
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let provider_done = done.clone();
    let handle = thread::spawn(move || {
        let mut first: Option<Value> = None;
        // Why every connection that failed is a non-event once we HAVE a body, but the
        // full story when we do not: kept so the panic below can name the real cause.
        let mut refusals: Vec<String> = Vec::new();
        let hard_deadline = Instant::now() + Duration::from_secs(240);
        // accept_now polls in 100 ms slices so the `done` checks below run often: with
        // one long blocking wait the provider thread slept through the client's exit and
        // the fixture took its whole timeout (measured: 229 s for a run that had its body
        // in the first second).
        while Instant::now() < hard_deadline {
            match accept_now(&listener, Instant::now() + Duration::from_millis(100)) {
                Accepted::TimedOut => {
                    if first.is_some() && provider_done.load(std::sync::atomic::Ordering::SeqCst) {
                        break;
                    }
                    continue;
                }
                Accepted::Socket(mut socket) => {
                    match try_read_request(&mut socket) {
                        Ok(request) => {
                            // Answer every request so a client that asks twice can still
                            // finish; the FIRST body is the one asserted, i.e. the initial
                            // advertise of the whole tool set.
                            reply(&mut socket, format);
                            if first.is_none() {
                                first = Some(request);
                            }
                        }
                        Err(reason) => refusals.push(reason),
                    }
                    if provider_done.load(std::sync::atomic::Ordering::SeqCst) {
                        break;
                    }
                }
            }
        }
        let request = first.unwrap_or_else(|| {
            panic!(
                "tool-description fixture: the CLI never sent a parseable request body. \
                 connections refused: {refusals:?}"
            )
        });
        tx.send(request).unwrap();
    });

    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command.env_clear();
    for name in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(dir.path())
        .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.path().join("legacy"))
        .env("HOME", dir.path().join("home"))
        .env("USERPROFILE", dir.path().join("home"))
        .env("LOCALAPPDATA", dir.path().join("home"))
        .env("APPDATA", dir.path().join("home"))
        .env("CODENESS_API_KEY", "fixture")
        .env("API_TIMEOUT_MS", "20000")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        // The golden below is the default-on cell: legacy's Bash prompt carries
        // the git section and both commit-trailer sites. This fixture used to
        // set `CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS=true` while the Rust port
        // ignored that gate; now that r150 honours it (legacy
        // `gitSettings.ts:13-18`), setting it here would advertise the disabled
        // prompt and contradict the capture. The disabled arm is pinned by the
        // `bash_prompt` unit tests, not by this wire fixture.
        // WebSearch's prompt embeds `getLocalMonthYear()`
        // (`src/tools/WebSearchTool/prompt.ts:6,31`, `src/constants/common.ts:28-33`),
        // i.e. the month the process runs in, and the golden row was captured while it
        // read "October 2026". Pin the clock so the fixture pins the prompt rather than
        // the calendar -- without this it fails on the first day of every month. Legacy
        // reads the same variable, so this drives the shipped override rather than
        // bypassing it.
        .env("CLAUDE_CODE_OVERRIDE_DATE", "2026-10-16")
        .envs(extra_env.iter().copied())
        .args([
            "--api-format",
            format,
            "--base-url",
            &url,
            "--model",
            "fixture",
        ])
        .args(extra_args)
        .args(["-p", "describe yourself"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output: Output = command.spawn().unwrap().wait_with_output().unwrap();
    // The client is gone: let the provider thread exit so the join below cannot hang.
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(
        output.status.success(),
        "CLI failed: stderr = {}\nstdout = {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    // Join first: the provider thread sends before it returns, and if it instead
    // panicked (no body ever arrived) the join surfaces THAT message rather than a bare
    // `recv_timeout` error.
    handle.join().unwrap();
    let request = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    (dir, names_and_descriptions(&request))
}

// --------------------------------------------------------------------------------
// tests
// --------------------------------------------------------------------------------

/// Vacuity guard: the golden must be non-empty, self-consistent, and must cover
/// EXACTLY the set the wire advertises. Runs before any text comparison matters.
#[test]
fn golden_is_non_empty_and_covers_the_advertised_set() {
    let rows = golden_rows();
    assert!(
        rows.len() >= 19,
        "golden has {} rows; the headless default cell advertises 19, so an empty or \
         truncated golden would make every text assertion here iterate nothing and pass \
         vacuously",
        rows.len()
    );
    for row in &rows {
        assert_eq!(
            row.description.as_bytes().len(),
            row.bytes,
            "golden row {} records {} bytes but holds {} — the row was truncated or \
             re-encoded (this box has a codepage-936 history with oracle files)",
            row.name,
            row.bytes,
            row.description.as_bytes().len()
        );
        assert!(
            !row.description.is_empty(),
            "golden row {} has an empty description",
            row.name
        );
    }
    let (_dir, map) = wire();
    let golden_names: BTreeSet<String> = rows.iter().map(|row| row.name.clone()).collect();
    assert_eq!(
        golden_names,
        map.names(),
        "the golden must describe the same set the binary advertises \
         (golden={}, wire={})",
        golden_names.len(),
        map.0.len()
    );
}

/// Check the tools that retain their native legacy instructions byte-for-byte.
#[test]
fn advertised_descriptions_equal_the_legacy_capture() {
    let rows = golden_rows();
    let (_dir, map) = wire();
    let fixed = FIXED_BY_THIS_LANE
        .iter()
        .chain(FIXED_BY_LANE_R62.iter())
        .copied()
        .collect::<Vec<&str>>();
    for name in VERIFIED_FAITHFUL.iter().chain(fixed.iter()) {
        let name = *name;
        let want = golden_for(&rows, name);
        let got = map
            .get(name)
            .unwrap_or_else(|| panic!("{name} is not advertised on the wire"));
        assert_eq!(
            got.as_str(),
            want.description.as_str(),
            "{name}: advertised text is not legacy's captured prompt (advertised {} \
             bytes, legacy {} bytes)",
            got.as_bytes().len(),
            want.description.as_bytes().len()
        );
        if fixed.contains(&name) {
            // Belt for the specific regression these entries cover: a re-abbreviated
            // description is short, and equality above would only catch it if the
            // golden had also changed. This one catches it alone. Every fixed tool's
            // legacy prompt is well over 500 bytes, so the threshold is a floor, not
            // a target — see the golden rows.
            assert!(
                got.as_bytes().len() > 500,
                "{name}: the advertised text regressed to an abbreviation ({} bytes)",
                got.as_bytes().len()
            );
        }
    }
    assert_skill_respects_user_preference(&map);
}

fn assert_skill_respects_user_preference(tools: &WireTools) {
    let skill = tools.get("Skill").expect("Skill advertised");
    assert!(skill.contains("when the user requests it or when its instructions fit the task"));
    assert!(skill.contains("If the user forbids skills, skip this tool"));
    assert!(skill.contains("<command-name>"));
    assert!(!skill.contains("BLOCKING REQUIREMENT"));
}

#[test]
fn function_calling_descriptions_follow_the_selected_tools_and_live_agent_roster() {
    let selected = ["Agent", "Read", "Skill", "TodoWrite", "Write"];
    let expected: BTreeSet<String> = selected.iter().map(|name| (*name).into()).collect();
    let roster = r#"{"wire-reader":{"description":"Describe a local fixture","prompt":"Inspect the fixture","tools":["Read"]}}"#;
    for format in ["openai", "openai-responses"] {
        let (_dir, tools) = wire_with(
            format,
            &[
                "--agents",
                roster,
                "--tools",
                &selected.join(","),
                "--strict-mcp-config",
            ],
            &[
                ("CLAUDE_CODE_AGENT_LIST_IN_MESSAGES", "1"),
                ("ENABLE_TOOL_SEARCH", "0"),
            ],
        );
        assert_eq!(tools.names(), expected, "{format} tool selection");
        let agent = tools.get("Agent").unwrap();
        assert!(
            agent.contains("wire-reader: Describe a local fixture (Tools: Read)"),
            "{agent}"
        );
        assert!(!agent.contains("greeting-responder"));
        let todo = tools.get("TodoWrite").unwrap();
        assert!(todo.contains("in_progress"));
        assert!(!todo.contains("<reasoning>"));
        assert_skill_respects_user_preference(&tools);
    }
}

/// `Bash`: faithful modulo the commit trailer's model name, which is session
/// state rather than a porting decision. Both commit sites and the single PR
/// trailer are asserted to be present, and the PR line itself stays in the
/// compared text, so this is a normalization and not an exemption.
#[test]
fn bash_matches_legacy_apart_from_the_two_attribution_slots() {
    let rows = golden_rows();
    let golden = golden_for(&rows, "Bash");
    let (_dir, map) = wire();
    let advertised = map.get("Bash").expect("Bash advertised").clone();

    assert_ne!(
        advertised.as_str(),
        golden.description.as_str(),
        "Bash now matches legacy exactly — delete this normalization and compare it in \
         `advertised_descriptions_equal_the_legacy_capture` instead"
    );
    assert!(
        bash_matches(&golden.description, &advertised),
        "Bash differs from legacy beyond the two pinned attribution slots"
    );
}

/// Every `ROSTER_DEPENDENT` entry is faithful-but-roster-varying, so it is guarded by
/// invariants instead of by bytes: legacy's opening clause must survive, the text must be
/// a prompt rather than an abbreviation, and the abbreviation must never come back.
///
/// Not a vacuity guard — this file's `golden_is_non_empty_and_covers_the_advertised_set`
/// owns that (golden rows ≥ 19, each row's byte count self-consistent, golden name set ==
/// wire name set). This test's entries are additionally required to be advertised, so an
/// entry that vanished from the wire fails rather than skipping.
#[test]
fn roster_dependent_descriptions_keep_their_invariants() {
    let (_dir, map) = wire();
    for case in ROSTER_DEPENDENT.iter() {
        let advertised = map
            .get(case.name)
            .unwrap_or_else(|| panic!("{} is not advertised", case.name));
        assert_ne!(
            advertised.as_str(),
            case.abbreviation,
            "{}: the advertised text is the {}-byte `description()` getter string \
             again. Legacy sends `await tool.prompt({{...}}) \
             (src/utils/api.ts:169-178), whose body `rust/tools/agent_tool.rs` renders \
             from the roster; a re-abbreviation is silent on the wire and is exactly the \
             defect lanes r62-toolface and r63-agentdesc removed.",
            case.name,
            case.abbreviation.as_bytes().len(),
        );
        assert!(
            advertised.starts_with(case.head),
            "{}: the advertised text no longer opens with legacy's clause {:?} \
             (got {:?}). Head-for-head byte equality with a FIXED roster lives in \
             tests/agent_description_fixture.rs; this file only asserts the part that \
             no roster change may disturb.",
            case.name,
            case.head,
            &advertised[..case.head.len().min(advertised.len())],
        );
        assert!(
            advertised.as_bytes().len() > case.min_bytes,
            "{}: the advertised text is {} bytes, under the {}-byte floor. The \
             roster-independent empty-roster golden is 5244 bytes and the fixed-roster \
             capture is 5599, so anything this short has lost its body, not just its \
             roster.",
            case.name,
            advertised.as_bytes().len(),
            case.min_bytes,
        );
    }
}
