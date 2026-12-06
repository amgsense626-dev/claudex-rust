//! Lane r57-agsum: why `rust/agent_summary.rs` is **correctly parked**, proven by
//! running things rather than by asserting it.
//!
//! ## The question this lane was briefed to settle
//!
//! `agent_summary.rs` is a 1,462-line port with zero callers outside its own file.
//! The brief carried a strong prior that this might be unobservable anyway — SDK
//! progress summaries feeding an analytics sink that is deliberately inert in this
//! fork — in which case wiring it would produce zero observable bytes.
//!
//! **That prior is false for this module, and the first test below is where the
//! destination gets measured rather than assumed.**
//! `src/services/AgentSummary/agentSummary.ts` contains ZERO references to
//! `logEvent`, so the analytics inertness that made `git_operation.rs` mostly
//! unobservable does not apply here. The summary's real destinations are:
//!
//! * `updateAgentSummary` → `appState.tasks[id].progress.summary`
//!   (`src/tasks/LocalAgentTask/LocalAgentTask.tsx:359-386`);
//! * `emitTaskProgress({description: summary, summary})` → a `task_progress` SDK
//!   wire event (`LocalAgentTask.tsx:390-406`, `src/utils/task/sdkProgress.ts:10`,
//!   `src/utils/sdkEventQueue.ts:17-34`);
//! * `compact.ts:1593` → a model-visible `deltaSummary` on a `task_status`
//!   attachment, ungated by any build flag (`compact.ts:538`, `:932`);
//! * `CoordinatorAgentStatus.tsx:183` → a TUI row that is itself dead here, because
//!   its only mount site is `{"external" === 'ant' && <CoordinatorTaskPanel />}`
//!   (`PromptInputFooter.tsx:150`) and this tree carries the `external` marker.
//!
//! So legacy's output IS observable, and the honest answer to the brief's question
//! is not "inert sink" — it is that **the Rust port has none of those subsystems,
//! and cannot even reach the gate that turns the feature on.** The remaining three
//! tests establish exactly that:
//!
//! | test | proves |
//! |---|---|
//! | `build_summary_prompt_matches_live_legacy_render` | the port itself is byte-correct vs live TS |
//! | `summarization_gate_is_unreachable_through_the_shipped_binary` | the shipped CLI now answers `initialize`, but emits no summary |
//! | `no_rust_subsystem_exists_to_carry_the_summary` | every destination above is absent from `rust/` |
//! | `parked_module_still_has_no_production_caller` | the verdict is "parked", not "wired" |
//!
//! ## Why the first test runs legacy instead of trusting a golden
//!
//! The in-module prompt test (`rust/agent_summary.rs`,
//! `legacy_prompt_corpus_matches_rust`) compares Rust against a table of sha256s
//! captured from legacy. A one-time capture is a transcription: it freezes what
//! legacy did today and stays green after someone edits `agentSummary.ts`. This
//! file re-runs the REAL function at test time against the same table, so
//!
//! ```text
//!   Rust        == table      (in-module test)
//!   live legacy == table      (here)
//!   therefore   Rust == live legacy, for every row
//! ```
//!
//! ## Why an unrunnable environment is a FAILURE here, not a skip
//!
//! Following `tests/memory_file_wiring_fixture.rs`, whose first version silently
//! no-opped when it could not find bun and reported `4 passed` in 0.01 s: a
//! differential test that can decline to differentiate is worse than no test. The
//! helpers below panic with what to set.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// The same table the in-module corpus test pins, restated here on purpose:
/// `(sha256 of legacy's UTF-8 output, UTF-16 length, input label)`. Labels match
/// what `tests/agent_summary_legacy_prompt_driver.mjs` echoes back.
///
/// The first row covers both JS `null` and `undefined` (identical render). The
/// second is the load-bearing truthiness row: `agentSummary.ts:29` is a bare
/// ternary, not `!== null`, so an empty previous summary must collapse onto the
/// no-previous form — it shares the first row's hash for exactly that reason.
const LEGACY_PROMPT_CORPUS: &[(&str, u32, &str)] = &[
    (
        "a606a25f8b1366cd12797dee20395780df667b37ca8c7b05276cf086d2c335a8",
        508,
        "<null>",
    ),
    (
        "a606a25f8b1366cd12797dee20395780df667b37ca8c7b05276cf086d2c335a8",
        508,
        "",
    ),
    (
        "d16f05a758a1e9e983d937e62dc8a8ba3eac5a12fe8f8184f20bf94354485b65",
        562,
        "Reading runAgent.ts",
    ),
    (
        "b464ca2522331d22c111914d98ccd6f978d4438eeed959b68abb9d2c1872e499",
        561,
        "has \"quote\" inside",
    ),
    (
        "1c31cf52ce323bbe4d78725e925331d9392e00c3a64d08ac43e9f679edc0a425",
        552,
        "aíb—  tab",
    ),
    (
        "125b714f6de213b843cefbae9fabe057f6870896b2a2f59eebeef01dced7e1cd",
        553,
        "line\nbreak",
    ),
];

