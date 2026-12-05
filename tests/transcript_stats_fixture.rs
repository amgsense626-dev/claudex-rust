//! Live-legacy drift pin for `getTranscriptStats()` — lane r58-stats.
//!
//! Subject: legacy `getTranscriptStats()` (`src/utils/attribution.ts:251-282`),
//! ported into `rust/session.rs` as `transcript_stats` / `transcript_stats_from_jsonl`
//! and the two private counters (`countUserPromptsFromEntries` `:171-177`,
//! `countMemoryFileAccessFromEntries` `:225-243`).
//!
//! ## The two-half chain, and why each half lives where it does
//!
//! `rust/*.rs` are modules of the `codeness` BINARY (`Cargo.toml` declares a
//! `[[bin]]` with no `[lib]`), so an integration test CANNOT `use codeness::…` to
//! call the Rust port — the same structural fact
//! `tests/memory_file_wiring_fixture.rs` records for its subject. So the halves
//! split by what each can reach:
//!
//! ```text
//!   Rust      == corpus   (transcript_stats::rust_matches_the_captured_corpus,
//!                           in rust/session.rs's own #[cfg(test)] mod)
//!   live TS   == corpus   (live_legacy_still_answers_the_golden, THIS FILE)
//!   therefore Rust == live TS, for every corpus row
//! ```
//!
//! Neither half decides what correct is — the live module did, at capture time AND
//! at test time. That removes the transcription failure mode a frozen golden has:
//! if someone edits `attribution.ts:225-243` so a sidechain assistant stops
//! counting, THIS file goes red even though the in-module half still matches the
//! frozen numbers.
//!
//! ## Why the driver reports the whole string, not just two numbers
//!
//! `getTranscriptStats` is module-private (`:251`, not exported — grep shows the
//! only exports in the file are `AttributionTexts`, `getAttributionTexts`,
//! `countUserPromptsInMessages` and `getEnhancedPRAttribution`). So the live half
//! goes through the CONSUMER, which is also how the feature is observed. Comparing
//! the full `getEnhancedPRAttribution` output therefore pins `:364`'s AND-gate and
//! `:370-374`'s suffix interpolation on the same rows, not only the counters.
//!
//! ## Why an unrunnable environment is a FAILURE here, not a skip
//!
//! A differential test that can silently decline to differentiate is worse than no
//! test: the sibling fixture's first version returned `None` when it could not find
//! bun, printed a note, and cargo reported `4 passed` in 0.01 s while verifying
//! nothing. Both [`bun_program`] and [`legacy_root`] panic with what to set instead.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Where the legacy TypeScript tree lives: a directory holding `src/` AND
/// `node_modules`. bun resolves `zod/v4` — reached transitively through the tool
/// schemas the predicate uses — from the imported file's own tree, so the tree must
/// have dependencies installed, which a lane worktree does not.
///
/// Found via `git --git-common-dir`, which names mainline's `.git` from any
/// worktree. A parent-directory walk cannot work here: a lane lives at
/// `E:/agent/doge-lanes/<lane>` and mainline at `E:/agent/doge-code-main`, so no
/// ancestor of the former contains the latter. `CODENESS_LEGACY_ROOT` overrides.
fn legacy_root() -> PathBuf {
    if let Some(from_env) = std::env::var_os("CODENESS_LEGACY_ROOT") {
        let candidate = PathBuf::from(&from_env);
        assert!(
            is_legacy_tree(&candidate),
            "CODENESS_LEGACY_ROOT={} is not a legacy tree (needs \
             src/utils/attribution.ts and node_modules/zod)",
            candidate.display()
        );
        return candidate;
    }
    let output = Command::new(git_program())
        .arg("-C")
        .arg(env!("CARGO_MANIFEST_DIR"))
        .args(["rev-parse", "--git-common-dir"])
        .output()
        .expect("`git rev-parse --git-common-dir` must run: this lane's tree is a worktree");
    assert!(
        output.status.success(),
        "git named a non-zero exit; cannot locate the legacy tree"
    );
    let common = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let common = if common.is_absolute() {
        common
    } else {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(&common)
    };
    let root = common
        .parent()
        .unwrap_or_else(|| panic!("{} has no parent", common.display()))
        .to_path_buf();
    assert!(
        is_legacy_tree(&root),
        "{} is not a legacy tree (needs src/utils/attribution.ts and \
         node_modules/zod). Set CODENESS_LEGACY_ROOT to the checkout that has \
         them — a lane worktree tracks src/ but never had bun install run in it.",
        root.display()
    );
    root
}

fn is_legacy_tree(root: &Path) -> bool {
    root.join("src")
        .join("utils")
        .join("attribution.ts")
        .is_file()
        && root.join("node_modules").join("zod").is_dir()
}

/// `git` is not on PATH by default on this box (`.loop/r55-lanes/PREFLIGHT.md` §1),
/// so the pinned mingit copy is tried before whatever PATH resolution finds.
fn git_program() -> std::ffi::OsString {
    for candidate in [
        r"E:\tools\mingit\cmd\git.exe",
        "/e/tools/mingit/cmd/git",
        "/e/tools/mingit/cmd/git.exe",
    ] {
        if Path::new(candidate).is_file() {
            return candidate.into();
        }
    }
    "git".into()
}

