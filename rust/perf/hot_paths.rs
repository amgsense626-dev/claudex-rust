//! Synthetic, network-free probes for the local hot paths reported by this
//! lane. The probes are tests rather than Criterion targets because this
//! package is a single binary crate: an external benchmark target cannot see
//! the crate's private modules without duplicating them.
//!
//! Run with:
//!
//! ```text
//! cargo test --bin codeness --features hot-path-probes perf::hot_paths -- --nocapture
//! ```
//!
//! Each probe builds its fixture before timing, warms once, then prints the
//! median of a few runs. The assertions pin the semantic result; the printed
//! numbers are the baseline/after comparison. No network, credentials, paid
//! calls, or provider fixtures are involved.

use std::hint::black_box;
use std::time::{Duration, Instant};

use crate::api::{ContentBlock, RichMessage};
use crate::attachments::{
    FileState, FileStateCache, ReminderEnv, TurnMessage, collect_recent_successful_tools,
    get_task_reminder_attachments, get_todo_reminder_attachments, turn_messages_from_rich_history,
};
use crate::collapse_read_search::{
    AssistantBody, AssistantContent, FrameCollapseEnv, Fullscreen, RenderableMessage,
    collapse_read_search_groups,
};
use crate::compact::{EstimatorBlock, estimate_message_tokens, rough_token_count};
use crate::context_breakdown::{
    BreakdownBlock, BreakdownMessage, MessageRole, approximate_message_breakdown,
};
use crate::streaming_tool_executor::{
    Completion, InterruptBehavior, StreamingToolExecutor, ToolSpec,
};
use crate::tools::{ToolCall, ToolResult, tool_result_budget};

fn measure(name: &str, iterations: usize, mut operation: impl FnMut()) {
    black_box(operation());
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let started = Instant::now();
        operation();
        samples.push(started.elapsed());
    }
    samples.sort_unstable();
    let median = samples[samples.len() / 2];
    eprintln!(
        "PERF {name}: median={:?} min={:?} max={:?} iterations={iterations}",
        median,
        samples[0],
        samples[samples.len() - 1]
    );
}

fn tool_use(id: String, name: &str, input: serde_json::Value) -> ContentBlock {
    ContentBlock::ToolUse(ToolCall {
        id,
        name: name.to_owned(),
        input,
    })
}

fn tool_result(id: String, content: &str) -> ContentBlock {
    ContentBlock::ToolResult(ToolResult::success(id, content))
}

#[test]
fn bench_cli_startup_parse() {
    let argv = vec![
        "codeness".to_owned(),
        "-p".to_owned(),
        "synthetic startup probe".to_owned(),
        "--model".to_owned(),
        "claude-sonnet-4-5".to_owned(),
    ];
    assert!(crate::cli_args::parse_with_explicit(&argv).is_ok());
    measure("cli_startup_parse", 100, || {
        let _ = black_box(crate::cli_args::parse_with_explicit(black_box(&argv)));
    });
}

#[test]
fn bench_token_estimation() {
    let messages: Vec<Vec<EstimatorBlock>> = (0..2_000)
        .map(|index| {
            vec![
                EstimatorBlock::Text("x".repeat(512)),
                EstimatorBlock::ToolUse {
                    name: "Read".to_owned(),
                    input: serde_json::json!({
                        "file_path": format!("E:\\repo\\file-{index}.rs"),
                        "offset": index,
                        "limit": 2000
                    }),
                },
                EstimatorBlock::ToolResult(Some(crate::compact::ToolResultContent::Text(
                    "y".repeat(2048),
                ))),
            ]
        })
        .collect();
    let expected = estimate_message_tokens(&messages);
    assert!(expected > 0);
    measure("token_estimation_2k_messages", 10, || {
        assert_eq!(
            black_box(estimate_message_tokens(black_box(&messages))),
            expected
        );
    });
}

#[test]
fn bench_rough_token_count_ascii() {
    let ascii = "x".repeat(1 << 20);
    let expected = 1 << 18;
    assert_eq!(rough_token_count(&ascii), expected);
    measure("rough_token_count_ascii_1m", 50, || {
        assert_eq!(black_box(rough_token_count(black_box(&ascii))), expected);
    });
}