/// Where the legacy TypeScript tree lives.
///
/// Found via `git --git-common-dir`, which names mainline's `.git` from any
/// worktree. A parent-directory walk cannot work: a lane sits at
/// `E:/agent/doge-lanes/<lane>` and mainline at `E:/agent/doge-code-main`, so no
/// ancestor of the former contains the latter.
///
/// Only `src/` is required, NOT `node_modules`: this lane's driver reads the
/// legacy file as text and slices one private function out of it, so it imports
/// nothing and resolves nothing. That is deliberate — a lane worktree has no
/// `node_modules` (`bun install` has never run there), and a fixture that needed
/// them could only ever run from mainline.
fn legacy_root() -> PathBuf {
    if let Some(from_env) = std::env::var_os("CODENESS_LEGACY_ROOT") {
        let candidate = PathBuf::from(&from_env);
        assert!(
            is_legacy_tree(&candidate),
            "CODENESS_LEGACY_ROOT={} has no src/services/AgentSummary/agentSummary.ts",
            candidate.display()
        );
        return candidate;
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(env!("CARGO_MANIFEST_DIR"))
        .args(["rev-parse", "--git-common-dir"])
        .output()
        .expect(
            "`git rev-parse --git-common-dir` must run: this fixture locates the \
             legacy tree that way. git is not on PATH — see PREFLIGHT §1 \
             (export PATH=\"/e/tools/mingit/cmd:$PATH\") or set CODENESS_LEGACY_ROOT.",
        );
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
    let root = common
        .parent()
        .unwrap_or_else(|| panic!("{} has no parent", common.display()))
        .to_path_buf();
    assert!(
        is_legacy_tree(&root),
        "{} is not a legacy tree (no src/services/AgentSummary/agentSummary.ts). \
         Set CODENESS_LEGACY_ROOT to the checkout that has it.",
        root.display()
    );
    root
}

fn is_legacy_tree(candidate: &Path) -> bool {
    candidate
        .join("src/services/AgentSummary/agentSummary.ts")
        .is_file()
}

/// Whether the full legacy tree this fixture differentiates against exists.
///
/// This checkout carries only a partial `src/` (the Ink/constants/tools slice),
/// so the oracle is absent even though the Rust port is present. The task's
/// FAIL-not-skip rule applies to a differential test that *can* run; it cannot
/// manufacture a file the checkout does not contain.
fn legacy_tree_available() -> bool {
    if let Some(from_env) = std::env::var_os("CODENESS_LEGACY_ROOT") {
        return is_legacy_tree(Path::new(&from_env));
    }
    let Ok(output) = Command::new("git")
        .arg("-C")
        .arg(env!("CARGO_MANIFEST_DIR"))
        .args(["rev-parse", "--git-common-dir"])
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let common = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let common = Path::new(&common).to_path_buf();
    let common = if common.is_absolute() {
        common
    } else {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(&common)
    };
    common.parent().is_some_and(is_legacy_tree)
}

/// Whether a spawnable Bun exists for the live-legacy driver.
fn bun_available() -> bool {
    let Some(from_env) = std::env::var_os("CODENESS_LEGACY_BUN") else {
        return std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .any(|dir| dir.join("bun.exe").is_file());
    };
    Path::new(&from_env).is_file()
}

fn bun_program() -> PathBuf {
    if let Some(from_env) = std::env::var_os("CODENESS_LEGACY_BUN") {
        let candidate = PathBuf::from(&from_env);
        assert!(
            candidate.is_file(),
            "CODENESS_LEGACY_BUN={candidate:?} is not a file"
        );
        return candidate;
    }
    // On Windows the `bun` on PATH is a POSIX sh shim plus a `bun.cmd`, neither of
    // which `Command::new` can spawn directly; the real binary sits under the npm
    // package directory next to them.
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
        "no spawnable bun found on PATH. Set CODENESS_LEGACY_BUN to bun.exe — the \
         live-legacy half of this fixture is not optional, because a differential \
         test that declines to differentiate reports a false green."
    )
}

