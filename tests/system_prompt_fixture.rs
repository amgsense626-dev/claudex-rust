//! Generated prompts are request context for the selected provider.
//! In-process model-switch cache lifetime and clear/compact invalidation remain
//! separate from these subprocess startup/resume fixtures.
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

const MCP_SCRIPT: &str = r#"import json
import sys

for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if "id" not in request:
        continue
    if method == "initialize":
        with open(sys.argv[1], encoding="utf-8") as source:
            instructions = source.read()
        result = {"protocolVersion": "2025-03-26", "capabilities": {"tools": {}},
                  "serverInfo": {"name": "catalog", "version": "fixture"},
                  "instructions": instructions}
    elif method == "tools/list":
        result = {"tools": [{"name": "fixture_echo", "description": "Fixture echo",
                             "inputSchema": {"type": "object", "properties": {}}}]}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
    if method == "shutdown":
        break
"#;

mod support;

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn initialize(root: &Path, language: Option<&str>, auto_memory: bool) {
    for directory in ["config", "legacy", "home", "tmp"] {
        fs::create_dir_all(root.join(directory)).unwrap();
    }
    let mut settings = json!({
        "autoMemoryEnabled": auto_memory,
        "autoMemoryDirectory": root.join("auto-memory"),
    });
    if let Some(language) = language {
        settings["language"] = json!(language);
    }
    write(&root.join("config/settings.json"), &settings.to_string());
}

fn mcp_config(root: &Path, instructions: &str) -> PathBuf {
    let script = root.join("fixture_mcp.py");
    let instructions_path = root.join("mcp-instructions.txt");
    write(&script, MCP_SCRIPT);
    write(&instructions_path, instructions);
    let config = root.join("mcp.json");
    write(
        &config,
        &json!({
            "mcpServers": {
                "catalog": {"command":"python", "args":[script, instructions_path]},
            },
        })
        .to_string(),
    );
    config
}

fn provider(turns: usize) -> (String, thread::JoinHandle<Vec<(String, Value)>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut requests = Vec::new();
        for _ in 0..turns {
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "system prompt provider timed out"
                        );
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("provider accept: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0; 4096];
            let end = loop {
                let count = socket.read(&mut buffer).unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&buffer[..count]);
                if let Some(index) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                    break index + 4;
                }
            };
            let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            while bytes.len() < end + length {
                let count = socket.read(&mut buffer).unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&buffer[..count]);
            }
            let body: Value = serde_json::from_slice(&bytes[end..end + length]).unwrap();
            let request_line = headers.lines().next().unwrap();
            let (reply, kind) = if request_line.contains("/chat/completions ") {
                (
                    json!({"choices":[{"index":0,"message":{"role":"assistant","content":"done"},"finish_reason":"stop"}]})
                        .to_string(),
                    "application/json",
                )
            } else if request_line.contains("/responses ") {
                (
                    json!({"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}]})
                        .to_string(),
                    "application/json",
                )
            } else if body["stream"] == true {
                let events = [
                    json!({"type":"message_start","message":{"id":"fixture","role":"assistant","content":[],"usage":{"input_tokens":1,"output_tokens":0}}}),
                    // Open empty and deliver the text in a delta. Text carried on
                    // the START block is the shape legacy deliberately discards
                    // (`src/services/api/claude.ts:2157-2166`). No test reaches
                    // this branch today — the port's text/json output is
                    // non-streaming, so `stream` is false and the JSON arm below
                    // answers — which is how it stayed wrong unnoticed.
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"done"}}),
                    json!({"type":"content_block_stop","index":0}),
                    json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
                    json!({"type":"message_stop"}),
                ];
                (
                    events
                        .iter()
                        .map(|event| format!("data: {event}\n\n"))
                        .collect::<String>(),
                    "text/event-stream",
                )
            } else {
                (
                    json!({"content":[{"type":"text","text":"done"}],"stop_reason":"end_turn",
                    "usage":{"input_tokens":1,"output_tokens":1}})
                    .to_string(),
                    "application/json",
                )
            };
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
            requests.push((headers, body));
        }
        requests
    });
    (url, server)
}