/// The bun executable.
///
/// On this box `bun` on PATH is a POSIX sh shim (`~/AppData/Roaming/npm/bun`) with
/// a `.cmd` beside it, and neither is spawnable by `CreateProcess` — so
/// `Command::new("bun")` fails. The real binary is one `node_modules` hop below the
/// shim's own directory. `CODENESS_LEGACY_BUN` overrides; a `bun.exe` directly on
/// PATH wins otherwise.
fn bun_program() -> PathBuf {
    if let Some(from_env) = std::env::var_os("CODENESS_LEGACY_BUN") {
        let candidate = PathBuf::from(&from_env);
        assert!(
            candidate.is_file(),
            "CODENESS_LEGACY_BUN={candidate:?} is not a file"
        );
        return candidate;
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    if let Some(hit) = dirs
        .iter()
        .map(|d| d.join("bun.exe"))
        .find(|exe| exe.is_file())
    {
        return hit;
    }
    for dir in &dirs {
        if dir.join("bun").is_file() || dir.join("bun.cmd").is_file() {
            let exe = dir
                .join("node_modules")
                .join("bun")
                .join("bin")
                .join("bun.exe");
            if exe.is_file() {
                return exe;
            }
        }
    }
    panic!(
        "no spawnable bun found on PATH (a POSIX sh shim is not one). Set \
         CODENESS_LEGACY_BUN to bun.exe — the live-legacy half of this fixture is \
         not optional, because a differential test that declines to differentiate \
         reports a false green."
    )
}

fn golden_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/transcript_stats_oracle.jsonl")
}

/// One row's captured expectation, from the golden's `expected` object.
#[derive(Debug)]
struct Captured {
    label: String,
    /// The full string `getEnhancedPRAttribution` produced at capture time.
    text: String,
    prompt_count: Option<u64>,
    memory_access_count: Option<u64>,
    claude_percent: Option<u64>,
}

/// What live legacy produced for one row, this run.
#[derive(Debug)]
struct Answer {
    text: String,
    prompt_count: Option<u64>,
    memory_access_count: Option<u64>,
    claude_percent: Option<u64>,
}

/// Read the golden's captured side. The `note` header row is skipped.
fn captured_rows() -> Vec<Captured> {
    let path = golden_path();
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("golden {} must be readable: {e}", path.display()));
    let mut rows = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let record: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("golden line is not JSON ({e}): {line}"));
        if record.get("kind").and_then(serde_json::Value::as_str) == Some("note") {
            continue;
        }
        let expected = record
            .get("expected")
            .unwrap_or_else(|| panic!("golden row has no `expected`: {record}"));
        rows.push(Captured {
            label: record
                .get("label")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("<missing label>")
                .to_owned(),
            text: expected
                .get("text")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_owned(),
            prompt_count: expected
                .get("prompt_count")
                .and_then(serde_json::Value::as_u64),
            memory_access_count: expected
                .get("memory_access_count")
                .and_then(serde_json::Value::as_u64),
            claude_percent: expected
                .get("claude_percent")
                .and_then(serde_json::Value::as_u64),
        });
    }
    assert!(
        rows.len() >= 30,
        "the corpus has {} rows; the generator wrote 36. Refusing a partial pin.",
        rows.len()
    );
    rows
}

/// Execute the driver. Panics with the actionable reason if the environment cannot
/// run it — see the module header for why that is deliberate.
fn replay() -> Vec<(String, Answer)> {
    let legacy = legacy_root();
    let bun = bun_program();
    let driver =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/transcript_stats_legacy_driver.mjs");
    assert!(driver.is_file(), "{} is missing", driver.display());

    // A fresh probe root per run: the driver writes the synthetic config home and
    // one transcript file per row into it, and reuses nothing from a previous run.
    let probe_root = std::env::temp_dir().join(format!(
        "codeness-transcript-stats-live-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&probe_root).expect("the probe root is creatable");

    let mut child = Command::new(&bun)
        .arg("run")
        .arg(&driver)
        .arg(&legacy)
        .arg(golden_path())
        .arg(&probe_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("cannot spawn {} : {e}", bun.display()));

    // Drain stdout line by line on this thread, then wait: holding the pipe open
    // across `wait()` is how a chatty child deadlocks the parent.
    let mut out_lines = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        for line in std::io::BufReader::new(stdout).lines() {
            match line {
                Ok(line) => out_lines.push(line),
                Err(e) => panic!("reading the legacy driver's stdout: {e}"),
            }
        }
    }
    let status = child.wait().expect("the legacy driver was waited on");
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = std::io::Read::read_to_string(&mut pipe, &mut stderr);
    }
    assert!(
        status.success(),
        "the legacy driver exited {} — an import-time throw in real legacy is a \
         genuine failure, not something to skip. stderr:\n{stderr}\nstdout:\n{}",
        status.code().unwrap_or(-1),
        out_lines.join("\n")
    );

    let mut answers = Vec::new();
    let mut saw_done = false;
    for line in &out_lines {
        let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if record.get("done").and_then(|v| v.as_bool()) == Some(true) {
            saw_done = true;
            continue;
        }
        let Some(label) = record.get("label").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if let Some(error) = record.get("error").and_then(serde_json::Value::as_str) {
            panic!(
                "live legacy THREW on corpus row {label}: {error}. A throw is not \
                 a drift to tolerate and not a skip: it means the row no longer \
                 reaches the counters."
            );
        }
        answers.push((
            label.to_owned(),
            Answer {
                text: record
                    .get("text")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                prompt_count: record
                    .get("prompt_count")
                    .and_then(serde_json::Value::as_u64),
                memory_access_count: record
                    .get("memory_access_count")
                    .and_then(serde_json::Value::as_u64),
                claude_percent: record
                    .get("claude_percent")
                    .and_then(serde_json::Value::as_u64),
            },
        ));
    }
    assert!(
        saw_done,
        "the driver never reported `done`; it produced {} line(s): {}",
        out_lines.len(),
        out_lines.join("\n")
    );
    std::fs::remove_dir_all(&probe_root).ok();
    answers
}