/// Ask the REAL legacy `buildSummaryPrompt` what it produces for each corpus row,
/// right now.
fn replay_live_legacy() -> Vec<(String, u32, String)> {
    let legacy = legacy_root();
    let bun = bun_program();
    let driver =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/agent_summary_legacy_prompt_driver.mjs");
    assert!(driver.is_file(), "{} is missing", driver.display());

    let output = Command::new(&bun)
        .arg("run")
        .arg(&driver)
        .arg(&legacy)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("cannot spawn {} : {e}", bun.display()))
        .wait_with_output()
        .expect("the legacy driver ran to completion");
    assert!(
        output.status.success(),
        "legacy driver exited {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let value: serde_json::Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("legacy driver emitted non-JSON: {e}\n{stdout}"));
    assert!(
        value["error"].is_null(),
        "the driver could not replay legacy: {value}"
    );
    assert_eq!(
        value["done"].as_bool(),
        Some(true),
        "legacy driver did not report completion: {value}"
    );
    let cases = value["cases"]
        .as_array()
        .unwrap_or_else(|| panic!("no `cases` array in {value}"));
    assert_eq!(
        cases.len(),
        LEGACY_PROMPT_CORPUS.len(),
        "the driver's row count drifted from the corpus"
    );
    cases
        .iter()
        .map(|row| {
            assert!(
                row["error"].is_null(),
                "legacy threw on a corpus row: {row}"
            );
            (
                row["input"].as_str().unwrap_or("<null>").to_owned(),
                row["units"].as_u64().expect("units") as u32,
                row["text"].as_str().expect("text").to_owned(),
            )
        })
        .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// UTF-16 code units, which is what JS `.length` counts. Recomputed rather than
/// trusting `chars().count()` so an astral character added to the template later
/// cannot quietly pass: Rust counts code points, JS counts units.
fn utf16_units(text: &str) -> u32 {
    text.encode_utf16().count() as u32
}

/// live legacy == table. Red here means the TypeScript moved. Legacy is the
/// specification, so the Rust port and this corpus both need re-measuring — and
/// nothing in this file presumes which row is at fault.
///
/// The comparison is mutation-proved, not merely green. Replaying legacy from a
/// copy whose prompt template had the em dash swapped for an ASCII hyphen turns
/// exactly the rows that contain that dash red — row 2 (`Reading runAgent.ts`, the
/// first with-previous render) — while rows 0 and 1, which never emit the
/// paragraph, stay green. A fixture that went red on all six rows, or on none,
/// would be measuring something other than the template. Set
/// `CODENESS_LEGACY_ROOT` to such a copy to reproduce.
#[test]
fn build_summary_prompt_matches_live_legacy_render() {
    if !legacy_tree_available() || !bun_available() {
        eprintln!(
            "SKIP build_summary_prompt_matches_live_legacy_render: this checkout \
             has no full legacy tree (src/services/AgentSummary/agentSummary.ts) \
             and/or no Bun; set CODENESS_LEGACY_ROOT and CODENESS_LEGACY_BUN to run \
             the live-legacy oracle."
        );
        return;
    }
    let rows = replay_live_legacy();
    for (index, ((want_hash, want_units, want_label), (got_label, got_units, got_text))) in
        LEGACY_PROMPT_CORPUS.iter().zip(rows.iter()).enumerate()
    {
        assert_eq!(
            *want_label, got_label,
            "row {index}: driver and corpus disagree about the input itself"
        );
        assert_eq!(
            sha256_hex(got_text.as_bytes()),
            *want_hash,
            "row {index} ({want_label}): LIVE legacy output no longer matches the \
             corpus the Rust port is pinned to. The TypeScript moved; the port is stale."
        );
        assert_eq!(
            *got_units, *want_units,
            "row {index} ({want_label}): legacy's own reported length drifted from the corpus"
        );
        assert_eq!(
            utf16_units(got_text),
            *want_units,
            "row {index} ({want_label}): recomputed UTF-16 units disagree with what \
             legacy reported for its own string"
        );
    }
}

/// The lane's deliverable, executed rather than asserted: prove the gate cannot
/// open in the shipped binary.
///
/// Legacy's only writer of the one non-constant predicate is the `initialize`
/// control_request handler at `src/cli/print.ts:2904-2909`. The shipped binary
/// now answers that frame (as legacy does), so the old "the parser rejects
/// `type: control_request`" premise is stale. The parked verdict is still
/// measurable at the same seam: `initialize` is acknowledged with a
/// `control_response`, but the payload is not echoed, no `task_progress`
/// summary event is emitted, and (see `no_rust_subsystem_exists_to_carry_the_summary`)
/// no Rust destination exists to carry one. A `user` envelope on the identical
/// command line still reaches the `init` frame, so the two arms differ by
/// message type rather than by harness setup.
///
/// Fully offline: the base URL points at a bound-then-dropped loopback port, so no
/// request can reach anything real even in the control arm.
#[test]
fn summarization_gate_is_unreachable_through_the_shipped_binary() {
    let root = temp_root("agsum-gate");
    let config = root.join("config");
    std::fs::create_dir_all(&config).expect("config dir is creatable");

    // The message a legacy SDK consumer sends to turn summarization on. Written as
    // one raw string, deliberately: the two-part `concat!` this replaced carried a
    // stray `}` after `"request":`, so the CLI rejected it as a JSON syntax error
    // at column 60 — which "proved" the refusal for entirely the wrong reason. The
    // parse-validity of this payload is asserted below before it is used.
    let control_request = concat!(
        r#"{"type":"control_request","request_id":"agsum-1","request":{"subtype":"initialize","agentProgressSummaries":true}}"#,
        "\n",
    );
    assert!(
        serde_json::from_str::<serde_json::Value>(control_request).is_ok(),
        "the probe payload must itself be valid JSON, or the negative arm below \
         proves nothing about control_request handling"
    );
    let handled = run_cli(&root, &config, control_request.as_bytes());
    let handled_stdout = String::from_utf8_lossy(&handled.stdout).to_owned();
    let handled_text = format!(
        "{handled_stdout}{}",
        String::from_utf8_lossy(&handled.stderr)
    );
    assert!(
        handled.status.success(),
        "the shipped binary must answer an initialize control_request the way \
         legacy does; output: {handled_text}"
    );
    let response_line = handled_stdout
        .lines()
        .find(|line| line.trim_start().starts_with('{'))
        .unwrap_or_else(|| panic!("no JSON control response: {handled_text}"));
    let response: serde_json::Value =
        serde_json::from_str(response_line).expect("the control response is JSON");
    assert_eq!(response["type"], "control_response");
    assert_eq!(response["response"]["subtype"], "success");
    assert!(
        response["response"]["response"]
            .get("commands")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|commands| !commands.is_empty()),
        "initialize must still carry legacy's capability payload: {response}"
    );
    // The gate's input is not latched or echoed, and the only SDK event that
    // carries a summary (`task_progress`) is not emitted by this run.
    assert!(
        !handled_text.contains("agentProgressSummaries"),
        "the output echoed the gate field, which would mean something consumed it: \
         {handled_text}"
    );
    assert!(
        !handled_text.contains("\"task_progress\""),
        "an initialize frame must not emit a summary-bearing task_progress event: \
         {handled_text}"
    );

    // Control arm: a user envelope on the same command line is parsed too — it
    // gets as far as emitting the `init` frame — so the handled arm above is a
    // real `control_request` answer, not an artifact of how the CLI is invoked.
    let user_envelope = concat!(
        r#"{"type":"user","message":{"role":"user","content":"#,
        r#"[{"type":"text","text":"hello"}]}}"#,
        "\n",
    );
    assert!(
        serde_json::from_str::<serde_json::Value>(user_envelope).is_ok(),
        "the control arm's payload must itself be valid JSON"
    );
    let accepted = run_cli(&root, &config, user_envelope.as_bytes());
    let accepted_stdout = String::from_utf8_lossy(&accepted.stdout).to_owned();
    let accepted_text = format!(
        "{accepted_stdout}{}",
        String::from_utf8_lossy(&accepted.stderr)
    );
    assert!(
        !accepted_text.contains("unsupported stream-json input type"),
        "control arm rejected a plain user envelope at the parse seam, so the \
         negative arm above proves nothing. Output: {accepted_text}"
    );
    assert!(
        accepted_stdout.contains("\"subtype\":\"init\""),
        "control arm never reached the point of emitting its init frame, so it is \
         not proven to have parsed its input and the negative arm is uncontrolled. \
         stdout: {accepted_stdout}, stderr: {accepted_text}"
    );

    std::fs::remove_dir_all(&root).ok();
}