fn cli(
    cwd: &Path,
    settings_root: &Path,
    url: &str,
    flags: &[&str],
    extra_env: &[(&str, &str)],
) -> Output {
    cli_for_model(
        cwd,
        settings_root,
        url,
        ("anthropic", "claude-sonnet-4-6"),
        flags,
        extra_env,
    )
}

fn cli_for_model(
    cwd: &Path,
    settings_root: &Path,
    url: &str,
    (format, model): (&str, &str),
    flags: &[&str],
    extra_env: &[(&str, &str)],
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command.env_clear();
    for name in ["PATH", "SystemRoot", "WINDIR"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(cwd)
        .env("TEMP", settings_root.join("tmp"))
        .env("TMP", settings_root.join("tmp"))
        .env("TMPDIR", settings_root.join("tmp"))
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("CODENESS_CONFIG_DIR", settings_root.join("config"))
        .env("CLAUDE_CONFIG_DIR", settings_root.join("legacy"))
        .env("HOME", settings_root.join("home"))
        .env("USERPROFILE", settings_root.join("home"))
        .env("LOCALAPPDATA", settings_root.join("home"))
        .env("APPDATA", settings_root.join("home"))
        .env("CODENESS_API_KEY", "fixture-only")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
        .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "true")
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("API_TIMEOUT_MS", "1500")
        .args([
            "--api-format",
            format,
            "--base-url",
            url,
            "--model",
            model,
            "-p",
        ])
        .args(flags)
        .args(["--", "go"]);
    for (name, value) in extra_env {
        command.env(name, value);
    }
    command.output().unwrap()
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "done");
}

fn system(body: &Value) -> String {
    if let Some(text) = body["system"].as_str() {
        return text.to_owned();
    }
    body["system"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| block["text"].as_str())
        // The attribution header is infrastructure, not user/system content:
        // legacy prepends it to every request (`claude.ts:1364-1371`), so the
        // tests that assert the user-visible system text skip that block.
        .filter(|text| !text.starts_with("x-anthropic-billing-header"))
        .collect::<Vec<_>>()
        .join("\n\n")
}

const CONTEXT_HEADING: &str =
    "As you answer the user's questions, you can use the following context:";
const SKILLS_HEADING: &str = "The following skills are available for use with the Skill tool:";

fn user_text_blocks(body: &Value) -> impl Iterator<Item = &str> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "user")
        .flat_map(|message| {
            message["content"]
                .as_array()
                .expect("Anthropic user content blocks")
        })
        .filter(|block| block["type"] == "text")
        .map(|block| block["text"].as_str().unwrap())
}

