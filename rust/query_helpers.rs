//! Final-answer recovery and validation shared by the query loops and output writer.
use crate::api::{ContentBlock, ProviderTurn, RichMessage, RichOptions, TurnStatus};

const FINAL_ANSWER_REQUEST: &str = "Please give the user your final answer now, using the information and tool results already available.";
const CONTINUE_TASK_REQUEST: &str = "Continue the user's task. If you need an available tool to do the work, call it now. Otherwise, give the user your final answer.";

fn has_visible_answer(turn: &ProviderTurn) -> bool {
    turn.content
        .iter()
        .any(|block| matches!(block, ContentBlock::Text(text) if !text.trim().is_empty()))
}

fn has_reasoning(turn: &ProviderTurn) -> bool {
    turn.content.iter().any(|block| match block {
        ContentBlock::Reasoning(text) | ContentBlock::Thinking { thinking: text, .. } => {
            !text.trim().is_empty()
        }
        ContentBlock::RedactedThinking { data } => !data.is_empty(),
        _ => false,
    }) || crate::tokens::ReportedOutputUsage::from_usage(turn.usage.as_ref())
        .reasoning
        .is_some_and(|n| n > 0)
}

/// One attempt per user prompt to turn a reasoning-only response into an answer.
#[derive(Default)]
pub(crate) enum FinalAnswerRecovery {
    #[default]
    Available,
    Requested,
    Used,
}

impl FinalAnswerRecovery {
    pub(crate) fn prepare(
        &self,
        history: &mut Vec<RichMessage>,
        options: &mut RichOptions,
        has_completed_tools: bool,
    ) {
        if matches!(self, Self::Requested) {
            // A reasoning-only response can precede the first action. Keep
            // the original tool selection until this prompt has a tool receipt.
            let instruction = if has_completed_tools {
                options.tools.retain(|tool| tool.name == "StructuredOutput");
                if options.tools.is_empty()
                    || !matches!(
                        options.tool_choice.as_deref(),
                        Some("StructuredOutput" | "none")
                    )
                {
                    options.tool_choice = None;
                }
                FINAL_ANSWER_REQUEST
            } else {
                CONTINUE_TASK_REQUEST
            };
            history.push(RichMessage::meta_user(instruction));
        }
    }

    pub(crate) fn allows_call(&self, name: &str, options: &RichOptions) -> bool {
        !matches!(self, Self::Requested)
            || (options.tools.iter().any(|tool| tool.name == name)
                && match options.tool_choice.as_deref() {
                    None | Some("auto" | "required") => true,
                    Some("none") => false,
                    Some(chosen) => chosen == name,
                })
    }

    pub(crate) fn observe(
        &mut self,
        turn: &ProviderTurn,
        options: &RichOptions,
    ) -> anyhow::Result<bool> {
        let requested = matches!(self, Self::Requested);
        if turn
            .tool_calls
            .iter()
            .any(|call| !self.allows_call(&call.name, options))
        {
            anyhow::bail!("The provider requested another tool while preparing the final answer.");
        }
        if requested {
            *self = Self::Used;
        }
        if !turn.tool_calls.is_empty() || has_visible_answer(turn) {
            return Ok(false);
        }
        let completed = turn.status == TurnStatus::Completed
            && matches!(turn.stop_reason.as_deref(), Some("end_turn") | None);
        let output_limited = matches!(&turn.status, TurnStatus::Incomplete(reason) if crate::api::is_output_limit_stop(reason));
        if !(completed || output_limited) || !(requested || has_reasoning(turn)) {
            return Ok(false);
        }
        if !matches!(self, Self::Available) {
            anyhow::bail!(
                "The provider returned no final answer after a follow-up request. Try a lower reasoning effort or increase the output token limit."
            );
        }
        *self = Self::Requested;
        Ok(true)
    }
}