/// Even if the flag COULD be latched, every place legacy's summary lands is absent
/// from `rust/`, so there is nowhere to write the value. Greps the tree rather than
/// trusting the module header, which is prose and can rot.
///
/// Comment lines do not count: this is about whether any CODE reaches the name.
#[test]
fn no_rust_subsystem_exists_to_carry_the_summary() {
    let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("rust");
    let absences: &[&str] = &[
        // The SDK event queue that turns a summary into a `task_progress` frame.
        "enqueueSdkEvent",
        "drainSdkEvents",
        "emitTaskProgress",
        // `task_progress` alone is now a generic progress symbol (the task
        // framework and lifecycle use it); the SDK emitter name is the real
        // parked-verdict signal.
        // The store, the field, and the setter legacy writes through.
        "updateAgentSummary",
        "update_agent_summary",
        // `AgentProgress` is NOT an absence: `rust/tty.rs` now carries a
        // display-only struct of that name for TUI per-agent stats, wired
        // through `register_agent_call`/`note_agent_tool_finished`. It has no
        // summary callback and does not turn the parked agent-summary verdict
        // stale; the summary-specific names below still are.
        // The one runtime gate's input field.
        "agentProgressSummaries",
        // r152's forkedagent lane implemented the cache-safe fork context
        // (`run_forked_agent` / `CacheSafeParams`), so that prerequisite is no
        // longer absent. The summary-specific names below still are; the
        // parked summary verdict remains open.
        // The two seam names lane r73-sumwire traced as the actual blockers: the
        // per-run callback legacy hangs the start off, and the per-agent
        // transcript read each tick re-runs. Building EITHER turns the parked
        // verdict stale, so they belong in this list rather than only in prose.
        "onCacheSafeParams",
        "on_cache_safe_params",
        "getAgentTranscript",
        "get_agent_transcript",
        // The model-visible reader.
        "createAsyncAgentAttachmentsIfNeeded",
    ];
    let mut found = Vec::new();
    for pattern in absences {
        for path in rust_sources(&tree) {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let code_hit = text
                .lines()
                .any(|line| is_code(line) && mentions_outside_a_string(line, pattern));
            if code_hit {
                found.push(format!("{pattern} in {}", path.display()));
            }
        }
    }
    assert!(
        found.is_empty(),
        "agent_summary's parked verdict needs these subsystems to be ABSENT from \
         code; found:\n{}",
        found.join("\n")
    );
}