fn request_text(body: &Value) -> String {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| match &message["content"] {
            Value::String(text) => vec![text.as_str()],
            Value::Array(blocks) => blocks
                .iter()
                .filter_map(|block| block["text"].as_str())
                .collect(),
            _ => Vec::new(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn reminders<'a>(body: &'a Value, heading: &str) -> Vec<&'a str> {
    user_text_blocks(body)
        .filter_map(reminder_body)
        .filter(|text| text.lines().next() == Some(heading))
        .collect()
}

fn reminder_body(text: &str) -> Option<&str> {
    text.strip_prefix("<system-reminder>\n")?
        .trim_end_matches('\n')
        .strip_suffix("\n</system-reminder>")
}

fn assert_current_date_context(body: &Value) -> &str {
    let reminders: Vec<_> = user_text_blocks(body).filter_map(reminder_body).collect();
    let contexts: Vec<_> = reminders
        .iter()
        .copied()
        .filter(|text| text.lines().next() == Some(CONTEXT_HEADING))
        .collect();
    let [context] = contexts.as_slice() else {
        panic!("expected one context block, got {}", contexts.len())
    };
    let listings = reminders
        .iter()
        .filter(|text| text.lines().next() == Some(SKILLS_HEADING))
        .count();
    assert_eq!(
        listings, 1,
        "expected one skills listing alongside the request context"
    );
    assert_eq!(
        user_text_blocks(body)
            .map(|block| block.matches(SKILLS_HEADING).count())
            .sum::<usize>(),
        1,
        "a skills heading duplicated in one text block is still a duplicate"
    );
    assert_eq!(
        user_text_blocks(body)
            .flat_map(str::lines)
            .filter(|line| *line == "# currentDate")
            .count(),
        1
    );
    let date = context
        .split_once("# currentDate\nToday's date is ")
        .unwrap()
        .1
        .lines()
        .next()
        .unwrap()
        .strip_suffix('.')
        .unwrap();
    assert_eq!(date.len(), 10);
    chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap();
    context
}

fn assert_saved_reminders(session: &Value) {
    let serialized = session.to_string();
    for request_only in [CONTEXT_HEADING, "# currentDate", "# claudeMd"] {
        assert!(
            !serialized.contains(request_only),
            "request-only context persisted: {request_only}"
        );
    }
    assert!(
        !session["messages"]
            .to_string()
            .contains("<system-reminder>")
    );
    let mut listing_count = 0;
    for message in session["rich_history"].as_array().unwrap() {
        for block in message["content"].as_array().unwrap() {
            if let Some(text) = block["Text"]
                .as_str()
                .filter(|text| text.contains("<system-reminder>"))
            {
                assert_eq!(message["role"], "user");
                assert_eq!(message["isMeta"], true);
                let content = reminder_body(text).expect("complete persisted reminder");
                assert_eq!(
                    content.lines().next(),
                    Some(SKILLS_HEADING),
                    "only typed skills attachment is stored: {content}"
                );
                listing_count += 1;
            }
        }
    }
    assert_eq!(
        listing_count, 1,
        "expected one typed skills-listing attachment"
    );
    assert_eq!(
        serialized.matches("<system-reminder>").count(),
        listing_count
    );
}

fn stored(root: &Path, id: &str) -> Value {
    serde_json::from_slice(&fs::read(root.join(format!("config/data/sessions/{id}.json"))).unwrap())
        .unwrap()
}

fn assert_no_default_or_meta_snapshot(session: &Value) {
    for field in ["messages", "rich_history"] {
        if field == "rich_history" && session.get(field).is_none() {
            continue;
        }
        let messages = session[field]
            .as_array()
            .expect("native session history missing");
        assert!(
            messages.iter().all(|message| message["role"] != "system"),
            "generated default system prompt must not become a persisted message"
        );
    }
    let serialized = session.to_string();
    assert!(!serialized.contains("You are an interactive agent that helps users"));
    assert!(!serialized.contains("# Environment"));
}

#[test]
fn default_system_prompt_has_real_sections_language_and_mcp_instructions() {
    let dir = support::tempdir();
    let root = dir.path();
    initialize(root, Some("French"), false);
    let config = mcp_config(root, "MCP-DYNAMIC-ALPHA: use the fixture catalog.");
    let (url, server) = provider(1);
    success(&cli(
        root,
        root,
        &url,
        &[
            "--mcp-config",
            config.to_str().unwrap(),
            "--allowed-tools",
            "mcp__catalog__fixture_echo",
            "--no-session-persistence",
        ],
        &[],
    ));
    let requests = server.join().unwrap();
    let (headers, body) = &requests[0];
    assert!(headers.contains("x-api-key: fixture-only"));
    assert!(headers.contains("anthropic-version: 2023-06-01"));
    assert!(headers.contains("content-type: application/json"));
    let prompt = system(body);
    assert!(prompt.contains(
        "You are an interactive agent that helps users with software engineering tasks."
    ));
    for chapter in [
        "# System",
        "# Doing tasks",
        "# Tone and style",
        "# Output efficiency",
        "# Environment",
    ] {
        assert!(prompt.contains(chapter), "missing source chapter {chapter}");
    }
    assert!(prompt.find("# System").unwrap() < prompt.find("# Doing tasks").unwrap());
    assert!(prompt.find("# Doing tasks").unwrap() < prompt.find("# Environment").unwrap());
    assert!(prompt.contains(&format!("Primary working directory: {}", root.display())));
    assert!(prompt.contains("The exact model ID is claude-sonnet-4-6."));
    assert!(prompt.contains("Assistant knowledge cutoff is August 2025."));
    assert!(prompt.contains("# Language\nAlways respond in French."));
    assert!(prompt.contains("# MCP Server Instructions"));
    assert!(prompt.contains("## catalog\nMCP-DYNAMIC-ALPHA: use the fixture catalog."));
    assert!(!prompt.contains("__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__"));
    assert_current_date_context(body);
}

#[test]
fn bare_system_prompt_is_only_identity_cwd_and_date() {
    let dir = support::tempdir();
    let root = dir.path();
    initialize(root, Some("French"), true);
    let (url, server) = provider(1);
    success(&cli(
        root,
        root,
        &url,
        &["--bare", "--no-session-persistence"],
        &[("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "0")],
    ));
    let requests = server.join().unwrap();
    // The rich Anthropic wire has a standalone SDK identity before the bare prompt body.
    let system = requests[0].1["system"]
        .as_array()
        .expect("wire system blocks");
    let texts: Vec<_> = system
        .iter()
        .map(|b| {
            assert_eq!(b["type"], "text");
            b["text"].as_str().unwrap()
        })
        .collect();
    let [header, sdk_identity, prompt] = texts.as_slice() else {
        panic!("unexpected bare system blocks: {texts:?}")
    };
    assert!(header.starts_with("x-anthropic-billing-header:"));
    assert_eq!(
        *sdk_identity,
        "You are a Claude agent, built on Anthropic's Claude Agent SDK."
    );
    let prefix = format!(
        "You are Claude Code, Anthropic's official CLI for Claude.\n\nCWD: {}\nDate: ",
        root.display()
    );
    assert!(prompt.starts_with(&prefix));
    let date = prompt.strip_prefix(&prefix).unwrap();
    assert_eq!(
        date.len(),
        10,
        "bare prompt contains unexpected extra sections"
    );
    assert!(chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok());
    assert!(!prompt.contains("# Language"));
    assert!(!prompt.contains("# Environment"));
    assert!(!prompt.contains("# System"));
    assert!(!prompt.contains("persistent, file-based memory"));
    assert!(
        !root.join("auto-memory").exists(),
        "bare mode must not initialize default memory"
    );
}

#[test]
fn compatible_providers_get_the_selected_client_identity_and_no_cache_delimiter() {
    let dir = support::tempdir();
    let root = dir.path();
    initialize(root, Some("French"), true);
    const MODEL: &str = "fixture/third-party-model";
    const SUFFIX: &str = "operator-specified system suffix";
    let (url, server) = provider(4);
    for (format, flags) in [
        ("openai", vec!["--append-system-prompt", SUFFIX]),
        ("openai-responses", vec!["--append-system-prompt", SUFFIX]),
        ("openai", vec!["--bare"]),
        ("openai", vec!["--system-prompt", "exact replacement"]),
    ] {
        let mut flags = flags;
        flags.push("--no-session-persistence");
        success(&cli_for_model(
            root,
            root,
            &url,
            (format, MODEL),
            &flags,
            &[
                ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "0"),
                (
                    "CLAUDE_COWORK_MEMORY_EXTRA_GUIDELINES",
                    "fixture memory rule",
                ),
            ],
        ));
    }
    let requests = server.join().unwrap();
    let system_for = |body: &Value| -> String {
        body["instructions"]
            .as_str()
            .or_else(|| {
                body["messages"]
                    .as_array()?
                    .iter()
                    .find(|m| m["role"] == "system")?["content"]
                    .as_str()
            })
            .expect("compatible wire system prompt")
            .to_owned()
    };
    for (_, body) in &requests[..2] {
        assert_eq!(body["model"], MODEL);
        let prompt = system_for(body);
        assert!(prompt.starts_with("You are the coding agent in CodeNess"));
        assert!(prompt.contains(MODEL));
        assert!(prompt.contains("# Language\nAlways respond in French."));
        assert!(prompt.contains(&root.join("auto-memory").to_string_lossy()[..]));
        assert!(prompt.contains("fixture memory rule"));
        assert!(!prompt.contains("## Types of memory"));
        assert!(!prompt.contains("Anthropic's official CLI"));
        assert!(!prompt.contains("most recent Claude model family"));
        assert!(!prompt.contains("__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__"));
        assert!(prompt.ends_with(SUFFIX));
    }
    let bare = system_for(&requests[2].1);
    assert!(bare.starts_with("You are the coding agent in CodeNess"));
    assert!(bare.contains(&format!("CWD: {}", root.display())));
    assert!(!bare.contains("# System"));
    assert_eq!(system_for(&requests[3].1), "exact replacement");
}

#[test]
fn empty_custom_system_prompt_replaces_default_without_initializing_memory() {
    let dir = support::tempdir();
    let root = dir.path();
    initialize(root, Some("French"), true);
    let (url, server) = provider(1);
    success(&cli(
        root,
        root,
        &url,
        &[
            "--system-prompt",
            "",
            "--session-id",
            "b3c4d5e6-b1c2-4a97-8cb3-c4d5e6f70819",
        ],
        &[("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "0")],
    ));
    let requests = server.join().unwrap();
    assert_eq!(system(&requests[0].1), "");
    assert!(
        !root.join("auto-memory").exists(),
        "empty replacement must bypass the default memory builder"
    );
    assert_current_date_context(&requests[0].1);
    let session = stored(root, "b3c4d5e6-b1c2-4a97-8cb3-c4d5e6f70819");
    let messages = session["messages"].as_array().unwrap();
    let systems: Vec<_> = messages
        .iter()
        .filter(|message| message["role"] == "system")
        .collect();
    assert_eq!(
        systems.len(),
        1,
        "an empty custom replacement is still explicit session state"
    );
    assert_eq!(systems[0]["content"], "");
    assert!(
        session["metadata"]
            .get("default_system_prompt_append")
            .is_none()
    );
}

#[test]
fn default_auto_memory_is_prompt_guidance_and_request_only_index_context() {
    let dir = support::tempdir();
    let root = dir.path();
    initialize(root, None, true);
    write(
        &root.join("auto-memory/MEMORY.md"),
        "AUTO-INDEX-FIXTURE: remember this fixture.",
    );
    let (url, server) = provider(1);
    success(&cli(
        root,
        root,
        &url,
        &["--session-id", "c4d5e6f7-c2d3-4ba8-9dc4-d5e6f708192a"],
        &[
            ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "0"),
            ("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "false"),
        ],
    ));
    let requests = server.join().unwrap();
    let prompt = system(&requests[0].1);
    assert!(prompt.contains("You have a persistent, file-based memory system"));
    assert!(prompt.contains(&root.join("auto-memory").to_string_lossy().to_string()));
    assert!(
        !prompt.contains("AUTO-INDEX-FIXTURE"),
        "auto-memory index belongs to context, not the system section"
    );
    let meta = assert_current_date_context(&requests[0].1);
    assert_eq!(meta.lines().filter(|line| *line == "# claudeMd").count(), 1);
    assert_eq!(meta.matches("AUTO-INDEX-FIXTURE").count(), 1);
    let session = stored(root, "c4d5e6f7-c2d3-4ba8-9dc4-d5e6f708192a");
    assert_no_default_or_meta_snapshot(&session);
    assert!(!session.to_string().contains("AUTO-INDEX-FIXTURE"));
}

#[test]
fn default_append_is_two_newlines_and_only_suffix_metadata_survives_resume() {
    let dir = support::tempdir();
    let root = dir.path();
    initialize(root, None, false);
    let suffix = "APPEND-ONLY-FIXTURE";
    let (url, server) = provider(3);
    success(&cli(
        root,
        root,
        &url,
        &[
            "--session-id",
            "d5e6f7a8-d3e4-4cb9-8ed5-e6f708192a3b",
            "--append-system-prompt",
            suffix,
        ],
        &[],
    ));
    let first = stored(root, "d5e6f7a8-d3e4-4cb9-8ed5-e6f708192a3b");
    assert_no_default_or_meta_snapshot(&first);
    assert_eq!(first["metadata"]["default_system_prompt_append"], suffix);
    success(&cli(
        root,
        root,
        &url,
        &[
            "--resume",
            "d5e6f7a8-d3e4-4cb9-8ed5-e6f708192a3b",
            "--append-system-prompt",
            suffix,
        ],
        &[],
    ));
    success(&cli(
        root,
        root,
        &url,
        &["--resume", "d5e6f7a8-d3e4-4cb9-8ed5-e6f708192a3b"],
        &[],
    ));
    let requests = server.join().unwrap();
    for (_, body) in requests {
        let prompt = system(&body);
        assert!(prompt.contains("# System"));
        assert!(prompt.contains("# Environment"));
        assert!(
            prompt.ends_with(&format!("\n\n{suffix}")),
            "append-only must follow the full generated default"
        );
        assert_eq!(
            prompt.matches(suffix).count(),
            1,
            "same resume suffix must not be duplicated"
        );
        assert_current_date_context(&body);
        assert_eq!(prompt.lines().filter(|line| *line == "# System").count(), 1);
        assert_eq!(
            prompt
                .lines()
                .filter(|line| *line == "# Environment")
                .count(),
            1
        );
    }
    assert_no_default_or_meta_snapshot(&stored(root, "d5e6f7a8-d3e4-4cb9-8ed5-e6f708192a3b"));
    let rejected = cli(
        root,
        root,
        "http://127.0.0.1:9",
        &[
            "--resume",
            "d5e6f7a8-d3e4-4cb9-8ed5-e6f708192a3b",
            "--append-system-prompt",
            "DIFFERENT-SUFFIX",
        ],
        &[],
    );
    assert!(!rejected.status.success());
    assert!(
        String::from_utf8_lossy(&rejected.stderr)
            .contains("cannot apply a new --append-system-prompt to a resumed session")
    );
    assert_eq!(
        stored(root, "d5e6f7a8-d3e4-4cb9-8ed5-e6f708192a3b")["metadata"]["default_system_prompt_append"],
        suffix
    );
}

#[test]
fn default_resume_rebuilds_cwd_language_mcp_and_request_only_context() {
    let dir = support::tempdir();
    let root = dir.path();
    initialize(root, Some("French"), false);
    let nested = root.join("nested");
    fs::create_dir_all(&nested).unwrap();
    let config = mcp_config(root, "MCP-FIRST-FIXTURE");
    let (url, server) = provider(2);
    success(&cli(
        root,
        root,
        &url,
        &[
            "--session-id",
            "e6f7a8b9-e4f5-4dca-9fe6-f708192a3b4c",
            "--mcp-config",
            config.to_str().unwrap(),
        ],
        &[],
    ));
    assert_no_default_or_meta_snapshot(&stored(root, "e6f7a8b9-e4f5-4dca-9fe6-f708192a3b4c"));
    initialize(root, Some("German"), false);
    write(&root.join("mcp-instructions.txt"), "MCP-RESUMED-FIXTURE");
    success(&cli(
        &nested,
        root,
        &url,
        &[
            "--resume",
            "e6f7a8b9-e4f5-4dca-9fe6-f708192a3b4c",
            "--mcp-config",
            config.to_str().unwrap(),
        ],
        &[],
    ));
    let requests = server.join().unwrap();
    let first = system(&requests[0].1);
    let second = system(&requests[1].1);
    assert!(first.contains(&format!("Primary working directory: {}", root.display())));
    assert!(first.contains("# Language\nAlways respond in French."));
    assert!(first.contains("MCP-FIRST-FIXTURE"));
    assert!(second.contains(&format!("Primary working directory: {}", nested.display())));
    assert!(second.contains("# Language\nAlways respond in German."));
    assert!(!second.contains("# Language\nAlways respond in French."));
    assert!(second.contains("## catalog\nMCP-RESUMED-FIXTURE"));
    assert!(!second.contains("MCP-FIRST-FIXTURE"));
    assert_current_date_context(&requests[0].1);
    assert_current_date_context(&requests[1].1);
    for (_, body) in &requests {
        let prompt = system(body);
        assert_eq!(prompt.matches("# Language\nAlways respond in ").count(), 1);
        assert_eq!(prompt.matches("# MCP Server Instructions").count(), 1);
        assert_eq!(request_text(body).matches(SKILLS_HEADING).count(), 1);
        assert_eq!(request_text(body).matches("# currentDate").count(), 1);
    }
    let session = stored(root, "e6f7a8b9-e4f5-4dca-9fe6-f708192a3b4c");
    assert_no_default_or_meta_snapshot(&session);
    assert!(
        session["metadata"]
            .get("default_system_prompt_append")
            .is_none()
    );
}

#[test]
fn custom_system_prompt_is_the_only_persisted_system_message() {
    let dir = support::tempdir();
    let root = dir.path();
    initialize(root, Some("French"), false);
    let replacement = "CUSTOM-SYSTEM-FIXTURE";
    let (url, server) = provider(2);
    success(&cli(
        root,
        root,
        &url,
        &[
            "--session-id",
            "f7a8b9c0-f5a6-4edb-8af7-08192a3b4c5d",
            "--system-prompt",
            replacement,
        ],
        &[],
    ));
    success(&cli(
        root,
        root,
        &url,
        &["--resume", "f7a8b9c0-f5a6-4edb-8af7-08192a3b4c5d"],
        &[],
    ));
    let requests = server.join().unwrap();
    for (_, body) in requests {
        assert_eq!(system(&body), replacement);
        assert_current_date_context(&body);
        assert_eq!(reminders(&body, SKILLS_HEADING).len(), 1);
        assert_eq!(request_text(&body).matches(SKILLS_HEADING).count(), 1);
    }
    let session = stored(root, "f7a8b9c0-f5a6-4edb-8af7-08192a3b4c5d");
    let systems: Vec<_> = session["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "system")
        .collect();
    assert_eq!(systems.len(), 1);
    assert_eq!(systems[0]["content"], replacement);
    assert!(
        session["metadata"]
            .get("default_system_prompt_append")
            .is_none()
    );
}

#[test]
fn real_user_invocable_skill_enables_the_source_skill_guidance() {
    let dir = support::tempdir();
    let root = dir.path();
    initialize(root, None, false);
    write(
        &root.join(".codeness/skills/fixture-guide/SKILL.md"),
        "---\nname: fixture-guide\ndescription: A user-invocable fixture skill\n---\nSKILL-GUIDE-FIXTURE.",
    );
    let (url, server) = provider(1);
    success(&cli(
        root,
        root,
        &url,
        &["--allowed-tools", "Skill", "--no-session-persistence"],
        &[],
    ));
    let requests = server.join().unwrap();
    let body = &requests[0].1;
    assert!(
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "Skill")
    );
    let prompt = system(body);
    assert!(prompt.contains("# Session-specific guidance"));
    assert!(prompt.contains(
        "/<skill-name> (e.g., /commit) is shorthand for users to invoke a user-invocable skill."
    ));
    assert!(prompt.contains("Use the Skill tool to execute them. IMPORTANT: Only use Skill for skills listed in its user-invocable skills section - do not guess or use built-in CLI commands."));
    assert!(
        !prompt.contains("SKILL-GUIDE-FIXTURE."),
        "available skills are not eagerly invoked"
    );
}

#[test]
fn model_invocable_hidden_skill_still_enables_source_skill_guidance() {
    let dir = support::tempdir();
    let root = dir.path();
    initialize(root, None, false);
    write(
        &root.join(".codeness/skills/hidden-fixture/SKILL.md"),
        "---\nname: hidden-fixture\ndescription: A model-invocable hidden fixture skill\nuser-invocable: false\n---\nHIDDEN-SKILL-FIXTURE.",
    );
    let (url, server) = provider(1);
    success(&cli(
        root,
        root,
        &url,
        &["--allowed-tools", "Skill", "--no-session-persistence"],
        &[],
    ));
    let requests = server.join().unwrap();
    let body = &requests[0].1;
    assert!(
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "Skill")
    );
    let prompt = system(body);
    assert!(prompt.contains("# Session-specific guidance"));
    assert!(prompt.contains(
        "/<skill-name> (e.g., /commit) is shorthand for users to invoke a user-invocable skill."
    ));
    assert!(prompt.contains("Use the Skill tool to execute them. IMPORTANT: Only use Skill for skills listed in its user-invocable skills section - do not guess or use built-in CLI commands."));
    assert!(
        !prompt.contains("HIDDEN-SKILL-FIXTURE."),
        "model-invocable hidden skills are available, not eagerly invoked"
    );
}

#[test]
fn manifest_enabled_forced_plugin_style_reaches_the_parent_request() {
    let dir = support::tempdir();
    let root = dir.path();
    initialize(root, None, false);
    let settings_path = root.join("config/settings.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
    settings["outputStyle"] = json!("Learning");
    write(&settings_path, &settings.to_string());
    let plugin = root.join("style-plugin");
    write(
        &plugin.join(".claude-plugin/plugin.json"),
        &json!({"name":"theme","version":"1.0.0","outputStyles":"./styles"}).to_string(),
    );
    let style_body = "PLUGIN-STYLE-FIXTURE: compose terse status reports.";
    write(
        &plugin.join("styles/forced.md"),
        &format!(
            "---\nname: Forced\nforce-for-plugin: true\nkeep-coding-instructions: true\n---\n{style_body}"
        ),
    );
    let (url, server) = provider(1);
    success(&cli(
        root,
        root,
        &url,
        &[
            "--plugin-dir",
            plugin.to_str().unwrap(),
            "--no-session-persistence",
        ],
        &[],
    ));
    let requests = server.join().unwrap();
    let prompt = system(&requests[0].1);
    assert!(prompt.contains(
        "according to your \"Output Style\" below, which describes how you should respond to user queries."
    ));
    assert!(prompt.contains(&format!("# Output Style: theme:Forced\n{style_body}")));
    assert_eq!(prompt.matches(style_body).count(), 1);
    assert!(!prompt.contains("# Output Style: Learning"));
    // The source plugin loader ignores keep-coding-instructions, unlike a
    // user style. This proves the real plugin path, not a generic style load.
    assert!(!prompt.contains("# Doing tasks"));
    assert!(prompt.contains("# System"));
    assert!(prompt.contains("# Environment"));
    assert_current_date_context(&requests[0].1);
}

#[test]
fn same_type_skills_duplicate_is_not_hidden_by_distinct_request_context() {
    let dir = support::tempdir();
    let request = json!({"messages":[{"role":"user","content":[
        {"type":"text","text":"<system-reminder>\nAs you answer the user's questions, you can use the following context:\n# currentDate\nToday's date is 2026-12-01.\n</system-reminder>"},
        {"type":"text","text":"<system-reminder>\nThe following skills are available for use with the Skill tool:\n\n- alpha: fixture\n</system-reminder>"},
        {"type":"text","text":"<system-reminder>\nThe following skills are available for use with the Skill tool:\n\n- alpha: fixture\n</system-reminder>"}
    ]}]});
    let blocks = user_text_blocks(&request).collect::<Vec<_>>();
    assert_eq!(blocks.len(), 3);
    let context_count = blocks
        .iter()
        .filter(|block| {
            reminder_body(block).is_some_and(|body| body.lines().next() == Some(CONTEXT_HEADING))
        })
        .count();
    assert_eq!(
        context_count, 1,
        "distinct currentDate context remains valid"
    );
    let skills_count = blocks
        .iter()
        .filter(|block| {
            reminder_body(block).is_some_and(|body| body.lines().next() == Some(SKILLS_HEADING))
        })
        .count();
    assert_eq!(
        skills_count, 2,
        "duplicate skills reminder must not be counted as one by deduplicating its label"
    );
}