/// THE drift pin: live `getEnhancedPRAttribution` must still answer what the
/// golden captured, row for row, string for string.
#[test]
fn live_legacy_still_answers_the_golden() {
    let golden = captured_rows();
    let answers = replay();
    assert_eq!(
        answers.len(),
        golden.len(),
        "the driver answered {} row(s) but the golden has {}",
        answers.len(),
        golden.len()
    );

    let mut drift = Vec::new();
    for want in &golden {
        let got = answers
            .iter()
            .find(|(label, _)| label == &want.label)
            .unwrap_or_else(|| {
                panic!(
                    "row {} was not answered at all — the driver and the golden \
                     have diverged in row identity",
                    want.label
                )
            });
        let got = &got.1;
        if &got.text != &want.text {
            drift.push(format!(
                "row {}:\n    captured: {}\n    live:     {}",
                want.label, want.text, got.text
            ));
            continue;
        }
        // The string already pins everything the counters can say (it interpolates
        // both, plus the gate), but a per-field check makes a drift in ONE counter
        // that happens to leave the string equal impossible to hide — and names
        // which field moved.
        for (field, was, now) in [
            ("prompt_count", want.prompt_count, got.prompt_count),
            (
                "memory_access_count",
                want.memory_access_count,
                got.memory_access_count,
            ),
            ("claude_percent", want.claude_percent, got.claude_percent),
        ] {
            if was != now {
                drift.push(format!(
                    "row {}: {field} captured {was:?}, live {now:?}",
                    want.label
                ));
            }
        }
    }
    assert!(
        drift.is_empty(),
        "live legacy drifted from the golden on {} row(s):\n{}",
        drift.len(),
        drift.join("\n")
    );
}

/// A structural pin that costs no bun: the corpus must still CONTAIN the rows that
/// carry the two premise corrections this lane made. If someone prunes the corpus,
/// the asymmetry and the raw-reader decision stop being pinned and the in-module
/// half silently narrows. Naming the labels here is the cheapest guard.
#[test]
fn the_corpus_still_pins_the_two_measured_corrections() {
    let golden = captured_rows();
    let labels: Vec<&str> = golden.iter().map(|r| r.label.as_str()).collect();
    for needed in [
        // The sidechain asymmetry: `:172-175` filters, `:230` does not.
        "memory-access-on-a-sidechain-assistant-still-counts",
        // The raw-vs-typed reader decision: legacy never dedupes by uuid.
        "duplicate-uuid-entries",
        // Legacy CAN emit `0% 0-shotted …, N memories recalled` (for a transcript
        // with an assistant turn and no visible user turn), which is what the
        // r56 handoff's "legacy cannot produce that string" got wrong.
        "memory-only-with-no-visible-prompt-cannot-happen-in-legacy",
        // The post-boundary slice on the shape the fused reader does NOT truncate.
        "boundary-with-preserved-segment-slices-the-same-way",
    ] {
        assert!(
            labels.contains(&needed),
            "corpus row {needed:?} is gone; labels present: {labels:?}"
        );
    }

    // And the asymmetry must still be VISIBLE in the captured numbers, not just
    // present as a row: this is the one pair of rows where the two counters
    // disagree about sidechains, and it is the pair the four-surface wire's tests
    // will lean on.
    let sidechain = golden
        .iter()
        .find(|r| r.label == "memory-access-on-a-sidechain-assistant-still-counts")
        .expect("checked above");
    assert_eq!(
        sidechain.prompt_count,
        Some(0),
        "both user turns in that row are sidechain, so the prompt leg must see 0"
    );
    assert_eq!(
        sidechain.memory_access_count,
        Some(2),
        "and the memory leg must see both assistant reads, sidechain or not \
         (attribution.ts:230 has no isSidechain test)"
    );
}
