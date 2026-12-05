//! Lane r115-critremind: `criticalSystemReminder_EXPERIMENTAL` end-to-end trace.
//!
//! ## What this file is for
//!
//! `PromptTurnState::critical_reminder` exists and its producer is live
//! (`get_critical_system_reminder_attachment`, gated on non-empty), but the
//! live turn-state construction leaves it `None`. This fixture pins, with
//! source scans that go red the day the structure changes, exactly where the
//! legacy value flows and what remains unwired:
//!
//! 1. The legacy source is an AGENT-DEFINITION field
//!    (`src/tools/AgentTool/loadAgentsDir.ts:121`,
//!    `BaseAgentDefinition.criticalSystemReminder_EXPERIMENTAL`). No other
//!    legacy producer exists: the only assignment to a definition in the
//!    legacy tree is the built-in verification agent's fixed string
//!    (`src/tools/AgentTool/built-in/verificationAgent.ts:150-151`).
//! 2. Frontmatter `.md` agents can never carry it (the legacy `agentDef`
//!    literal at `loadAgentsDir.ts:714-747` omits it); only settings/JSON
//!    agents can, via the `coreSchemas.ts:1134-1137` schema.
//! 3. The Rust `AgentDefinition` now carries it too
//!    (`rust/agents.rs`: parsed in `parse_agent_json`, pinned by an in-crate
//!    test that also proves the markdown path leaves it `None`).
//! 4. The live wire is the SUBAGENT loop, not `rust/main.rs`. Legacy stamps
//!    the value only onto a child's `ToolUseContext` (`runAgent.ts:711-712`,
//!    `forkedAgent.ts:458-459`); the main thread's context never carries it
//!    (no main-loop file references the symbol), so `ask_rich`'s turn state
//!    correctly leaves `critical_reminder` at `None`. Rust carries the value on
//!    `SubagentRequest::critical_system_reminder` (filled by
//!    `build_subagent_request`) and `subagent_runner.rs` re-sends it after
//!    every tool batch (`query.ts:1585-1595`).
//!
//! `Cargo.toml` declares a `[[bin]]` and no `[lib]`, so `tests/` cannot
//! `use codeness::…`; the source scan is the same pattern
//! `tests/hookasync_arms_wiring_fixture.rs` uses.

use std::path::{Path, PathBuf};

fn rust_sources() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("rust");
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if name == "target" {
                    continue;
                }
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    out
}

fn legacy_sources() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "ts") {
                out.push(path);
            }
        }
    }
    out
}

fn grep(needle: &str, files: &[PathBuf]) -> Vec<PathBuf> {
    files
        .iter()
        .filter(|f| std::fs::read_to_string(f).is_ok_and(|c| c.contains(needle)))
        .cloned()
        .collect()
}

/// Legacy producer inventory: exactly five files carry the symbol, and the
/// only definition-level WRITE (an agent object literal setting it) is the
/// verification agent. `runAgent.ts` copies it onto the subagent context,
/// `forkedAgent.ts` forwards it, `Tool.ts` declares the context field,
/// `attachments.ts` reads it. Nothing else assigns it.
#[test]
fn legacy_only_producer_is_the_verification_agent() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    // This checkout's `src/` is a partial slice (Ink/constants/tools), not the
    // full legacy tree this inventory is derived from. Skip only the oracle
    // half; the Rust-side assertions in the other tests still run.
    if !root
        .join("src/tools/AgentTool/built-in/verificationAgent.ts")
        .is_file()
    {
        eprintln!(
            "SKIP legacy_only_producer_is_the_verification_agent: this checkout \
             has no full legacy tree \
             (src/tools/AgentTool/built-in/verificationAgent.ts is absent)."
        );
        return;
    }
    let hits: Vec<String> = grep("criticalSystemReminder_EXPERIMENTAL", &legacy_sources())
        .iter()
        .map(|p| {
            p.strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    assert_eq!(hits.len(), 7, "legacy producer surface moved: {hits:?}");
    for expected in [
        "src/tools/AgentTool/loadAgentsDir.ts",
        "src/tools/AgentTool/built-in/verificationAgent.ts",
        "src/entrypoints/sdk/coreSchemas.ts",
        "src/utils/attachments.ts",
        "src/utils/forkedAgent.ts",
        "src/Tool.ts",
        "src/tools/AgentTool/runAgent.ts",
    ] {
        assert!(
            hits.iter().any(|h| h == expected),
            "missing legacy producer file {expected}: {hits:?}"
        );
    }

    // Exactly one legacy agent-definition literal sets a non-empty value.
    let verif = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/tools/AgentTool/built-in/verificationAgent.ts"),
    )
    .unwrap();
    assert!(
        verif.contains("criticalSystemReminder_EXPERIMENTAL:")
            && verif.contains("CRITICAL: This is a VERIFICATION-ONLY task."),
        "verification agent's fixed reminder string changed"
    );

    // The markdown-frontmatter `agentDef` literal never reads the key.
    let load = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tools/AgentTool/loadAgentsDir.ts"),
    )
    .unwrap();
    let literal = &load[load
        .find("const agentDef: CustomAgentDefinition = {")
        .unwrap()..load.find("    return agentDef").unwrap()];
    assert!(
        !literal.contains("criticalSystemReminder"),
        "markdown agents now carry the field; update the vec![agent] json-only claim"
    );
}

/// The Rust side agrees with the legacy shape after this lane: the struct
/// field exists, exactly one parser assigns it (the JSON one), and the
/// markdown parser does not.
#[test]
fn rust_field_exists_and_json_parser_assigns_it() {
    let agents =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/agents.rs"))
            .unwrap();
    assert!(
        agents.contains("pub critical_system_reminder: Option<String>"),
        "AgentDefinition field missing"
    );
    let assignments = agents.matches("agent.critical_system_reminder =").count();
    assert_eq!(
        assignments, 1,
        "expected exactly one assignment (parse_agent_json)"
    );
}

/// The wire is on the subagent loop, and the main thread stays unwired on
/// purpose: legacy's main `ToolUseContext` never carries the field, so a
/// `turn_state.critical_reminder =` assignment in `main.rs` would be a
/// divergence, not a fix.
#[test]
fn critical_reminder_is_wired_on_the_subagent_loop_not_the_main_thread() {
    let rust = rust_sources();
    assert!(
        grep("turn_state.critical_reminder =", &rust).is_empty(),
        "main-thread turn state must not carry the subagent-only reminder"
    );
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let agents = std::fs::read_to_string(root.join("rust/agents.rs")).unwrap();
    assert!(
        agents.contains("critical_system_reminder: definition.critical_system_reminder.clone()"),
        "build_subagent_request no longer forwards the definition's reminder"
    );
    let runner = std::fs::read_to_string(root.join("rust/subagent_runner.rs")).unwrap();
    assert!(
        runner.contains("get_critical_system_reminder_attachment(")
            && runner.contains("request.critical_system_reminder.as_deref()"),
        "the child loop no longer re-sends the reminder"
    );
    // The producer arm itself is live: attachments.rs dispatches it.
    let attach =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/attachments.rs"))
            .unwrap();
    assert!(
        attach.contains("get_critical_system_reminder_attachment(")
            && attach.contains("state.critical_reminder.as_deref()"),
        "producer dispatch moved; re-trace arm 19"
    );
    assert!(attach.contains("pub fn get_critical_system_reminder_attachment"));
}
