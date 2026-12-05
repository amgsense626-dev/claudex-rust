use super::{accept_with_deadline, read_request};
use serde_json::{Value, json};
use std::{
    io::Write,
    net::TcpListener,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const PARENT: &str = "Lab/Current.v2";

/// Each case is a real parent -> Agent -> child -> parent exchange. A parser
/// or permission failure cannot masquerade as a child request with the right fields.
fn chat_exchange(extra_args: &[&str], extra_env: &[(&str, &str)], arguments: Value) -> Vec<Value> {
    chat_exchange_with_settings(extra_args, extra_env, arguments, Value::Null)
}

fn chat_exchange_with_settings(
    extra_args: &[&str],
    extra_env: &[(&str, &str)],
    arguments: Value,
    settings: Value,
) -> Vec<Value> {
    chat_exchange_expect(extra_args, extra_env, arguments, settings, None)
}

fn chat_exchange_expect(
    extra_args: &[&str],
    extra_env: &[(&str, &str)],
    arguments: Value,
    settings: Value,
    refused: Option<&str>,
) -> Vec<Value> {
    let child_expected = refused.is_none();
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let config = dir.join("config");
    std::fs::create_dir(&config).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let profile = json!({"current_provider_id":"lab","providers":[{
        "id":"lab","name":"Local fixture","model":PARENT,"base_url":url,"api_format":"openai","api_key_env":"LAB_TEST_KEY"
    }]});
    std::fs::write(config.join("config.json"), profile.to_string()).unwrap();
    let settings_file = config.join("settings.json");
    let original_settings = (!settings.is_null()).then(|| settings.to_string());
    if let Some(original) = &original_settings {
        std::fs::write(&settings_file, original).unwrap();
    }
    let server = thread::spawn(move || {
        let message = |body: Value, stop: &str| json!({"choices":[{"index":0,"message":body,"finish_reason":stop}]});
        let call = json!({"id":"agent-controls-id","type":"function","function":{"name":"Agent","arguments":arguments.to_string()}});
        let mut replies = vec![message(
            json!({"role":"assistant","tool_calls":[call]}),
            "tool_calls",
        )];
        if child_expected {
            replies.push(message(
                json!({"role":"assistant","content":"child controls report"}),
                "stop",
            ));
        }
        replies.push(message(
            json!({"role":"assistant","content":"parent controls done"}),
            "stop",
        ));
        let mut requests = Vec::new();
        for reply in replies {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                let Some(mut socket) = accept_with_deadline(&listener, deadline) else {
                    return requests;
                };
                socket.set_nonblocking(false).unwrap();
                // Startup may preconnect without issuing a model request.
                let Some(body) = read_request(&mut socket) else {
                    continue;
                };
                requests.push(body);
                let payload = reply.to_string();
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{payload}", payload.len()).unwrap();
                break;
            }
        }
        requests
    });
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codeness"));
    cmd.env_clear();
    for key in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
    ] {
        cmd.env(key, dir.join("home"));
    }
    cmd.current_dir(dir)
        .env("CODENESS_CONFIG_DIR", &config)
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy"))
        .env("ANTHROPIC_BASE_URL", &url)
        .env("OPENAI_BASE_URL", &url)
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("ALL_PROXY", "http://127.0.0.1:1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("CODENESS_MAX_RETRIES", "0")
        .env("API_TIMEOUT_MS", "10000")
        .env("LAB_TEST_KEY", "local-fixture")
        .envs(extra_env.iter().copied())
        .args([
            "-p",
            "parent controls prompt",
            "--system-prompt",
            "Run the selected agent.",
            "--tools",
            "Agent",
            "--allowed-tools",
            "Agent",
        ])
        .args(extra_args)
        .stdin(Stdio::null());
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.join().unwrap();
    if let Some(original) = original_settings {
        assert_eq!(std::fs::read(&settings_file).unwrap(), original.as_bytes());
    }
    if let Some(reason) = refused {
        assert_eq!(requests.len(), 2, "refusal must never send a child request");
        assert!(requests.iter().all(|r| r["model"] == PARENT));
        let receipt = requests[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "tool" && m["tool_call_id"] == "agent-controls-id")
            .unwrap();
        assert!(
            receipt["content"]
                .to_string()
                .to_ascii_lowercase()
                .contains(reason),
            "{receipt}"
        );
        return requests;
    }
    assert_eq!(
        requests.len(),
        3,
        "missing Agent exchange: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let fields = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["function"]["name"] == "Agent")
        .unwrap()
        .pointer("/function/parameters/properties")
        .unwrap();
    assert!(fields["model"].get("enum").is_none());
    assert!(
        fields["effort"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("low"))
    );
    assert_eq!(requests[0]["model"], PARENT);
    assert_eq!(requests[2]["model"], PARENT);
    assert!(
        requests[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "user"
                && m["content"].to_string().contains("child controls prompt"))
    );
    assert!(
        requests[2]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool"
                && m["tool_call_id"] == "agent-controls-id"
                && m["content"].to_string().contains("child controls report"))
    );
    requests
}