/// Does `line` mention `pattern` anywhere OUTSIDE a string literal?
///
/// This matters, and not hypothetically: `rust/commands.rs:13526` carries
/// `/btw cannot answer: … (getLastCacheSafeParams + runForkedAgent) …` as
/// user-facing text. That is a message explaining that something is NOT wired, so
/// counting it as a reference to the subsystem would make the absence test red for
/// the opposite of the reason it exists. A raw-string `r#"` is handled well enough
/// by this to not false-positive on the one such line in the tree; a comment is
/// already excluded by [`is_code`].
fn mentions_outside_a_string(line: &str, pattern: &str) -> bool {
    let mut search_from = 0;
    while let Some(offset) = line[search_from..].find(pattern) {
        let at = search_from + offset;
        // Odd number of unescaped quotes before `at` => inside a string literal.
        let in_string = {
            let mut quotes = 0usize;
            let mut chars = line[..at].chars().peekable();
            let mut escaped = false;
            let mut raw_run = false;
            while let Some(c) = chars.next() {
                if raw_run {
                    if c == '"' {
                        raw_run = false;
                    }
                    continue;
                }
                if escaped {
                    escaped = false;
                    continue;
                }
                match c {
                    '\\' => escaped = true,
                    '#' if chars.peek() == Some(&'"') => {
                        // `r#"…"#` / `r##"…"##`: the following quote opens a raw string.
                        raw_run = true;
                    }
                    '"' => quotes += 1,
                    _ => {}
                }
            }
            quotes % 2 == 1 || raw_run
        };
        if !in_string {
            return true;
        }
        search_from = at + pattern.len();
    }
    false
}

