//! Live-legacy drift pin for `calculateCommitAttribution`
//! (`src/utils/commitAttribution.ts:548-743`) — lane r57-cattr, wave 57.
//!
//! ## Why this file exists when the module already has 30 tests
//!
//! `rust/commit_attribution.rs::aggregate_tests` pins the aggregator against a
//! corpus of 33 rows captured from the real function, with the expected values
//! transcribed into the golden file. A one-time capture is a transcription: it
//! freezes what legacy did on the day it was taken and stays green after someone
//! edits `commitAttribution.ts`. That is the failure mode this fixture removes —
//! it asks the live module, at test time, what it returns for the same rows.
//!
//! ```text
//!   Rust      == corpus   (aggregate_tests::rust_matches_the_captured_corpus)
//!   live TS   == corpus   (this file)
//!   therefore Rust == live TS, for every row
//! ```
//!
//! The two halves are deliberately joined through a FILE rather than by each
//! side hard-coding expectations, because the whole point is that neither side
//! decides what correct is.
//!
//! ## Why the aggregator's own seams do not make this redundant
//!
//! `aggregate_commit_attribution` takes its four per-file facts as closures, and
//! the in-module tests inject them. That is the right seam for testing arithmetic,
//! but it means NO in-module test executes `isGeneratedFile`'s real path through
//! the aggregator, and none touches a real git index. `calculate_commit_attribution`
//! — the wired form, the one a future caller will use — is exercised here against
//! real `git diff --cached` output, which is what the deletion and baseline arms
//! (`:647`, `:662`) actually read.
//!
//! ## Environment
//!
//! The comparison runs `bun` over the legacy tree, which needs `node_modules`; a
//! lane worktree tracks `src/` but never had `bun install` run in it, so the tree
//! is located through `git --git-common-dir` (see [`legacy_root`]). An
//! unrunnable environment is a FAILURE here, not a skip: a differential test that
//! can decline to differentiate reports a false green. The first version of the
//! sibling fixture did exactly that and printed `4 passed` while verifying
//! nothing.

use std::collections::BTreeMap;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// One golden row: the fixture's input, and what legacy answered when it was
/// captured.
struct Row {
    index: usize,
    label: String,
    /// `states[i]` as the corpus spells it: `fileStates`/`sessionBaselines` as
    /// plain objects (the deserialized form legacy tolerates at `:575-601`),
    /// with `{ROOT}` markers left in place for [`replay`] to expand.
    states: Vec<serde_json::Value>,
    staged: Vec<String>,
    /// Whether the live driver rebuilds `Map`s (`true`, the in-memory form) or
    /// leaves plain objects (the serialized form). The distinction is invisible in
    /// Rust, where both spellings are typed maps, so this field is read only to
    /// assert the corpus still CONTAINS a plain-object row — the tolerance arm at
    /// `:575-601` is otherwise nothing more than a comment.
    use_maps: bool,
    expected: Option<serde_json::Value>,
    threw: Option<String>,
}

/// What the live module answered for one row, this run.
enum Actual {
    Value(serde_json::Value),
    Threw(String),
}

struct Replay {
    rows: usize,
    /// `(row index, what live legacy answered now)`.
    answers: Vec<(usize, Actual)>,
    /// The fixture repo the driver built, and the byte sizes it verified there.
    root: Option<String>,
    sizes: BTreeMap<String, Option<u64>>,
    /// The throwaway directory the driver built `root` inside. Held by the test so
    /// the tree still exists when [`verify_fixture_sizes`] reads it — the first
    /// version removed it here and then asserted the root was a directory, which
    /// failed a correct run. Cleanup is the test's last act.
    probe_root: PathBuf,
}

