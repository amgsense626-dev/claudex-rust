use criterion::{BenchmarkId, Criterion, black_box, criterion_group, criterion_main};
use serde_json::json;
use std::time::Duration;

// Benchmark MCP tool request parsing
fn bench_mcp_tool_parsing(c: &mut Criterion) {
    let mut group = c.benchmark_group("mcp_tool_parsing");

    let tool_calls = vec![
        (
            "read",
            json!({
                "name": "Read",
                "input": {"file_path": "/path/to/file.rs"}
            }),
        ),
        (
            "edit",
            json!({
                "name": "Edit",
                "input": {
                    "file_path": "/path/to/file.rs",
                    "old_string": "old code",
                    "new_string": "new code"
                }
            }),
        ),
        (
            "bash",
            json!({
                "name": "Bash",
                "input": {
                    "command": "ls -la",
                    "description": "List files"
                }
            }),
        ),
    ];

    for (name, tool_call) in tool_calls {
        group.bench_with_input(
            BenchmarkId::from_parameter(name),
            &tool_call,
            |b, tool_call| {
                b.iter(|| black_box(serde_json::to_string(tool_call).unwrap()));
            },
        );
    }

    group.finish();
}

// Benchmark MCP tool response formatting
fn bench_mcp_tool_response(c: &mut Criterion) {
    let mut group = c.benchmark_group("mcp_tool_response");

    let responses = vec![
        (
            "success_small",
            json!({
                "content": [{"type": "text", "text": "File read successfully"}]
            }),
        ),
        (
            "success_large",
            json!({
                "content": [{"type": "text", "text": "x".repeat(10000)}]
            }),
        ),
        (
            "error",
            json!({
                "content": [{"type": "text", "text": "Error: file not found"}],
                "isError": true
            }),
        ),
    ];

    for (name, response) in responses {
        group.bench_with_input(
            BenchmarkId::from_parameter(name),
            &response,
            |b, response| {
                b.iter(|| black_box(serde_json::to_string(response).unwrap()));
            },
        );
    }

    group.finish();
}

// Benchmark MCP tool validation
fn bench_mcp_tool_validation(c: &mut Criterion) {
    let mut group = c.benchmark_group("mcp_tool_validation");

    let valid_tools = vec!["Read", "Write", "Edit", "Bash", "Grep", "Glob"];
    let invalid_tools = vec!["InvalidTool", "NotATool", "FakeTool"];

    group.bench_function("valid_tools", |b| {
        b.iter(|| {
            for tool in &valid_tools {
                black_box(tool.len() > 0 && tool.chars().next().unwrap().is_uppercase());
            }
        });
    });

    group.bench_function("invalid_tools", |b| {
        b.iter(|| {
            for tool in &invalid_tools {
                black_box(valid_tools.contains(tool));
            }
        });
    });

    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .measurement_time(Duration::from_secs(10))
        .sample_size(100);
    targets = bench_mcp_tool_parsing, bench_mcp_tool_response, bench_mcp_tool_validation
}

criterion_main!(benches);