fn args(agent: &str) -> Value {
    json!({"description":"check child controls","prompt":"child controls prompt","subagent_type":agent})
}

fn assert_chat(body: &Value, model: &str, enabled: bool, level: Option<&str>) {
    assert_eq!(body["model"], model);
    assert_eq!(body["enable_thinking"], enabled);
    assert_eq!(
        body.get("reasoning_effort"),
        level.map(Value::from).as_ref()
    );
    if !enabled {
        assert!(body.get("thinking_budget").is_none());
    }
}

const SPECIALIST: &str = r#"{"specialist":{"description":"Wire probe","prompt":"Child controls probe","effort":"medium","model":"Lab/Definition.v3"}}"#;

#[test]
fn agent_controls_explicit_tier_uses_only_its_current_profile() {
    let mut input = args("general-purpose");
    input["model_tier"] = "balance".into();
    let settings =
        json!({"modelSelection":{"balance":{"providerId":"lab", "model":"Lab/Balance.v3"}}});
    let requests = chat_exchange_with_settings(&[], &[], input, settings);
    assert_chat(&requests[1], "Lab/Balance.v3", true, None);
    let system = requests[1]["messages"][0]["content"].as_str().unwrap();
    assert!(system.starts_with("You are a coding agent in CodeNess."));
    assert!(system.contains("Complete the task fully"));
}

#[test]
fn a_custom_agent_shadowing_a_builtin_keeps_its_identity_on_chat() {
    let prompt = "You are an agent for Claude Code, Anthropic's official CLI for Claude.\nUser-defined role and wording.";
    let agents =
        json!({"general-purpose": {"description": "Team reviewer", "prompt": prompt}}).to_string();
    let requests = chat_exchange(&["--agents", &agents], &[], args("general-purpose"));
    let system = requests[1]["messages"][0]["content"]
        .as_str()
        .expect("agent system prompt is text");
    assert!(system.starts_with(prompt), "{system}");
    assert!(system.contains("Agent threads always have their cwd reset"));
    assert!(system.contains("Working directory:"));
}

#[test]
fn agent_controls_children_keep_an_explicit_parent_budget() {
    for (raw, expected) in [("2048", 2048), ("24000", 8191)] {
        let requests = chat_exchange(
            &["--max-thinking-tokens", raw],
            &[],
            args("general-purpose"),
        );
        for body in &requests {
            assert_chat(body, PARENT, true, None);
            assert_eq!(body["max_tokens"], 8192);
            assert_eq!(body["thinking_budget"], expected);
        }
    }
}

#[test]
fn agent_controls_inherit_the_active_profile_without_buying_a_level() {
    let requests = chat_exchange(&[], &[], args("statusline-setup"));
    for body in &requests {
        assert_chat(body, PARENT, true, None);
        assert!(body.get("thinking_budget").is_none());
    }
}

