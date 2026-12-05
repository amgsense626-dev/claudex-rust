//! Live-legacy drift pin for the `is_memory_file_access` corpus (lane r56-memfile).
//!
//! ## What this pins, and what it cannot
//!
//! `rust/memory_file_detection.rs` is a module of the `codeness` BINARY, and
//! `Cargo.toml` declares a `[[bin]]` with no `[lib]`. An integration test
//! therefore cannot `use codeness::…` to call the Rust predicate — the same
//! structural fact `tests/api_protocol_verification.rs:9` records for its own
//! subject. So this file does NOT re-run the Rust side; the 27 in-module tests
//! already do that against the corpus, and restating those expectations here
//! would only create a second copy to drift.
//!
//! What only a `tests/` file CAN do is execute legacy. The two halves form one
//! chain, each link tested where it is testable:
//!
//! ```text
//!   Rust == corpus           (memory_file_access_matches_the_real_legacy_composition,
//!                             in rust/memory_file_detection.rs)
//!   live legacy == corpus    (this file)
//!   therefore  Rust == live legacy, for every corpus row
//! ```
//!
//! The corpus was captured once (`.lane/probe/ismem2.mjs`, `ismem3.mjs`). A
//! one-time capture is a transcription: it freezes what legacy did on
//! 2026-10-25 and stays green after someone edits `sessionFileAccessHooks.ts`.
//! Asking the real module at test time removes that failure mode.
//!
//! ## Why a missing environment is a FAILURE here, not a skip
//!
//! The first version of this file returned `None` from `replay()` when it could
//! not find bun or the legacy tree, and printed a note. Every comparison then
//! no-opped while `cargo test` reported `4 passed` in 0.01 s — a fixture that
//! verified nothing and looked like it verified everything. Both halves of that
//! bug were real and are documented on [`bun_program`] and [`legacy_root`]. So
//! an unrunnable comparison panics with what to set instead. The repo's whole
//! premise is that the TypeScript is the specification and is present; a
//! differential test that can silently decline to differentiate is worse than no
//! test.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Where the legacy TypeScript tree lives: a directory holding `src/` AND
/// `node_modules`. bun resolves `zod/v4` — reached transitively through the tool
/// schemas — from the imported file's own tree, so the tree must have
/// dependencies installed, which a lane worktree does not.
///
/// Found via `git --git-common-dir`, which names mainline's `.git` from any
/// worktree. A parent-directory walk cannot work here: a lane lives at
/// `E:/agent/doge-lanes/<lane>` and mainline at `E:/agent/doge-code-main`, so no
/// ancestor of the former contains the latter — the first version of this
/// function walked parents for exactly that pair and skipped everything.
/// `CODENESS_LEGACY_ROOT` overrides.
fn legacy_root() -> PathBuf {
    if let Some(from_env) = std::env::var_os("CODENESS_LEGACY_ROOT") {
        let candidate = PathBuf::from(&from_env);
        assert!(
            is_legacy_tree(&candidate),
            "CODENESS_LEGACY_ROOT={} is not a legacy tree (needs \
             src/utils/sessionFileAccessHooks.ts and node_modules/zod)",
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
    let common = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let common = Path::new(&common).to_path_buf();
    let common = if common.is_absolute() {
        common
    } else {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(&common)
    };
    // `<root>/.git` for a plain checkout, and a linked worktree's common dir is
    // `<mainline>/.git` already — either way, one parent up is the repo root.
    let root = common
        .parent()
        .unwrap_or_else(|| panic!("{} has no parent", common.display()))
        .to_path_buf();
    assert!(
        is_legacy_tree(&root),
        "{} is not a legacy tree (needs src/utils/sessionFileAccessHooks.ts and \
         node_modules/zod). Set CODENESS_LEGACY_ROOT to the checkout that has them \
         — a lane worktree tracks src/ but never had bun install run in it.",
        root.display()
    );
    root
}

/// `git` is not on PATH by default on this box (`.loop/r55-lanes/PREFLIGHT.md`
/// §1), so the pinned mingit copy is tried before whatever PATH resolution finds.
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

fn is_legacy_tree(root: &Path) -> bool {
    root.join("src")
        .join("utils")
        .join("sessionFileAccessHooks.ts")
        .is_file()
        && root.join("node_modules").join("zod").is_dir()
}

/// The bun executable.
///
/// On this box `bun` on PATH is a POSIX sh shim (`~/AppData/Roaming/npm/bun`)
/// with a `.cmd` beside it, and neither is spawnable by `CreateProcess` — so
/// `Command::new("bun")` fails. The real binary is one `node_modules` hop below
/// the shim's own directory, which is where the shim's last line execs it from.
/// `CODENESS_LEGACY_BUN` overrides; a `bun.exe` directly on PATH wins otherwise.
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
         not optional, because a differential test that declines to \
         differentiate reports a false green."
    )
}

