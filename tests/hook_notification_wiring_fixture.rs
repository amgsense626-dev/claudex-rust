//! Structural pin for the `Notification` hook dispatcher, lane r143.
//!
//! ## Why a scan fixture
//!
//! `Cargo.toml` declares a `[[bin]]` and no `[lib]`, so a `tests/` file cannot
//! call `hooks::run_notification` or `mcp::resolve_server_elicitation`
//! directly. The behavioural proof therefore lives where the code does, with a
//! real child process:
//!
//! ```text
//!   hooks::tests::notification_hook_receives_the_legacy_payload
//!   hooks::tests::notification_matcher_selects_on_the_notification_type
//!   mcp::tests::an_elicitation_response_fires_the_notification_hook_with_the_legacy_payload
//!   mcp::tests::a_declined_url_elicitation_reports_the_same_notification_text
//!   mcp::tests::an_elicitation_hook_answer_skips_the_response_notification
//!   mcp::tests::session_hooks_reach_a_surface_installed_without_one
//! ```
//!
//! all spawning `tests/hook_notification_fixture.py`. This file is the
//! complement: it fails if the production call sites are removed or the
//! trust gate around the session hand-over disappears, which is the specific
//! regression r140 measured ("`HookEvent::Notification` has 0 production
//! dispatchers"). It also pins that the behavioural tests exist, so deleting a
//! test to make the scan green is not a way out.
//!
//! Every scan was mutation-checked: removing the `notify_elicitation_response`
//! call from either resolver turns its arm red, and deleting the
//! `install_session_elicitation_hooks` block in `main.rs` turns the hand-over
//! scan red.

use std::{fs, path::Path};

fn source(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The text of one top-level `fn name(` body, from the declaration through its
/// matching closing brace at column 0. Hook and resolver functions in this tree
/// follow that layout; the brace count keeps nested blocks honest.
fn function_body<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing `{marker}`"));
    let rest = &source[start..];
    let mut depth = 0usize;
    let mut opened = false;
    for (offset, character) in rest.char_indices() {
        match character {
            '{' => {
                depth += 1;
                opened = true;
            }
            '}' => {
                depth -= 1;
                if opened && depth == 0 {
                    return &rest[..offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("`{marker}` has no closing brace");
}

#[test]
fn the_hook_runner_has_a_notification_dispatcher() {
    let hooks = source("rust/hooks.rs");
    let builder = function_body(&hooks, "pub fn notification_input(");
    for needle in [
        "\"message\"",
        "\"title\"",
        "\"notification_type\"",
        "HookEvent::Notification",
    ] {
        assert!(
            builder.contains(needle),
            "notification_input no longer builds the legacy field {needle}"
        );
    }
    let runner = function_body(&hooks, "pub fn run_notification(");
    assert!(
        runner.contains("self.run_result(HookEvent::Notification"),
        "run_notification must dispatch the Notification event"
    );
    assert!(
        runner.contains("TOOL_HOOK_EXECUTION_TIMEOUT"),
        "the notification batch keeps legacy's TOOL_HOOK_EXECUTION_TIMEOUT_MS budget"
    );
}

#[test]
fn the_elicitation_resolvers_emit_the_response_notification() {
    let mcp = source("rust/mcp.rs");
    let dispatch = function_body(&mcp, "fn notify_elicitation_response(");
    assert!(
        dispatch.contains("run_notification(") && dispatch.contains("\"elicitation_response\""),
        "the elicitation response notification must go through the Notification hook runner"
    );

    let server = function_body(&mcp, "pub fn resolve_server_elicitation(");
    assert!(
        server.contains("notify_elicitation_response(hooks, base, message)"),
        "the form-elicitation happy path must report the final answer"
    );
    assert!(
        server.contains("elicitation_response_text(server, &result)"),
        "the form-elicitation hook-error path must still report the dialog answer"
    );

    let url = function_body(&mcp, "fn resolve_url_elicitation(");
    assert!(
        url.contains("notify_elicitation_response(hooks, base, message)"),
        "the URL-elicitation happy path must report the final answer"
    );
    assert!(
        url.contains("elicitation_response_text(server, &result)"),
        "the URL-elicitation hook-error path must still report the dialog answer"
    );
}

#[test]
fn the_session_hands_its_trust_gated_hooks_to_the_mcp_surface() {
    let main = source("rust/main.rs");
    let install = main
        .find("mcp::install_session_elicitation_hooks(")
        .expect("main.rs must hand the session snapshot to the MCP surface");
    let before = &main[install.saturating_sub(600)..install];
    assert!(
        before.contains("hooks_may_run(registry.trust_gate)"),
        "the hand-over must stay behind legacy's shouldSkipHookDueToTrust gate"
    );
    let call = &main[install..(install + 400).min(main.len())];
    assert!(
        call.contains("registry.hooks.clone()"),
        "the hand-over must carry the session's real hook snapshot"
    );

    let mcp = source("rust/mcp.rs");
    let surface = function_body(&mcp, "pub fn resolve_server_elicitation(");
    assert!(
        surface.contains("active_elicitation_hooks(surface.as_ref())"),
        "the resolver must read the session hand-over when the surface has none"
    );
}

#[test]
fn the_real_child_fixture_and_its_behavioural_tests_are_still_present() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/hook_notification_fixture.py");
    assert!(
        fixture.is_file(),
        "the real-child hook fixture is missing: {}",
        fixture.display()
    );
    let hooks = source("rust/hooks.rs");
    let mcp = source("rust/mcp.rs");
    for (source, name) in [
        (&hooks, "notification_hook_receives_the_legacy_payload"),
        (
            &hooks,
            "notification_matcher_selects_on_the_notification_type",
        ),
        (
            &mcp,
            "an_elicitation_response_fires_the_notification_hook_with_the_legacy_payload",
        ),
        (
            &mcp,
            "a_declined_url_elicitation_reports_the_same_notification_text",
        ),
        (
            &mcp,
            "an_elicitation_hook_answer_skips_the_response_notification",
        ),
        (&mcp, "session_hooks_reach_a_surface_installed_without_one"),
    ] {
        assert!(
            source.contains(&format!("fn {name}(")),
            "the behavioural test `{name}` is missing"
        );
    }
    for source in [&hooks, &mcp] {
        assert!(
            source.contains("tests/hook_notification_fixture.py"),
            "both behavioural suites must spawn the checked-in real child"
        );
    }
}