#[test]
fn agent_controls_raw_input_wins_without_mutating_parent_or_definition() {
    let mut input = args("specialist");
    input["model"] = "Lab/sonnet-Bridge:V2".into();
    input["effort"] = "low".into();
    let requests = chat_exchange(&["--agents", SPECIALIST, "--effort", "high"], &[], input);
    assert_chat(&requests[0], PARENT, true, Some("high"));
    assert_chat(&requests[1], "Lab/sonnet-Bridge:V2", true, Some("low"));
    assert_chat(&requests[2], PARENT, true, Some("high"));
}

#[test]
fn agent_controls_use_definition_effort_and_id_when_input_omits_them() {
    let requests = chat_exchange(
        &["--agents", SPECIALIST, "--effort", "low"],
        &[],
        args("specialist"),
    );
    assert_chat(&requests[1], "Lab/Definition.v3", true, Some("medium"));
}

#[test]
fn agent_controls_explicit_inherit_beats_definition_and_process_default() {
    let mut input = args("specialist");
    input["model"] = "inherit".into();
    let requests = chat_exchange(
        &["--agents", SPECIALIST],
        &[("CLAUDE_CODE_SUBAGENT_MODEL", "Lab/Default")],
        input,
    );
    assert_chat(&requests[1], PARENT, true, Some("medium"));
}

#[test]
fn cli_effort_none_auto_override_saved_levels_on_headless_requests() {
    let medium = &[("CLAUDE_CODE_EFFORT_LEVEL", "medium")][..];
    for (saved, flags, env, enabled, level) in [
        ("high", &[][..], &[][..], true, Some("high")),
        ("high", &["--effort", "AuTo"][..], &[], true, None),
        ("low", &["--effort=NoNe"][..], &[], false, None),
        (
            "high",
            &["--effort", "auto"][..],
            medium,
            true,
            Some("medium"),
        ),
        (
            "low",
            &["--effort", "none"][..],
            medium,
            true,
            Some("medium"),
        ),
        (
            "high",
            &["--effort", "auto", "--thinking", "disabled"][..],
            medium,
            false,
            None,
        ),
    ] {
        let requests = chat_exchange_with_settings(
            flags,
            env,
            args("general-purpose"),
            json!({"effortLevel":saved}),
        );
        for body in &requests {
            assert_chat(body, PARENT, enabled, level);
        }
    }
}

#[test]
fn agent_controls_parent_off_beats_explicit_child_effort() {
    let mut input = args("specialist");
    input["effort"] = "max".into();
    for flags in [
        &["--thinking", "disabled", "--effort", "high"][..],
        &["--effort", "none"][..],
    ] {
        let mut options = vec!["--agents", SPECIALIST];
        options.extend_from_slice(flags);
        let requests = chat_exchange(&options, &[], input.clone());
        assert_chat(&requests[1], "Lab/Definition.v3", false, None);
    }
}

#[test]
fn agent_model_ids_are_literal_and_do_not_follow_tier_mappings() {
    let settings = json!({"modelSelection": {
        "fast": "Lab/Fast", "balance": "Lab/Balance", "quality": "Lab/Quality"
    }});
    for id in ["fast", "Lab/sonnet-V3", "claude-opus-4-1-20250805"] {
        let mut input = args("general-purpose");
        input["model"] = json!(id);
        let requests =
            chat_exchange_with_settings(&["--effort", "medium"], &[], input, settings.clone());
        assert_chat(&requests[1], id, true, Some("medium"));
    }
}

