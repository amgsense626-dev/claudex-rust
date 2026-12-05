use super::*;

const MODEL: &str = "compat/error-history-fixture";
const FIRST_PROMPT: &str = "first prompt ending in a provider output cut";
const FOLLOW_UP: &str = "fresh prompt after provider failure";
const PRIVATE_REASONING: &str = "private-reasoning-must-not-reach-next-turn-61";
const FOLLOW_UP_ANSWER: &str = "FOLLOW-UP-ANSWER-AFTER-CUT";

#[test]
fn failed_output_cut_does_not_leak_reasoning_or_break_the_next_tui_turn() {
    let provider = ScriptedProvider::with_responses(
        TcpListener::bind("127.0.0.1:0").unwrap(),
        vec![
            ScriptedReply::ok(serde_json::json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "partial answer before the cut",
                        "reasoning_content": PRIVATE_REASONING
                    },
                    "finish_reason": "length"
                }]
            })),
            ScriptedReply {
                status: "502 Bad Gateway",
                request_id: Some("req-output-cut-follow-up-61"),
                body: serde_json::json!({
                    "error": {
                        "type": "invalid_request_error",
                        "message": "synthetic rejection of the continuation"
                    }
                }),
            },
            ScriptedReply::ok(assistant_text(FOLLOW_UP_ANSWER)),
        ],
    );

    let (cwd, config) = trusted_tui_scratch("api-error-history");
    let config_path = config.join("config.json");
    let mut config_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
    config_json["current_provider_id"] = serde_json::json!("gateway");
    config_json["providers"] = serde_json::json!([{
        "id": "gateway",
        "name": "Fixture Chat",
        "api_format": "openai",
        "model": MODEL,
        "base_url": provider.address.clone(),
        "api_key_env": "CODENESS_FIXTURE_KEY"
    }]);
    std::fs::write(&config_path, serde_json::to_vec(&config_json).unwrap()).unwrap();

    let extra_env = [
        ("CODENESS_FIXTURE_KEY", "sk-local-only"),
        ("CODENESS_MAX_RETRIES", "0"),
        ("CLAUDE_CODE_MAX_RETRIES", "0"),
        ("CLAUDE_CODE_MAX_RETRIES", "0"),
        ("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION", "0"),
        ("CLAUDE_CODE_EXTRA_BODY", "{}"),
        ("HTTP_PROXY", "http://127.0.0.1:9"),
        ("HTTPS_PROXY", "http://127.0.0.1:9"),
        ("ALL_PROXY", "http://127.0.0.1:9"),
        ("NO_PROXY", "127.0.0.1,localhost"),
    ];
    let env = isolated_env_with(&config, &cwd, &extra_env);
    let executable = binary();
    let executable = executable.to_string_lossy();
    let command = command_line(&[executable.as_ref(), "--effort", "high"]);
    let size = PtySize::new(110, 28).unwrap();
    let mut session = PtySession::spawn_with_env(&command, &cwd, size, env.as_deref())
        .expect("the TUI child must start in the loopback fixture");
    let mut capture = ResizeCapture::new(size);
    capture.wait(&mut session, "initial composer", |view| {
        view.contains(PROMPT_FOOTER)
    });

    session
        .write_input(format!("{FIRST_PROMPT}\r").as_bytes())
        .unwrap();
    let first: serde_json::Value = serde_json::from_slice(
        &provider
            .requests
            .recv_timeout(Duration::from_secs(15))
            .expect("the first prompt must reach the provider"),
    )
    .unwrap();
    assert!(first["messages"].to_string().contains(FIRST_PROMPT));

    let continuation: serde_json::Value = serde_json::from_slice(
        &provider
            .requests
            .recv_timeout(Duration::from_secs(15))
            .expect("the output cut must trigger a continuation request"),
    )
    .unwrap();
    let continuation_messages = continuation["messages"].to_string();
    assert!(
        continuation_messages.contains(PRIVATE_REASONING),
        "the continuation must contain the reasoning block belonging to the cut"
    );
    assert!(
        continuation_messages.contains("partial answer before the cut"),
        "the continuation request must follow the output-cut response"
    );

    capture.wait(
        &mut session,
        "provider continuation error and prompt",
        |view| view.contains("Request failed:") && view.contains(PROMPT_FOOTER),
    );
    session
        .write_input(format!("{FOLLOW_UP}\r").as_bytes())
        .unwrap();

    let next: serde_json::Value = serde_json::from_slice(
        &provider
            .requests
            .recv_timeout(Duration::from_secs(15))
            .expect("the follow-up prompt must reach the provider"),
    )
    .unwrap();
    let next_messages = next["messages"].to_string();
    assert!(next_messages.contains(FOLLOW_UP), "{next_messages}");
    assert!(
        !next_messages.contains(PRIVATE_REASONING),
        "failed-turn reasoning leaked into the next request: {next_messages}"
    );

    let view = capture.wait(&mut session, "successful follow-up", |view| {
        view.contains(FOLLOW_UP_ANSWER) && view.contains(PROMPT_FOOTER)
    });
    assert!(
        !view.contains("rich session history with reasoning is not aligned with visible turns"),
        "the follow-up hit the history alignment error: {view}"
    );

    let (bytes, code) = quit_with_exit_command(&mut session, capture.bytes);
    assert_eq!(code, 0, "{}", sample(&bytes));
    assert!(
        provider.requests.try_recv().is_err(),
        "the failed continuation or follow-up caused an unexpected provider request"
    );
}
