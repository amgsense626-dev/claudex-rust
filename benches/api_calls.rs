use criterion::{black_box, criterion_group, criterion_main, Criterion, BenchmarkId};
use serde_json::json;
use std::time::Duration;

// Benchmark JSON serialization for API requests
fn bench_api_request_serialization(c: &mut Criterion) {
    let mut group = c.benchmark_group("api_request_serialization");

    let small_request = json!({
        "model": "claude-opus-5-5",
        "messages": [{"role": "user", "content": "Hello"}],
        "max_tokens": 1024
    });

    let medium_request = json!({
        "model": "claude-opus-5-5",
        "messages": [
            {"role": "user", "content": "Hello"},
            {"role": "assistant", "content": "Hi there!"},
            {"role": "user", "content": "How are you?"}
        ],
        "max_tokens": 4096,
        "temperature": 1.0,
        "tools": []
    });

    let large_request = json!({
        "model": "claude-opus-5-5",
        "messages": vec![json!({"role": "user", "content": "x".repeat(1000)})],
        "max_tokens": 8192,
        "temperature": 1.0,
        "tools": vec![json!({"name": "tool", "description": "desc", "input_schema": {}})],
        "metadata": {"user_id": "test"}
    });

    group.bench_function("small", |b| {
        b.iter(|| {
            black_box(serde_json::to_string(&small_request).unwrap())
        });
    });

    group.bench_function("medium", |b| {
        b.iter(|| {
            black_box(serde_json::to_string(&medium_request).unwrap())
        });
    });

    group.bench_function("large", |b| {
        b.iter(|| {
            black_box(serde_json::to_string(&large_request).unwrap())
        });
    });

    group.finish();
}

// Benchmark JSON deserialization for API responses
fn bench_api_response_deserialization(c: &mut Criterion) {
    let mut group = c.benchmark_group("api_response_deserialization");

    let small_response = r#"{"id":"msg_123","type":"message","role":"assistant","content":[{"type":"text","text":"Hello"}],"model":"claude-opus-5-5","usage":{"input_tokens":10,"output_tokens":5}}"#;

    let medium_response = r#"{"id":"msg_456","type":"message","role":"assistant","content":[{"type":"text","text":"This is a longer response that contains more text and would be typical of a real conversation."}],"model":"claude-opus-5-5","usage":{"input_tokens":50,"output_tokens":30}}"#;

    group.bench_function("small", |b| {
        b.iter(|| {
            black_box(serde_json::from_str::<serde_json::Value>(small_response).unwrap())
        });
    });

    group.bench_function("medium", |b| {
        b.iter(|| {
            black_box(serde_json::from_str::<serde_json::Value>(medium_response).unwrap())
        });
    });

    group.finish();
}

// Benchmark tool schema validation
fn bench_tool_schema_validation(c: &mut Criterion) {
    let mut group = c.benchmark_group("tool_schema_validation");

    let tool_schemas = vec![
        ("simple", json!({
            "type": "object",
            "properties": {
                "name": {"type": "string"}
            }
        })),
        ("complex", json!({
            "type": "object",
            "properties": {
                "file_path": {"type": "string"},
                "old_string": {"type": "string"},
                "new_string": {"type": "string"},
                "replace_all": {"type": "boolean", "default": false}
            },
            "required": ["file_path", "old_string", "new_string"]
        })),
    ];

    for (name, schema) in tool_schemas {
        group.bench_with_input(BenchmarkId::from_parameter(name), &schema, |b, schema| {
            b.iter(|| {
                black_box(schema.to_string())
            });
        });
    }

    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .measurement_time(Duration::from_secs(10))
        .sample_size(100);
    targets = bench_api_request_serialization, bench_api_response_deserialization, bench_tool_schema_validation
}

criterion_main!(benches);
