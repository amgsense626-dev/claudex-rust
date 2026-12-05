//! Lane r74-hookasync: the attachment arms' producer status, pinned by source
//! scans that go red the day the structure changes.
//!
//! ## What this file is for
//!
//! `Attachment::AsyncHookResponse`, `Attachment::TeammateMailbox` and
//! `Attachment::TeamContext` all exist as typed variants with renderers. The
//! async arm now HAS a producer (r153); the swarm pair does not. The scans below
//! keep the remaining structural fact and the new async wiring pinned.
//!
//! `Cargo.toml` declares a `[[bin]]` and no `[lib]`, so a `tests/` file cannot
//! `use codeness::attachments::…` to drive a renderer. What it CAN do — and what
//! an in-module test cannot — is scan the tree. The behavioural half lives in
//! `rust/attachments.rs`:
//!
//! ```text
//!   two present fields render as two separately wrapped blocks
//!       -> async_hook_response_wraps_each_present_field_separately
//!       -> async_hook_response_yields_one_block_per_present_field  (counts)
//!   the arm is constructed by the producer (r153)
//!       -> the scans below
//! ```
//!
//! ## r153 update: the async half is no longer a gap
//!
//! Legacy's `async_hook_response` is built by
//! `getAsyncHookResponseAttachments` (`src/utils/attachments.ts:3462-3514`),
//! which drains a **process-global `pendingHooks` Map**
//! (`src/utils/hooks/AsyncHookRegistry.ts:28`) filled by
//! `registerPendingAsyncHook` from `executeInBackground` (`hooks.ts:253`).
//! That registry, its `responseAttachmentSent` bookkeeping,
//! `removeDeliveredAsyncHooks` and `finalizePendingAsyncHooks` have no Rust
//! counterpart. `ProcessHooks::spawn_background` (`hooks.rs:1792`) runs an
//! `async` hook detached and keeps only a `HookRunResult`; for `asyncRewake` it
//! pushes a **String** onto a notification queue, never an attachment payload.
//!
//! r153 supplied both halves: `AsyncHookRegistry` in `rust/hooks.rs` and the
//! attachment producer in `rust/attachments.rs`, installed from `ask_rich`.
//! The async test below pins those links; this file no longer claims the arm is
//! unbuilt.
//!
//! The swarm pair is the same shape one layer deeper: nothing in `rust/` builds
//! either attachment, and `swarm::spawn::spawn_teammate` has **no caller outside
//! `swarm/`**, so this binary cannot create the teammate whose transcript would
//! carry one. The missing piece there is the SPAWNER, not the attachment.
//!
//! ## Mutation note
//!
//! Each scan below was mutation-checked: adding a `Attachment::AsyncHookResponse`
//! construction to `rust/hooks.rs` turns
//! `async_hook_response_has_no_production_constructor` red, and adding one to
//! `rust/main.rs` turns the swarm scan red. The count assertions were checked the
//! same way by joining the two render calls into one.

use std::path::{Path, PathBuf};

/// Every `.rs` file under `rust/`, recursing into subdirectories.
///
/// Same walker as `tests/collapse_wiring_fixture.rs` and
/// `tests/agent_summary_wiring_fixture.rs`; kept local so this file has no
/// cross-fixture coupling.
fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).expect("rust/ must be readable") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            out.extend(rust_sources(&path));
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
    out
}

fn rust_tree() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("rust")
}

/// Not a comment line, and not blank.
fn is_code(line: &str) -> bool {
    let trimmed = line.trim_start();
    !trimmed.is_empty()
        && !trimmed.starts_with("//")
        && !trimmed.starts_with("///")
        && !trimmed.starts_with("//!")
}