#[test]
fn bench_context_breakdown_scan() {
    let mut messages = Vec::with_capacity(8_000);
    for index in 0..4_000 {
        let id = format!("call-{index}");
        messages.push(BreakdownMessage::blocks(
            MessageRole::Assistant,
            vec![BreakdownBlock::ToolUse {
                id: id.clone(),
                name: "Read".to_owned(),
                input: serde_json::json!({"file_path": format!("/file-{index}.rs")}),
            }],
        ));
        messages.push(BreakdownMessage::blocks(
            MessageRole::User,
            vec![BreakdownBlock::ToolResult {
                tool_use_id: Some(id),
                content: Some(serde_json::Value::String("z".repeat(256))),
            }],
        ));
    }
    let expected = approximate_message_breakdown(&messages);
    assert_eq!(expected.tool_calls_by_type.len(), 1);
    assert!(expected.tool_calls_by_type[0].result_tokens > 0);
    measure("context_breakdown_4k_results", 5, || {
        black_box(approximate_message_breakdown(black_box(&messages)));
    });
}

#[test]
fn bench_tool_result_budget_scan() {
    let mut messages = Vec::with_capacity(2_000);
    for group in 0..1_000 {
        let mut uses = Vec::with_capacity(8);
        let mut results = Vec::with_capacity(8);
        for offset in 0..8 {
            let id = format!("tool-{group}-{offset}");
            uses.push(tool_use(
                id.clone(),
                "Bash",
                serde_json::json!({"command": "true"}),
            ));
            results.push(tool_result(id, "0123456789abcdef"));
        }
        messages.push(RichMessage {
            role: "assistant".to_owned(),
            content: uses,
            is_meta: None,
        });
        messages.push(RichMessage {
            role: "user".to_owned(),
            content: results,
            is_meta: None,
        });
    }
    let skip = tool_result_budget::skip_tool_names(&["Read"]);
    let expected_candidates = 8_000;
    measure("tool_result_budget_8k_results", 5, || {
        let mut state = tool_result_budget::create_content_replacement_state();
        let report = tool_result_budget::enforce_tool_result_budget(
            &mut messages,
            &mut state,
            &skip,
            200_000,
            None,
        );
        assert_eq!(report.messages_over_budget, 0);
        assert_eq!(state.seen_ids.len(), expected_candidates);
    });
}

#[test]
fn bench_attachment_recent_tool_scan() {
    let mut history = Vec::with_capacity(8_001);
    for index in 0..4_000 {
        let id = format!("recent-{index}");
        history.push(TurnMessage::assistant_tool_use(&id, "Read"));
        history.push(TurnMessage::tool_result(&id, false));
    }
    history.push(TurnMessage::human("latest"));
    let last = history.last().expect("human turn");
    assert_eq!(
        collect_recent_successful_tools(&history, Some(last)),
        vec!["Read".to_owned()]
    );
    measure("attachment_recent_tools_4k", 3, || {
        black_box(collect_recent_successful_tools(
            black_box(&history),
            Some(last),
        ));
    });
}

#[test]
fn bench_attachment_reminder_scans() {
    let mut history = Vec::with_capacity(20_000);
    for index in 0..20_000 {
        history.push(TurnMessage::assistant_tool_use(
            &format!("scan-{index}"),
            "Read",
        ));
    }
    let env = ReminderEnv {
        has_todo_write: true,
        has_task_update: true,
        todo_v2_enabled: true,
        ..ReminderEnv::default()
    };
    let todos = serde_json::Value::Array(Vec::new());
    let tasks: Vec<serde_json::Value> = Vec::new();
    let todo = get_todo_reminder_attachments(&history, &env, &todos);
    let task = get_task_reminder_attachments(&history, &env, &tasks);
    assert_eq!(todo.len(), 1);
    assert_eq!(task.len(), 1);
    measure("attachment_reminder_scans_20k", 20, || {
        black_box(get_todo_reminder_attachments(
            black_box(&history),
            black_box(&env),
            black_box(&todos),
        ));
        black_box(get_task_reminder_attachments(
            black_box(&history),
            black_box(&env),
            black_box(&tasks),
        ));
    });
}

#[test]
fn bench_turn_history_conversion() {
    let mut history = Vec::with_capacity(20_000);
    for index in 0..10_000 {
        history.push(RichMessage::user(format!("prompt {index}")));
        history.push(RichMessage {
            role: "assistant".to_owned(),
            content: vec![
                tool_use(
                    format!("call-{index}"),
                    "Read",
                    serde_json::json!({"file_path": format!("/file-{index}.rs")}),
                ),
                tool_result(format!("call-{index}"), "ok"),
            ],
            is_meta: None,
        });
    }
    let turns = turn_messages_from_rich_history(&history);
    assert_eq!(turns.len(), history.len());
    measure("turn_history_conversion_20k", 10, || {
        black_box(turn_messages_from_rich_history(black_box(&history)));
    });
}