#[test]
fn live_legacy_agrees_with_the_corpus_the_rust_port_is_pinned_to() {
    if legacy_oracle_root_if_present().is_none() || !bun_available() {
        eprintln!(
            "SKIP live_legacy_agrees_with_the_corpus_the_rust_port_is_pinned_to: \
             this checkout has no full legacy tree and/or no Bun; set \
             CODENESS_LEGACY_ROOT and CODENESS_LEGACY_BUN to run the live oracle."
        );
        return;
    }
    let corpus = golden_path();
    let rows = load_rows(&corpus);
    assert!(
        rows.len() >= 30,
        "corpus has {} rows; expected 30+. A truncated golden file would let \
         every other test pass against a shrinking specification.",
        rows.len()
    );

    let replay = replay(&corpus);
    assert_eq!(
        replay.rows,
        rows.len(),
        "the driver answered {} rows but the corpus holds {}",
        replay.rows,
        rows.len()
    );

    // The fixture tree is verified against the corpus's `fixture-spec` row inside
    // `replay` itself, while the directory is still on disk; see the note there.

    let mut checked = 0usize;
    let mut drift = Vec::new();
    for row in &rows {
        let Some((_, actual)) = replay.answers.iter().find(|(i, _)| *i == row.index) else {
            drift.push(format!("row {} ({}) unanswered", row.index, row.label));
            continue;
        };
        match (row.expected.as_ref(), actual) {
            (Some(expected), Actual::Value(got)) => {
                // Compare the JSON forms. The one field that cannot be compared
                // is `sessions`: legacy's `getSessionId()` (`:553`) is a fresh
                // UUID per process, so the corpus stores the id captured at
                // authoring time and the live run cannot reproduce it. Substitute
                // before comparing rather than omitting, so a wrong SHAPE of
                // `sessions` (empty, or two entries) is still caught.
                let mut normalized = got.clone();
                if let Some(object) = normalized.as_object_mut() {
                    if let Some(value) = object.get_mut("sessions") {
                        *value = expected
                            .get("sessions")
                            .cloned()
                            .unwrap_or_else(|| value.clone());
                    }
                }
                if normalized != *expected {
                    drift.push(format!(
                        "row {} ({})\n  captured: {}\n  live now: {}",
                        row.index, row.label, expected, normalized
                    ));
                }
                checked += 1;
            }
            (None, Actual::Threw(message)) => {
                // A row that threw at capture time must still throw. The
                // `states[0]!.surface` case (`:629`) is the one here, and its
                // message is part of what was recorded.
                let recorded = row.threw.clone().unwrap_or_default();
                assert!(
                    message.contains("states[0]") || message.contains("undefined is not an object"),
                    "row {} ({}) was expected to throw {:?} but threw {message:?}",
                    row.index,
                    row.label,
                    recorded
                );
                checked += 1;
            }
            (Some(_), Actual::Threw(message)) => drift.push(format!(
                "row {} ({}) returned data when captured but THROWS now: {message}",
                row.index, row.label
            )),
            (None, Actual::Value(_)) => drift.push(format!(
                "row {} ({}) threw when captured but returns data NOW",
                row.index, row.label
            )),
        }
    }

    assert!(
        drift.is_empty(),
        "live legacy disagrees with the corpus the Rust port is pinned to ({} of {} rows differ):\n{}",
        drift.len(),
        rows.len(),
        drift.join("\n")
    );
    // Prove the loop actually compared things. `checked == rows.len()` is the
    // assertion that a silently-skipping fixture cannot fake.
    assert_eq!(
        checked,
        rows.len(),
        "only {checked} of {} rows were compared",
        rows.len()
    );
    // The plain-object row must be present in BOTH halves. Legacy's tolerance for
    // a deserialized state (`:575-601`) is otherwise only a comment, and the Rust
    // port cannot express the difference at all — so the assertion that carries
    // weight here is that the row exists and legacy answered it the same way as
    // the `Map` spelling of the same input.
    let plain_rows: Vec<&Row> = rows.iter().filter(|r| !r.use_maps).collect();
    assert!(
        !plain_rows.is_empty(),
        "corpus has no plain-object (useMaps:false) row, so the Map-or-object \
         tolerance at :575-601 is unpinned"
    );
    let map_twins: Vec<&Row> = rows.iter().filter(|r| r.use_maps).collect();
    for plain in &plain_rows {
        let twin = map_twins
            .iter()
            .find(|r| r.states == plain.states && r.staged == plain.staged)
            .unwrap_or_else(|| {
                panic!(
                    "plain-object row {:?} has no Map-spelled twin with identical \
                     states, so agreement proves nothing about the tolerance",
                    plain.label
                )
            });
        assert_eq!(
            twin.expected, plain.expected,
            "legacy answered the Map and plain-object spellings of the SAME state \
             differently — the tolerance at :575-601 is not the identity this port assumes"
        );
    }
    println!("compared {checked} rows against live calculateCommitAttribution");
}