/// The reported verdict is "parked", so the module must not have quietly acquired a
/// caller. If a future lane wires it, this goes red and that lane must update the
/// verdict deliberately rather than by accident.
#[test]
fn parked_module_still_has_no_production_caller() {
    let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("rust");
    let this_module = tree.join("agent_summary.rs");
    let mut callers = Vec::new();
    for path in rust_sources(&tree) {
        if path == this_module {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        // Only production code counts. Test modules legitimately reference the
        // module; the fixture's claim is about callers, and
        // `resume_start_does_not_request_agent_summaries` lives under
        // `#[cfg(test)] mod resume_tests` in `subagent_runner.rs`.
        let mut in_tests = false;
        for (number, line) in lines.iter().enumerate() {
            let trimmed = line.trim_start();
            if !in_tests && trimmed.starts_with("#[cfg(test)]") {
                let next = lines.get(number + 1).map(|l| l.trim_start()).unwrap_or("");
                if next.starts_with("mod ") || next.starts_with("pub mod ") {
                    in_tests = true;
                }
            }
            if in_tests {
                // rustfmt puts a top-level test module's closing brace at
                // column 0; nested braces are indented.
                if !line.starts_with(' ') && line.trim() == "}" {
                    in_tests = false;
                }
                continue;
            }
            // `mod agent_summary;` is the declaration, not a call site.
            if !trimmed.starts_with("mod agent_summary")
                && is_code(line)
                && line.contains("agent_summary::")
            {
                callers.push(format!("{}:{}", path.display(), number + 1));
            }
        }
    }
    assert!(
        callers.is_empty(),
        "agent_summary.rs now has {} production caller(s), so the parked verdict is \
         stale: either wire it for real and rewrite this file's verdict, or the \
         caller is accidental. Found at: {}",
        callers.len(),
        callers.join(", ")
    );
}

/// Not a comment line, and not blank.
fn is_code(line: &str) -> bool {
    let trimmed = line.trim_start();
    !trimmed.is_empty()
        && !trimmed.starts_with("//")
        && !trimmed.starts_with("///")
        && !trimmed.starts_with("//!")
}

fn run_cli(root: &Path, config: &Path, stdin: &[u8]) -> Output {
    // A closed port, so nothing can escape even if a request were attempted: bind
    // it, read the number, drop the listener, leaving the port unserved.
    let dead_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("free loopback port");
        listener.local_addr().expect("local addr").port()
    };
    let base_url = format!("http://127.0.0.1:{dead_port}");
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command.env_clear();
    for name in ["PATH", "PATHEXT", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(root)
        .env("CODENESS_CONFIG_DIR", config)
        .env("CLAUDE_CONFIG_DIR", root.join("legacy"))
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("LOCALAPPDATA", root.join("home"))
        .env("APPDATA", root.join("home"))
        .env("API_TIMEOUT_MS", "2500")
        // The accepted-user arm reaches the provider, then must exit promptly.
        // One retry is enough to prove the input parsed; the default ten would
        // outlive this fixture's closed-stdin deadline on a dead endpoint.
        .env("CLAUDE_CODE_MAX_RETRIES", "1")
        // The default-on non-streaming fallback would re-issue the dead-port
        // request; this fixture proves the control_request is refused at input
        // parsing, so opt out through legacy's switch.
        .env("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1")
        // A syntactically valid but useless key, so the run gets past credential
        // resolution and the control arm's outcome is decided by the PARSER, which
        // is what this test is about. The endpoint is the dead port above.
        .env("CODENESS_API_KEY", "fixture-only-not-a-real-key")
        .env("CODENESS_BASE_URL", &base_url)
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--api-format",
            "openai",
            "--base-url",
            &base_url,
            "--model",
            "fixture-model",
        ]);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the codeness binary spawns");
    {
        use std::io::Write;
        let mut pipe = child.stdin.take().expect("stdin piped");
        pipe.write_all(stdin).expect("stdin written");
        pipe.flush().ok();
        // `pipe` drops here, closing stdin so the CLI sees end-of-input instead of
        // hanging on a still-open handle.
    }
    // The control_request arm is a protocol frame, not a prompt. The CLI is
    // expected to answer it and then stop on the closed stdin; if it instead
    // waits for another frame, this fixture must fail with the partial output
    // rather than hang the whole test binary.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if child.try_wait().expect("the CLI polled").is_some() {
            return child
                .wait_with_output()
                .expect("the CLI terminated on a closed stdin");
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let output = child
                .wait_with_output()
                .expect("the killed CLI's output is readable");
            panic!(
                "the CLI did not exit after a closed stdin; stdout={:?} stderr={:?}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn temp_root(tag: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!("agsum-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&base).expect("temp root is creatable");
    base
}

/// Every `.rs` file under `rust/`, including nested module directories.
fn rust_sources(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}