fn golden_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/memory_file_access_oracle.jsonl")
}

/// One replay of the corpus through the real module.
struct Replay {
    /// `(row index, legacy's current answer)` for every row legacy answered.
    answers: Vec<(usize, bool)>,
    /// Rows legacy threw on, or answered with something that is not a boolean.
    errors: Vec<String>,
    /// Rows the driver reported handling at all.
    rows: usize,
}

/// Execute the driver. Panics with the actionable reason if the environment
/// cannot run it — see the module header for why that is deliberate.
fn replay(corpus_root: &Path) -> Replay {
    let legacy = legacy_root();
    let bun = bun_program();
    let driver =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/memory_file_access_legacy_driver.mjs");
    assert!(driver.is_file(), "{} is missing", driver.display());
    let probe_root = corpus_root.join("probe");
    std::fs::create_dir_all(&probe_root).expect("probe root is creatable");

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
    let mut errors = Vec::new();
    let mut rows = 0usize;
    let mut saw_done = false;
    for line in &out_lines {
        let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if record.get("done").and_then(serde_json::Value::as_bool) == Some(true) {
            rows = record
                .get("rows")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0) as usize;
            saw_done = true;
            continue;
        }
        let Some(index) = record.get("i").and_then(serde_json::Value::as_u64) else {
            continue;
        };
        match record.get("expected").and_then(serde_json::Value::as_bool) {
            Some(value) => answers.push((index as usize, value)),
            None => errors.push(format!(
                "row {}: {}",
                index,
                record
                    .get("error")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("?")
            )),
        }
    }
    assert!(
        saw_done,
        "the legacy driver never reported completion; its output was:\n{}",
        out_lines.join("\n")
    );
    Replay {
        answers,
        errors,
        rows,
    }
}

/// The corpus, read to a line index and compared against. The in-module
/// `memory_file_access_matches_the_real_legacy_composition` is the half that
/// compares Rust to this file; this file's rows are matched by POSITION, which is
/// why the driver replays the corpus itself rather than a list restated here.
fn corpus() -> Vec<(String, serde_json::Value, bool, String)> {
    let text = std::fs::read_to_string(golden_path())
        .unwrap_or_else(|e| panic!("{} must be readable: {e}", golden_path().display()));
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let record: serde_json::Value = serde_json::from_str(l).expect("corpus row is JSON");
            (
                record
                    .get("tool")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                record
                    .get("input")
                    .cloned()
                    .expect("corpus row has an input"),
                record
                    .get("expected")
                    .and_then(serde_json::Value::as_bool)
                    .expect("corpus row's expected is a bool"),
                record
                    .get("why")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            )
        })
        .collect()
}

/// The load-bearing one: legacy's CURRENT answer for every row must equal what
/// the corpus records. If it does not, the composition moved under the port and
/// `is_memory_file_access` now pins a stale legacy.
#[test]
fn the_corpus_still_describes_what_legacy_answers() {
    let dir = tempfile::tempdir().expect("temp dir");
    let replay = replay(dir.path());
    let rows = corpus();
    assert_eq!(
        replay.rows,
        rows.len(),
        "the driver handled {} rows but the corpus holds {}",
        replay.rows,
        rows.len()
    );
    assert_eq!(
        replay.answers.len(),
        rows.len(),
        "{} of {} rows went unanswerled: {:?}",
        replay.errors.len(),
        rows.len(),
        replay.errors
    );
    assert!(
        replay.errors.is_empty(),
        "legacy threw or answered non-booleanly for {} rows: {:?}",
        replay.errors.len(),
        replay.errors
    );
    let drift: Vec<String> = replay
        .answers
        .iter()
        .filter_map(|(index, current)| {
            let (tool, input, recorded, why) = rows.get(*index)?;
            (*current != *recorded).then(|| {
                format!(
                    "  row {index}  {tool} {input}\n    corpus records \
                     {recorded} ({why}), legacy NOW says {current}"
                )
            })
        })
        .collect();
    assert!(
        drift.is_empty(),
        "{} of {} corpus rows no longer match live legacy — the Rust port is \
         pinning a legacy that has moved:\n{}",
        drift.len(),
        rows.len(),
        drift.join("\n")
    );
}