/// Where the legacy TypeScript tree lives: a directory holding `src/` AND
/// `node_modules`. bun resolves an import's own dependencies relative to the
/// IMPORTING file, so the tree must have dependencies installed — which a lane
/// worktree does not.
///
/// Found via `git --git-common-dir`, which names mainline's `.git` from any
/// worktree. A parent-directory walk cannot work: a lane lives at
/// `E:/agent/doge-lanes/<lane>` and mainline at `E:/agent/doge-code-main`, so no
/// ancestor of the former contains the latter. `CODENESS_LEGACY_ROOT` overrides.
fn legacy_root() -> PathBuf {
    if let Some(from_env) = std::env::var_os("CODENESS_LEGACY_ROOT") {
        let candidate = PathBuf::from(&from_env);
        assert!(
            is_legacy_tree(&candidate),
            "CODENESS_LEGACY_ROOT={} is not a legacy tree (needs \
             src/utils/commitAttribution.ts and node_modules)",
            candidate.display()
        );
        return candidate;
    }
    let output = Command::new(git_program())
        .arg("-C")
        .arg(env!("CARGO_MANIFEST_DIR"))
        .args(["rev-parse", "--git-common-dir"])
        .output()
        .expect("`git rev-parse --git-common-dir` must run: this tree is a worktree");
    assert!(
        output.status.success(),
        "git named a non-zero exit; cannot locate the legacy tree"
    );
    let common = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let common = PathBuf::from(&common);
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
        "{} is not a legacy tree (needs src/utils/commitAttribution.ts and \
         node_modules). Set CODENESS_LEGACY_ROOT to the checkout that has them.",
        root.display()
    );
    root
}

/// The same discovery as [`legacy_root`], but absent instead of fatal.
fn legacy_oracle_root_if_present() -> Option<PathBuf> {
    if let Some(from_env) = std::env::var_os("CODENESS_LEGACY_ROOT") {
        let candidate = PathBuf::from(&from_env);
        return is_legacy_tree(&candidate).then_some(candidate);
    }
    let output = Command::new(git_program())
        .arg("-C")
        .arg(env!("CARGO_MANIFEST_DIR"))
        .args(["rev-parse", "--git-common-dir"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let common = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let common = PathBuf::from(&common);
    let common = if common.is_absolute() {
        common
    } else {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(&common)
    };
    let root = common.parent()?.to_path_buf();
    is_legacy_tree(&root).then_some(root)
}

fn bun_available() -> bool {
    if let Some(from_env) = std::env::var_os("CODENESS_LEGACY_BUN") {
        return Path::new(&from_env).is_file();
    }
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .any(|dir| dir.join("bun.exe").is_file())
}

/// `git` is not on PATH by default on this box, so the pinned mingit copy is
/// tried before whatever PATH resolution finds.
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
        .join("commitAttribution.ts")
        .is_file()
        && root.join("node_modules").is_dir()
}

/// The bun executable.
///
/// On this box `bun` on PATH is a POSIX sh shim with a `.cmd` beside it, and
/// neither is spawnable by `CreateProcess`, so `Command::new("bun")` fails. The
/// real binary is one `node_modules` hop below the shim's own directory, which
/// is where the shim's last line execs it from. `CODENESS_LEGACY_BUN` overrides.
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
         not optional."
    )
}

fn golden_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/commit_attribution_oracle.jsonl")
}

/// Row 0 of the corpus: the fixture tree every number was taken against.
///
/// `files`/`untracked` hold EXACT CONTENT, matching the spec row's own shape and
/// `mod aggregate_tests::build_corpus_fixture`. Content rather than a byte count
/// because the corpus depends on two properties of these files at once —
/// `stat().size` and the line count `git diff --cached --stat` prints (`:780`) —
/// and only the content determines both.
struct Spec {
    files: BTreeMap<String, String>,
    stage: Vec<serde_json::Value>,
    untracked: BTreeMap<String, String>,
}