#[test]
fn bench_tool_pairing_wide_turn() {
    const CALLS: usize = 4_000;
    let mut history = Vec::with_capacity(2);
    history.push(RichMessage {
        role: "assistant".to_owned(),
        content: (0..CALLS)
            .map(|index| tool_use(format!("pair-{index}"), "Read", serde_json::json!({})))
            .collect(),
        is_meta: None,
    });
    history.push(RichMessage {
        role: "user".to_owned(),
        content: (0..CALLS)
            .map(|index| tool_result(format!("pair-{index}"), "ok"))
            .collect(),
        is_meta: None,
    });
    let (repaired, repair) = crate::tool_pairing::ensure_tool_result_pairing(&history);
    assert_eq!(repaired.len(), 2);
    assert!(!repair.any());
    measure("tool_pairing_4k_parallel", 10, || {
        let (repaired, repair) =
            crate::tool_pairing::ensure_tool_result_pairing(black_box(&history));
        assert_eq!(repaired.len(), 2);
        assert!(!repair.any());
    });
}

#[test]
fn bench_streaming_executor_add_and_drain() {
    const TOOLS: usize = 2_000;
    let spec = ToolSpec {
        known: true,
        concurrency_safe: true,
        interrupt_behavior: InterruptBehavior::Block,
    };
    measure("streaming_executor_2k_add_start_drain", 5, || {
        let mut executor = StreamingToolExecutor::<()>::new();
        for index in 0..TOOLS {
            executor.add_tool(
                ToolCall {
                    id: format!("exec-{index}"),
                    name: "Read".to_owned(),
                    input: serde_json::json!({}),
                },
                spec,
            );
        }
        for _ in 0..TOOLS {
            let start = executor.start_ready_safe().expect("safe tool starts");
            executor.complete(Completion::new(
                start.id.clone(),
                ToolResult::success(&start.id, "ok"),
            ));
        }
        let drained = executor.finish();
        assert_eq!(drained.len(), TOOLS);
    });
}

#[test]
fn bench_collapse_read_search_grouping() {
    let messages: Vec<RenderableMessage> = (0..4_000)
        .map(|index| RenderableMessage::Assistant {
            uuid: format!("assistant-{index}"),
            timestamp: serde_json::Value::Null,
            message: AssistantBody {
                content: vec![AssistantContent {
                    r#type: "tool_use".to_owned(),
                    id: format!("read-{index}"),
                    name: "Read".to_owned(),
                    input: serde_json::json!({"file_path": format!("/file-{index}.rs")}),
                    text: String::new(),
                }],
            },
        })
        .collect();
    let env = FrameCollapseEnv::default();
    let outputs = collapse_read_search_groups(&messages, &env, Fullscreen(false));
    assert_eq!(outputs.len(), 1);
    assert!(matches!(
        outputs.first(),
        Some(crate::collapse_read_search::CollapseOutput::Group(group))
            if group.messages.len() == messages.len()
    ));
    measure("collapse_read_search_4k", 10, || {
        black_box(collapse_read_search_groups(
            black_box(&messages),
            black_box(&env),
            Fullscreen(false),
        ));
    });
}

#[test]
fn bench_file_state_cache_bounds() {
    let keys: Vec<String> = (0..5_000)
        .map(|index| format!("perf/cache-{index}.txt"))
        .collect();
    measure("file_state_cache_5k_sets_gets", 5, || {
        let mut cache = FileStateCache::new();
        for (index, key) in keys.iter().enumerate() {
            cache.set(
                key,
                FileState {
                    content: format!("{index:08}"),
                    timestamp: index as f64,
                    offset: None,
                    limit: None,
                    is_partial_view: None,
                },
            );
        }
        for key in &keys {
            black_box(cache.get(key));
        }
        assert_eq!(cache.len(), crate::attachments::READ_FILE_STATE_CACHE_SIZE);
    });
}

#[test]
fn hot_path_probe_duration_stays_bounded() {
    let started = Instant::now();
    let messages: Vec<Vec<EstimatorBlock>> = vec![vec![EstimatorBlock::Text("x".repeat(4096))]];
    black_box(estimate_message_tokens(&messages));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "a single small token estimate should not take a second"
    );
}