/// Accept a visible answer or a genuinely empty `end_turn` drain
/// (`queryHelpers.ts:83-93`). A model that only reasoned still owes an answer.
pub fn is_result_successful(turn: &ProviderTurn) -> bool {
    if !matches!(turn.status, TurnStatus::Completed) || !turn.tool_calls.is_empty() {
        return false;
    }
    if has_visible_answer(turn) {
        return true;
    }
    turn.stop_reason.as_deref() == Some("end_turn") && !has_reasoning(turn)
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
    fn final_answer_recovery_recognizes_private_reasoning_and_rejects_a_second_empty_reply() {
        let stop = Some("end_turn");
        let mut hidden = completed(vec![ContentBlock::Text(" \n".into())], stop);
        for detail in ["completion_tokens_details", "output_tokens_details"] {
            hidden.usage = Some(serde_json::json!({(detail): {"reasoning_tokens": 17}}));
            assert!(!is_result_successful(&hidden));
            let options = RichOptions::default();
            let mut recovery = FinalAnswerRecovery::default();
            assert!(recovery.observe(&hidden, &options).unwrap());
            assert!(
                recovery
                    .observe(&completed(Vec::new(), stop), &options)
                    .is_err()
            );
        }
        for reason in ["max_output_tokens", "max_tokens", "length"] {
            hidden.status = TurnStatus::Incomplete(reason.into());
            let mut recovery = FinalAnswerRecovery::default();
            assert!(recovery.observe(&hidden, &RichOptions::default()).unwrap());
        }
        let drain = completed(Vec::new(), stop);
        assert!(is_result_successful(&drain));
        assert!(
            !FinalAnswerRecovery::default()
                .observe(&drain, &RichOptions::default())
                .unwrap()
        );
    }

    #[test]
    fn a_final_answer_retry_preserves_effort_and_permits_only_the_output_schema() {
        let thinking = completed(
            vec![ContentBlock::Reasoning("draft".into())],
            Some("end_turn"),
        );
        let mut recovery = FinalAnswerRecovery::default();
        let mut options = RichOptions {
            reasoning_effort: Some("max".into()),
            tools: ["Read", "StructuredOutput"]
                .map(|name| {
                    crate::tools::ToolDefinition::new(
                        name,
                        "",
                        serde_json::json!({"type":"object"}),
                    )
                })
                .into(),
            ..RichOptions::default()
        };
        assert!(recovery.observe(&thinking, &options).unwrap());
        let mut wire = vec![RichMessage::user("hi")];
        recovery.prepare(&mut wire, &mut options, true);
        assert_eq!(wire.len(), 2);
        assert_eq!(wire[1].is_meta, Some(true));
        assert_eq!(options.reasoning_effort.as_deref(), Some("max"));
        assert!(!recovery.allows_call("Read", &options));
        assert!(recovery.allows_call("StructuredOutput", &options));
        let mut unexpected = thinking;
        unexpected.tool_calls.push(crate::tools::ToolCall {
            id: "replayed".into(),
            name: "Read".into(),
            input: serde_json::json!({}),
        });
        assert!(recovery.observe(&unexpected, &options).is_err());
        assert!(
            !FinalAnswerRecovery::default()
                .observe(&unexpected, &options)
                .unwrap()
        );
    }

    #[test]
    fn recovery_before_any_tool_result_keeps_the_callers_tool_choice() {
        let retry = FinalAnswerRecovery::Requested;
        let tools: Vec<_> = ["Read", "Write", "StructuredOutput"]
            .map(|name| {
                crate::tools::ToolDefinition::new(name, "", serde_json::json!({"type":"object"}))
            })
            .into();
        for choice in [
            None,
            Some("auto"),
            Some("none"),
            Some("required"),
            Some("Read"),
            Some("StructuredOutput"),
        ] {
            let mut options = RichOptions {
                tools: tools.clone(),
                tool_choice: choice.map(str::to_owned),
                ..RichOptions::default()
            };
            let mut history = vec![RichMessage::user("create the artifact")];
            retry.prepare(&mut history, &mut options, false);
            assert_eq!(options.tool_choice.as_deref(), choice);
            assert_eq!(options.tools, tools);
            assert_eq!(history.last().unwrap().is_meta, Some(true));
            let accepts_any = matches!(choice, None | Some("auto" | "required"));
            for tool in &tools {
                assert_eq!(
                    retry.allows_call(&tool.name, &options),
                    accepts_any || choice == Some(tool.name.as_str())
                );
            }
            assert!(!retry.allows_call("Unadvertised", &options));
        }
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