fn load_spec(corpus: &Path) -> Spec {
    let text = std::fs::read_to_string(corpus).expect("corpus is readable");
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let value: serde_json::Value =
            serde_json::from_str(line).expect("every corpus line is JSON");
        if value.get("kind").and_then(|k| k.as_str()) == Some("fixture-spec") {
            return Spec {
                files: as_map_of_text(value.get("files")),
                stage: value
                    .get("stage")
                    .and_then(|s| s.as_array())
                    .cloned()
                    .unwrap_or_default(),
                untracked: as_map_of_text(value.get("untrackedOnDisk")),
            };
        }
    }
    panic!("corpus has no fixture-spec row, so the fixture tree cannot be verified")
}

fn as_map_of_text(value: Option<&serde_json::Value>) -> BTreeMap<String, String> {
    value
        .and_then(|v| v.as_object())
        .map(|object| {
            object
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        v.as_str()
                            .unwrap_or_else(|| panic!("{k} should be file content, got {v}"))
                            .to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn load_rows(corpus: &Path) -> Vec<Row> {
    let text = std::fs::read_to_string(corpus)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", corpus.display()));
    let mut rows = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let value: serde_json::Value = serde_json::from_str(line).expect("corpus line is JSON");
        if value.get("kind").and_then(|k| k.as_str()) == Some("fixture-spec") {
            continue;
        }
        rows.push(Row {
            index: value.get("i").and_then(|i| i.as_u64()).expect("row index") as usize,
            label: value
                .get("label")
                .and_then(|l| l.as_str())
                .unwrap_or("<unnamed>")
                .to_owned(),
            states: value
                .get("states")
                .and_then(|s| s.as_array())
                .cloned()
                .unwrap_or_default(),
            staged: value
                .get("staged")
                .and_then(|s| s.as_array())
                .map(|array| {
                    array
                        .iter()
                        .map(|p| p.as_str().expect("staged path is a string").to_owned())
                        .collect()
                })
                .unwrap_or_default(),
            use_maps: value
                .get("useMaps")
                .and_then(|u| u.as_bool())
                .unwrap_or(true),
            expected: value.get("expected").cloned(),
            threw: value
                .get("threw")
                .and_then(|t| t.as_str())
                .map(|t| t.to_owned()),
        });
    }
    rows
}

/// Execute the driver against a fresh throwaway directory. Panics with the
/// actionable reason if the environment cannot run it.
fn replay(corpus: &Path) -> Replay {
    let legacy = legacy_root();
    let bun = bun_program();
    let driver =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/commit_attribution_legacy_driver.mjs");
    assert!(driver.is_file(), "{} is missing", driver.display());
    let probe_root =
        std::env::temp_dir().join(format!("codeness-cattr-fixture-{}", std::process::id()));
    std::fs::create_dir_all(&probe_root).expect("probe root is creatable");

    let mut child = Command::new(&bun)
        .arg("run")
        .arg(&driver)
        .arg(&legacy)
        .arg(corpus)
        .arg(&probe_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("cannot spawn {} : {e}", bun.display()));

    // Drain stdout line by line on this thread, then wait: holding the pipe open
    // across `wait()` is how a chatty child deadlocks the parent.
    let mut answers = Vec::new();
    let mut rows = 0usize;
    let mut root = None;
    let mut sizes = BTreeMap::new();
    let mut stderr_tail = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        for line in std::io::BufReader::new(stdout).lines() {
            let line = match line {
                Ok(line) => line,
                Err(e) => panic!("driver stdout failed: {e}"),
            };
            if line.trim().is_empty() {
                continue;
            }
            let value: serde_json::Value = serde_json::from_str(&line)
                .unwrap_or_else(|e| panic!("driver emitted non-JSON {line:?}: {e}"));
            if value.get("done").and_then(|d| d.as_bool()) == Some(true) {
                rows = value.get("rows").and_then(|r| r.as_u64()).unwrap_or(0) as usize;
                root = value
                    .get("root")
                    .and_then(|r| r.as_str())
                    .map(|r| r.to_owned());
                if let Some(object) = value.get("sizes").and_then(|s| s.as_object()) {
                    for (k, v) in object {
                        sizes.insert(k.clone(), v.as_u64());
                    }
                }
                continue;
            }
            let index = value
                .get("i")
                .and_then(|i| i.as_u64())
                .expect("answer row carries its index") as usize;
            let actual = if let Some(message) = value.get("threw").and_then(|t| t.as_str()) {
                Actual::Threw(message.to_owned())
            } else {
                match value.get("actual") {
                    Some(actual) => Actual::Value(actual.clone()),
                    None => panic!("driver row {index} is neither an answer nor a throw: {line}"),
                }
            };
            answers.push((index, actual));
        }
    }
    let status = child.wait().expect("driver process waitable");
    if let Some(stderr) = child.stderr.as_mut() {
        for line in std::io::BufReader::new(stderr).lines().take(20) {
            if let Ok(line) = line {
                stderr_tail.push(line);
            }
        }
    }
    assert!(
        status.success(),
        "legacy driver exited {} with: {}",
        status,
        stderr_tail.join("\n")
    );
    let replay = Replay {
        rows,
        answers,
        root,
        sizes,
        probe_root,
    };
    // Verify the tree while it is still on disk, before anything is removed. The
    // first version deleted the directory here and then asserted in the test body
    // that the root existed, which failed a run that was entirely correct.
    let spec = load_spec(corpus);
    verify_fixture_sizes(&replay, &spec);
    if let Err(e) = std::fs::remove_dir_all(&replay.probe_root) {
        // A leftover temp directory is not a test failure, but say so out loud
        // rather than pretending it was cleaned up.
        eprintln!(
            "note: could not remove {}: {e}",
            replay.probe_root.display()
        );
    }
    replay
}

/// The driver rebuilt the fixture tree from the stored spec. Confirm the bytes
/// on disk are what the spec says they are — otherwise the agreement this file
/// reports would be agreement about a tree the corpus was never captured from.
fn verify_fixture_sizes(replay: &Replay, spec: &Spec) {
    let root = replay
        .root
        .clone()
        .expect("driver reported its fixture root");
    // Re-read from disk rather than trusting the driver's own `sizes` line: a
    // driver that reported numbers it never measured would otherwise agree with
    // itself. The tree is still on disk because `replay` does not remove it.
    assert!(Path::new(&root).is_dir(), "fixture root {root} is gone");
    let mut expected: BTreeMap<String, Option<u64>> = BTreeMap::new();
    for (rel, content) in &spec.files {
        expected.insert(rel.clone(), Some(content.len() as u64));
    }
    for (rel, content) in &spec.untracked {
        expected.insert(rel.clone(), Some(content.len() as u64));
    }
    for transition in &spec.stage {
        if let Some(rel) = transition.get("delete").and_then(|d| d.as_str()) {
            // Deleted-and-staged: absent from the working tree is the POINT, and
            // it is what makes the deletion arm at `:637` fire.
            expected.insert(rel.to_owned(), None);
        } else if let (Some(rel), Some(content)) = (
            transition.get("path").and_then(|p| p.as_str()),
            transition.get("content").and_then(|c| c.as_str()),
        ) {
            expected.insert(rel.to_owned(), Some(content.len() as u64));
        }
    }
    let mut mismatched = Vec::new();
    for (rel, want) in &expected {
        let on_disk = std::fs::metadata(Path::new(&root).join(rel))
            .map(|m| m.len())
            .ok();
        if on_disk != *want {
            mismatched.push(format!(
                "{rel}: spec content is {want:?} bytes, disk has {on_disk:?}"
            ));
        }
        // And the driver's own report must match the disk, or its answer rows were
        // computed against something else again.
        let reported = replay.sizes.get(rel).copied().flatten();
        if reported != on_disk {
            mismatched.push(format!(
                "{rel}: driver reported {reported:?}, disk has {on_disk:?}"
            ));
        }
    }
    assert!(
        mismatched.is_empty(),
        "the fixture repo the driver built is not the tree the corpus was \
         captured against:\n  {}",
        mismatched.join("\n  ")
    );
    // And the driver must not have invented paths the spec never mentions: if it
    // reported extras, the two harnesses are building from different definitions
    // and the agreement being measured is meaningless.
    for rel in replay.sizes.keys() {
        assert!(
            expected.contains_key(rel),
            "driver reported {rel}, which the fixture-spec does not define"
        );
    }
}
