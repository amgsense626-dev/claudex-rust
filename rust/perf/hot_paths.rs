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
use crate::attachments::{FileState, FileStateCache, TurnMessage, collect_recent_successful_tools};
use crate::compact::{EstimatorBlock, estimate_message_tokens};
use crate::context_breakdown::{
    BreakdownBlock, BreakdownMessage, MessageRole, approximate_message_breakdown,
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