/// The `Attachment` variant names on `line` that the line CONSTRUCTS.
///
/// `Attachment::Foo { .. }` and `Attachment::Foo { field, .. }` in a `match` arm
/// are pattern matches; a construction is `Attachment::Foo {` followed by real
/// field initialisers. Rather than parse Rust, this classifies by the line's own
/// shape plus the enclosing function, which is how the naming sites in this tree
/// actually read:
///
/// * `attachment_type` (`:2380`) and `attachment_content_blocks` (`:7922`) are
///   the ONLY production functions that name these variants, and both match;
/// * the one construction in the tree is the test helper `async_hook_response`
///   (`:11646`), which sits under `#[cfg(test)]`.
///
/// `variants` is a parameter, not a constant, because the two callers own
/// disjoint arms: scanning all three at once would make the swarm test count the
/// async-hook helper and fail on a file that is behaving correctly.
fn constructions_on_line(line: &str, variants: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    if !is_code(line) {
        return out;
    }
    for variant in variants {
        let needle = format!("Attachment::{variant}");
        let Some(at) = line.find(&needle) else {
            continue;
        };
        let after = &line[at + needle.len()..];
        let Some(brace) = after.find('{') else {
            continue;
        };
        let body = after[brace + 1..].trim_start();
        // `{ .. }` or `{ field, .. }` is a pattern; `{ process_id: … }` — or a
        // brace that opens a multi-line construction — is not.
        let is_pattern = body.starts_with("..") || body.contains(", ..");
        if !is_pattern {
            out.push((*variant).to_owned());
        }
    }
    out
}

/// Every construction-shaped `Attachment::<variant>` site in `text`, as
/// `(1-based line, variant)`.
fn constructions(text: &str, variants: &[&str]) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (index, line) in text.lines().enumerate() {
        for variant in constructions_on_line(line, variants) {
            out.push((index + 1, variant));
        }
    }
    out
}