#[test]
fn explicit_agent_aliases_outrank_family_migration_and_keep_policy_checks() {
    let settings = json!({
        "modelSelection":{"balance":{"providerId":"lab", "model":"Lab/Balance"},"quality":"Lab/Quality"},
        "modelAliases":{"sonnet":{"model":"Lab/Explicit:V3"}, "haiku":"quality", "literal":{"model":"OpUs"}},
        "availableModels":[PARENT,"Lab/Balance","Lab/Quality","Lab/Explicit:V3","OpUs"]
    });
    for (reference, migration, expected) in [
        ("SoNnEt", "0", "Lab/Explicit:V3"),
        ("sonnet", "1", "Lab/Explicit:V3"),
        ("haiku", "1", "Lab/Quality"),
        ("literal", "0", "OpUs"),
        ("fable", "1", "Lab/Quality"),
    ] {
        let mut input = args("general-purpose");
        input["model"] = json!(reference);
        let requests = chat_exchange_with_settings(
            &[],
            &[("CODENESS_LEGACY_MODEL_MIGRATION", migration)],
            input,
            settings.clone(),
        );
        assert_chat(&requests[1], expected, true, None);
    }
    for (reference, allowed, reason) in [
        ("fable", json!([PARENT, "fable"]), "retired model-family"),
        ("sonnet", json!([PARENT, "sonnet"]), "not allowed"),
    ] {
        let mut input = args("general-purpose");
        input["model"] = json!(reference);
        let mut policy = settings.clone();
        policy["availableModels"] = allowed;
        chat_exchange_expect(&[], &[], input, policy, Some(reason));
    }
    let definition =
        r#"{"reviewer":{"description":"Reviews changes", "prompt":"Review", "model":"sonnet"}}"#;
    let requests =
        chat_exchange_with_settings(&["--agents", definition], &[], args("reviewer"), settings);
    assert_eq!(requests[1]["model"], "Lab/Explicit:V3");

    let direct = chat_exchange_with_settings(
        &[],
        &[
            ("CODENESS_LEGACY_MODEL_MIGRATION", "1"),
            ("CLAUDE_CODE_SUBAGENT_MODEL", "sonnet"),
        ],
        args("general-purpose"),
        json!({"modelSelection":{"balance":"Lab/ShouldNotOverrideDeployment"}}),
    );
    assert_eq!(direct[1]["model"], "sonnet");
}

#[test]
fn neutral_model_tier_rejects_cross_provider_and_disallowed_targets_before_dispatch() {
    let mut input = args("general-purpose");
    input["model_tier"] = "fast".into();
    for (settings, reason) in [
        (
            json!({"modelSelection":{"fast":{"providerId":"other", "model":"elsewhere"}}}),
            "different or unverified provider",
        ),
        (
            json!({"availableModels":[PARENT], "modelSelection":{"fast":"Lab/NotListed"}}),
            "not allowed",
        ),
    ] {
        chat_exchange_expect(&[], &[], input.clone(), settings, Some(reason));
    }
}

#[test]
fn neutral_model_tier_maps_the_child_only_and_distinguishes_a_literal_id() {
    let settings = json!({"modelSelection":{
        "fast":{"providerId":"lab","model":"Lab/Mini.v2"},
        "balance":"Lab/Normal",
        "quality":{"providerId":"lab","model":"fast"}
    }});
    let definition =
        r#"{"specialist":{"description":"Tier probe","prompt":"Check it","modelTier":"balance"}}"#;
    for (selector, expect) in [
        (json!({}), "Lab/Normal"),
        (json!({"model_tier":"fast"}), "Lab/Mini.v2"),
        (json!({"model_tier":"quality"}), "fast"),
        (json!({"model":"fast"}), "fast"),
        (json!({"model":"inherit"}), PARENT),
    ] {
        let mut input = args("specialist");
        input
            .as_object_mut()
            .unwrap()
            .extend(selector.as_object().unwrap().clone());
        let requests = chat_exchange_with_settings(
            &["--agents", definition, "--effort", "low"],
            &[],
            input,
            settings.clone(),
        );
        let schema = requests[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["function"]["name"] == "Agent")
            .unwrap();
        assert_eq!(
            schema.pointer("/function/parameters/properties/model_tier/enum"),
            Some(&json!(["fast", "balance", "quality"]))
        );
        assert_chat(&requests[0], PARENT, true, Some("low"));
        assert_chat(&requests[1], expect, true, Some("low"));
        assert_chat(&requests[2], PARENT, true, Some("low"));
    }
    let mut input = args("general-purpose");
    input["model_tier"] = "fast".into();
    let requests = chat_exchange(&[], &[], input);
    assert_chat(&requests[1], PARENT, true, None);
}