/// The true/false split, measured from live legacy and compared against the
/// split the corpus RECORDS — derived from the file rather than restated as a
/// literal here. The absolute counts are pinned once, in
/// `MEMORY_ACCESS_ORACLE_ROWS`/`_TRUE` inside `rust/memory_file_detection.rs`;
/// repeating them here would only create a second copy to drift, which is the
/// failure this lane hit when the corpus grew from 85 to 91 rows.
#[test]
fn live_legacy_answer_split_matches_the_recorded_split() {
    let dir = tempfile::tempdir().expect("temp dir");
    let replay = replay(dir.path());
    let rows = corpus();
    let live_trues = replay.answers.iter().filter(|(_, value)| *value).count();
    let recorded_trues = rows.iter().filter(|(_, _, expected, _)| *expected).count();
    assert_eq!(
        replay.answers.len(),
        rows.len(),
        "legacy answered {} rows, the corpus holds {}",
        replay.answers.len(),
        rows.len()
    );
    assert_eq!(
        live_trues, recorded_trues,
        "live legacy answers true for {live_trues} rows, the corpus records \
         {recorded_trues}"
    );
    // Non-triviality: a corpus that collapsed to a handful of rows would satisfy
    // the above vacuously, so hold the floor the in-module constants establish.
    assert!(
        rows.len() >= 90 && live_trues >= 30,
        "the corpus shrank to {} rows / {live_trues} true — this fixture must be \
         differentiating a real set of shapes, and the absolute counts are pinned \
         in rust/memory_file_detection.rs",
        rows.len(),
    );
}

/// Which half of the chain this run actually exercised, printed rather than
/// assumed — the lesson of this file's first version, which reported 4 passes
/// for 0 comparisons. A panic here means the environment lost the ability to
/// run legacy; it does not mean the port drifted.
#[test]
fn the_live_legacy_half_ran_and_saw_every_row() {
    let dir = tempfile::tempdir().expect("temp dir");
    let replay = replay(dir.path());
    let rows = corpus();
    assert_eq!(replay.answers.len(), rows.len());
    assert_eq!(replay.rows, rows.len());
    eprintln!(
        "live-legacy half RAN: {} rows compared against {}",
        replay.answers.len(),
        legacy_root().display()
    );
}

/// The corpus is well-formed independently of any answer, so a truncated
/// regeneration is caught with a usable message rather than as a row-count
/// surprise inside the comparison. Every member tool must appear, or the corpus
/// could pass by exercising only Read.
#[test]
fn corpus_rows_are_well_formed_and_cover_every_member_tool() {
    let rows = corpus();
    assert!(
        rows.len() >= 90,
        "the corpus must hold every captured row, found {}",
        rows.len()
    );
    for (tool, input, _, _) in &rows {
        let _ = tool;
        assert!(
            input.is_object() || input.is_null() || input.is_array() || input.is_string(),
            "a corpus input must be a plausible tool_use payload, got {input}"
        );
    }
    for tool in ["Read", "Grep", "Glob", "Edit", "Write"] {
        assert!(
            rows.iter().any(|(t, _, _, _)| t == tool),
            "no corpus row exercises {tool} at all"
        );
        assert!(
            rows.iter()
                .any(|(t, _, expected, _)| t == tool && *expected),
            "no corpus row proves {tool} can answer TRUE — that arm could be \
             dead and a corpus-wide pass would not notice"
        );
    }
    for tool in ["Bash", "TodoWrite"] {
        assert!(
            rows.iter()
                .any(|(t, _, expected, _)| t == tool && !*expected),
            "no corpus row proves {tool} is not a member"
        );
    }
    // And the discriminating shapes, named so a regeneration that quietly drops
    // one cannot pass on the strength of the rest.
    let has = |needle: &str| {
        rows.iter()
            .any(|(_, input, _, _)| input.to_string().contains(needle))
    };
    for needle in [
        "\"bogus\"",
        "\"offset\":2.5",
        "\"glob\":\"**/session-memory/*.md\"",
        "\"pattern\":\"**/session-memory/*.md\"",
        "{TREC}",
        "{AUTO}",
    ] {
        assert!(
            has(needle),
            "the corpus lost the rows carrying {needle:?}; those are the ones \
             that separate this port from a lax file_path lookup"
        );
    }
}
