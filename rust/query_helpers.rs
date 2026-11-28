//! The reachable half of `src/utils/queryHelpers.ts`.
//!
//! Legacy's file has seven exports. Six are SDK/REPL surface with no Rust
//! counterpart (see §8 of `docs/rust-rewrite/FEATURE_INVENTORY.md` and this
//! lane's report): `normalizeMessage` and `handleOrphanedPermission` are the
//! `QueryEngine` async-generator protocol, `extractReadFilesFromMessages` /
//! `extractBashToolsFromMessages` feed the REPL and print-mode read-file cache,
//! and the 30-second bash-progress throttle lives in `tty.rs` already. The one
//! predicate the Rust query loop genuinely needs is
//! [`is_result_successful`], because the loop's empty-final-text gate and
//! `OutputTransaction`'s terminal validation both encode the same rule.
use crate::api::{ProviderTurn, TurnStatus};

/// `isResultSuccessful` (`queryHelpers.ts:56-94`), over the provider turn that
/// ends a Rust query-loop iteration.
///
/// The SDK-shaped original answers `true` for three message shapes (assistant
/// text/thinking last, user whose blocks are all `tool_result`) and, crucially,
/// for a completed API turn that produced **no** assistant content when the
/// stop reason is `end_turn` (`:83-93`). The Rust loop only calls this after a
/// `Completed` turn with no pending tool calls, so the three content shapes
/// collapse to "the turn has text"; the carve-out is the stop-reason check.
///
/// Measured legacy evidence for the carve-out: `claude.ts:2026` passes an
/// `end_turn` with zero content blocks through instead of throwing, and the
/// comment names the observed drain turn (`stop_reason=end_turn`,
/// `outputTokens=4`, `textContentLength=0`). Without this, the Rust loop would
/// turn a legitimate no-op turn into `completed provider turn has no final
/// text`.
pub fn is_result_successful(turn: &ProviderTurn) -> bool {
    if !matches!(turn.status, TurnStatus::Completed) || !turn.tool_calls.is_empty() {
        return false;
    }
    if !turn.text().is_empty() {
        return true;
    }
    turn.stop_reason.as_deref() == Some("end_turn")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ContentBlock;

    fn completed(content: Vec<ContentBlock>, stop_reason: Option<&str>) -> ProviderTurn {
        ProviderTurn {
            message_id: None,
            content,
            tool_calls: Vec::new(),
            usage: None,
            stop_reason: stop_reason.map(str::to_owned),
            status: TurnStatus::Completed,
        }
    }

    #[test]
    fn a_completed_turn_with_text_is_successful() {
        let turn = completed(vec![ContentBlock::Text("answer".into())], Some("end_turn"));
        assert!(is_result_successful(&turn));
        // Legacy's stopReason carve-out is not the only success shape: text is
        // successful even when the provider reports no stop reason.
        let turn = completed(vec![ContentBlock::Text("answer".into())], None);
        assert!(is_result_successful(&turn));
    }

    #[test]
    fn an_empty_end_turn_is_the_legacy_carve_out() {
        assert!(is_result_successful(&completed(
            Vec::new(),
            Some("end_turn")
        )));
        // Any other stop reason still needs content.
        assert!(!is_result_successful(&completed(
            Vec::new(),
            Some("max_tokens")
        )));
        assert!(!is_result_successful(&completed(Vec::new(), None)));
    }

    #[test]
    fn pending_tool_calls_and_failed_turns_are_not_results() {
        let mut with_tools = completed(Vec::new(), Some("end_turn"));
        with_tools.tool_calls.push(crate::tools::ToolCall {
            id: "t1".into(),
            name: "Read".into(),
            input: serde_json::json!({"file_path": "x"}),
        });
        assert!(!is_result_successful(&with_tools));

        let mut failed = completed(Vec::new(), Some("end_turn"));
        failed.status = TurnStatus::Failed("boom".into());
        assert!(!is_result_successful(&failed));
    }
}
