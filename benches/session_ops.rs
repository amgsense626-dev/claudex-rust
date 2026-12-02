use criterion::{BenchmarkId, Criterion, black_box, criterion_group, criterion_main};
use serde_json::json;
use std::time::Duration;

// Benchmark session metadata serialization
fn bench_session_metadata_serialization(c: &mut Criterion) {
    let mut group = c.benchmark_group("session_metadata_serialization");

    let metadata_sizes = vec![
        (
            "minimal",
            json!({
                "id": "session_123",
                "created_at": "2026-11-28T00:00:00Z",
                "model": "claude-opus-5-5"
            }),
        ),
        (
            "standard",
            json!({
                "id": "session_456",
                "created_at": "2026-11-28T00:00:00Z",
                "updated_at": "2026-11-28T01:00:00Z",
                "model": "claude-opus-5-5",
                "title": "Test Session",
                "working_directory": "/path/to/project",
                "token_usage": {
                    "input_tokens": 1000,
                    "output_tokens": 500,
                    "cache_read_tokens": 200
                }
            }),
        ),
        (
            "full",
            json!({
                "id": "session_789",
                "created_at": "2026-11-28T00:00:00Z",
                "updated_at": "2026-11-28T01:00:00Z",
                "model": "claude-opus-5-5",
                "title": "Full Session with All Metadata",
                "working_directory": "/path/to/large/project",
                "token_usage": {
                    "input_tokens": 50000,
                    "output_tokens": 25000,
                    "cache_read_tokens": 10000
                },
                "files_accessed": vec!["file1.rs", "file2.rs", "file3.rs"],
                "commands_executed": 25,
                "turn_count": 15
            }),
        ),
    ];

    for (name, metadata) in metadata_sizes {
        group.bench_with_input(
            BenchmarkId::from_parameter(name),
            &metadata,
            |b, metadata| {
                b.iter(|| black_box(serde_json::to_string(metadata).unwrap()));
            },
        );
    }

    group.finish();
}

// Benchmark message history serialization
fn bench_message_history_serialization(c: &mut Criterion) {
    let mut group = c.benchmark_group("message_history_serialization");

    let small_history = vec![
        json!({"role": "user", "content": "Hello"}),
        json!({"role": "assistant", "content": "Hi there!"}),
    ];

    let medium_history: Vec<_> = (0..10)
        .flat_map(|i| {
            vec![
                json!({"role": "user", "content": format!("Message {}", i)}),
                json!({"role": "assistant", "content": format!("Response {}", i)}),
            ]
        })
        .collect();

    let large_history: Vec<_> = (0..50)
        .flat_map(|i| {
            vec![
                json!({"role": "user", "content": format!("Message {}", i)}),
                json!({"role": "assistant", "content": "Response ".repeat(100)}),
            ]
        })
        .collect();

    group.bench_function("small_2_messages", |b| {
        b.iter(|| black_box(serde_json::to_string(&small_history).unwrap()));
    });

    group.bench_function("medium_20_messages", |b| {
        b.iter(|| black_box(serde_json::to_string(&medium_history).unwrap()));
    });

    group.bench_function("large_100_messages", |b| {
        b.iter(|| black_box(serde_json::to_string(&large_history).unwrap()));
    });

    group.finish();
}

// Benchmark session state management
fn bench_session_state_operations(c: &mut Criterion) {
    let mut group = c.benchmark_group("session_state_operations");

    group.bench_function("create_session_id", |b| {
        b.iter(|| black_box(format!("session_{}", uuid_simple())));
    });

    group.bench_function("parse_session_id", |b| {
        b.iter(|| {
            let id = "session_123abc456def";
            black_box(id.strip_prefix("session_").unwrap())
        });
    });

    group.bench_function("validate_session_id", |b| {
        b.iter(|| {
            let id = "session_123abc456def";
            black_box(id.starts_with("session_") && id.len() > 8)
        });
    });

    group.finish();
}

// Simple UUID generation for benchmarking
fn uuid_simple() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hash, Hasher};

    let mut hasher = RandomState::new().build_hasher();
    std::time::SystemTime::now().hash(&mut hasher);
    format!("{:x}", hasher.finish())
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .measurement_time(Duration::from_secs(10))
        .sample_size(100);
    targets = bench_session_metadata_serialization, bench_message_history_serialization, bench_session_state_operations
}

criterion_main!(benches);