/// `Attachment::AsyncHookResponse` now has a production producer: the
/// r153 plain-`async` registry is drained by
/// `get_async_hook_response_attachments` (`rust/attachments.rs`), called from
/// the ordered pipeline, and installed by `ask_rich` in `rust/main.rs`.
///
/// This replaces the r74 verdict, which pinned the producer's ABSENCE. The
/// replacement pins the four links that make it live; if any disappears the
/// attachment arm becomes inert again and this test goes red with the reason.
/// The swarm half of this file is unchanged: neither swarm arm has a producer.
#[test]
fn async_hook_response_has_a_production_producer_and_is_installed() {
    let tree = rust_tree();
    let attachments_path = tree.join("attachments.rs");
    let attachments = std::fs::read_to_string(&attachments_path).expect("attachments.rs");

    assert!(
        attachments.contains("pub fn get_async_hook_response_attachments("),
        "the producer named by legacy getAsyncHookResponseAttachments is missing"
    );
    assert!(
        attachments.contains("get_async_hook_response_attachments(registry)"),
        "the producer exists but the ordered pipeline never calls it"
    );
    assert!(
        attachments.contains("pub async_hook_registry:"),
        "PromptTurnState no longer carries the registry seam the producer reads"
    );
    assert!(
        attachments.contains("if let Some(registry) = state.async_hook_registry.as_ref()"),
        "the pipeline's async arm no longer consumes the installed registry"
    );

    let main = std::fs::read_to_string(tree.join("main.rs")).expect("main.rs");
    assert!(
        main.contains(
            "turn_state.async_hook_registry = Some(registry.hooks.async_hook_registry());"
        ),
        "ask_rich no longer installs the live ProcessHooks registry on the turn state;          the producer would be green in unit tests and inert on every real turn"
    );

    // The arm may be constructed only in attachments.rs (the producer and its
    // test helper). A construction in hooks.rs/main.rs would mean a second,
    // unsynchronised producer; the r74 scan's outside-empty assertion still
    // holds and is cheap to keep.
    let mut outside = Vec::new();
    for path in rust_sources(&tree) {
        if path == attachments_path {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        for (index, line) in text.lines().enumerate() {
            if is_code(line) && line.contains("Attachment::AsyncHookResponse") {
                outside.push(format!("{}:{}", path.display(), index + 1));
            }
        }
    }
    assert!(
        outside.is_empty(),
        "the async arm is constructed outside rust/attachments.rs: {outside:?}"
    );
}

/// `Attachment::TeammateMailbox` and `Attachment::TeamContext` have renderers
/// that return `Vec::new()`, and nothing anywhere builds either one.
///
/// The gate is NOT the reason, and inheriting that belief would be wrong:
/// `isAgentSwarmsEnabled()` in this port is
/// `is_ant || env_truthy(CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS)`
/// (`rust/tools/agent_tool.rs:493`), so an environment variable opens it. The
/// real gap is structural, one layer deeper than the attachments:
///
/// * nothing in `rust/` constructs either attachment (this test);
/// * `swarm::spawn::spawn_teammate` (`rust/swarm/spawn.rs:1406`) has no caller
///   outside `swarm/`, so this binary cannot create the teammate whose
///   transcript would carry them (asserted below).
///
/// That second assertion is the important one. Wiring a producer behind the
/// swarms gate would still produce nothing, because no teammate session can
/// exist to have a mailbox. Naming the spawner as the missing piece is the point.
#[test]
fn swarm_attachments_have_no_production_constructor_and_no_teammate_can_exist() {
    let tree = rust_tree();
    let attachments = tree.join("attachments.rs");
    let text = std::fs::read_to_string(&attachments).expect("attachments.rs");
    let hits = constructions(&text, &["TeammateMailbox", "TeamContext"]);

    // Both arms render `Vec::new()` in production (`:8813`, `:8817`) and are named
    // only by their `type` tag (`:2417`, `:2418`) and those two renderer arms.
    assert!(
        hits.is_empty(),
        "neither swarm arm may have a construction site in attachments.rs; \
         found {hits:?}. Both production uses are match arms."
    );

    let mut outside = Vec::new();
    for path in rust_sources(&tree) {
        if path == attachments {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        for (index, line) in text.lines().enumerate() {
            if !is_code(line) {
                continue;
            }
            // The TYPE `TeamContext` exists in `tools/team.rs` (a different,
            // live struct) and `InitialTeamContext` in the permission bridge, so
            // the scan matches the ATTACHMENT spelling only.
            if line.contains("Attachment::TeammateMailbox")
                || line.contains("Attachment::TeamContext")
            {
                outside.push(format!("{}:{}", path.display(), index + 1));
            }
        }
    }
    assert!(
        outside.is_empty(),
        "r74 measured ZERO construction sites for either swarm attachment outside \
         rust/attachments.rs. Found: {outside:?}."
    );

    // The structural fact that makes the arms unreachable, stated as its own
    // assertion so a future spawner wire fails HERE with a readable message
    // instead of leaving the tests above quietly stale.
    let mut spawn_callers = Vec::new();
    let swarm_dir = tree.join("swarm");
    for path in rust_sources(&tree) {
        // Definitions and tests inside `swarm/` do not make the spawner reachable
        // from a live session; a caller OUTSIDE it does.
        if path.starts_with(&swarm_dir) {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        for (index, line) in text.lines().enumerate() {
            if is_code(line) && line.contains("spawn_teammate") {
                spawn_callers.push(format!("{}:{}", path.display(), index + 1));
            }
        }
    }
    assert!(
        spawn_callers.is_empty(),
        "`swarm::spawn::spawn_teammate` now has a caller OUTSIDE rust/swarm/ \
         ({spawn_callers:?}). That is the missing piece named in this file's \
         header: with a spawner, a teammate session can exist, and then the \
         `teammate_mailbox` / `team_context` producers become real work rather \
         than invented code. Re-measure both arms and rewrite this file's verdict \
         in the same commit."
    );
}

/// The swarms gate is flippable, and this pins WHICH input flips it.
///
/// This exists because an earlier audit recorded the gate as "OFF in this build"
/// and left the impression it could never open. It can: the env leg is an
/// ordinary `isEnvTruthy` allowlist. What cannot happen is a teammate existing —
/// see the test above. Pinning the gate's shape keeps a future reader from
/// repeating the "always false" mistake in either direction.
#[test]
fn the_swarms_gate_is_env_flippable_not_constant_false() {
    let path = rust_tree().join("tools").join("agent_tool.rs");
    let text = std::fs::read_to_string(&path).expect("agent_tool.rs");
    assert!(
        text.contains("pub fn swarms_enabled_for(is_ant: bool, teams_env: Option<String>) -> bool"),
        "the pure decision function this test reasons about moved; re-measure \
         before trusting the claim below"
    );
    assert!(
        text.contains("is_ant || env_truthy(teams_env)"),
        "`swarms_enabled_for` must remain `is_ant || env_truthy(teams_env)`. If it \
         became a constant `false`, the swarm arms would be gated by two \
         independent dead ends instead of one, and this file's header would be \
         wrong about which one is load-bearing."
    );
    assert!(
        text.contains(r#"pub const TEAMS_ENV: &str = "CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS";"#),
        "the env var name is the contract between the gate and its callers"
    );
}
