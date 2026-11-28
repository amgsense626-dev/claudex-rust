#![allow(dead_code)]

use criterion::{black_box, criterion_group, criterion_main, Criterion, BenchmarkId};
use std::time::Duration;

// Benchmark command parsing and validation
fn bench_command_parsing(c: &mut Criterion) {
    let mut group = c.benchmark_group("command_parsing");

    let commands = vec![
        "/help",
        "/clear",
        "/config model=opus",
        "/remember user preference: concise output",
        "/loop 5m check status",
    ];

    for cmd in commands {
        group.bench_with_input(BenchmarkId::from_parameter(cmd), &cmd, |b, &cmd| {
            b.iter(|| {
                // Parse command string
                black_box(cmd.split_whitespace().collect::<Vec<_>>())
            });
        });
    }

    group.finish();
}

// Benchmark command registry lookup
fn bench_command_lookup(c: &mut Criterion) {
    let mut group = c.benchmark_group("command_lookup");

    let commands = vec!["help", "clear", "config", "remember", "loop", "skills"];

    for cmd in commands {
        group.bench_with_input(BenchmarkId::from_parameter(cmd), &cmd, |b, &cmd| {
            b.iter(|| {
                // Simulate command registry lookup
                black_box(cmd.starts_with("h") || cmd.starts_with("c") || cmd.starts_with("l"))
            });
        });
    }

    group.finish();
}

// Benchmark response formatting
fn bench_response_formatting(c: &mut Criterion) {
    let mut group = c.benchmark_group("response_formatting");

    let short = "Command executed successfully.".to_string();
    let medium = "Command executed successfully.\n".repeat(10);
    let long = "Command executed successfully.\n".repeat(100);

    let responses = vec![
        ("short", short),
        ("medium", medium),
        ("long", long),
    ];

    for (name, response) in responses.iter() {
        group.bench_with_input(BenchmarkId::from_parameter(name), response, |b, response| {
            b.iter(|| {
                black_box(format!("Response: {}", response))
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
    targets = bench_command_parsing, bench_command_lookup, bench_response_formatting
}

criterion_main!(benches);
