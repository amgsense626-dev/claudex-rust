//! The `handlePromptSubmit` contract: one submitted buffer, one dispatch arm.
//!
//! `src/utils/handlePromptSubmit.ts` is the only place that rewrites what the
//! user typed before a turn starts: it strips the queue-processor early return,
//! drops blank input, expands `[Pasted text #N]` references, recognises a
//! leading slash command, and routes the result either to the live queue
//! (`:314-351`) or to `executeUserInput` (`:360-387`). The TUI already did all
//! of that inside [`super::InteractiveState::submit`], but as one unnamed block
//! of state mutation, so no test could say which arm a given buffer took.
//!
//! This module is that block extracted as a pure decision:
//!
//! * [`handle_prompt_submit`] takes the raw buffer, the paste store and the
//!   busy flag and returns a [`SubmitDecision`];
//! * the decision names the handler the arm belongs to ([`SubmitHandler`]) and,
//!   for a dispatch, carries the rewrite the handler receives
//!   ([`PromptSubmission`]);
//! * `InteractiveState::submit` still owns the state effects (history push,
//!   input clearing, the enqueue call) and maps the decision back onto the
//!   existing [`super::InteractiveOutcome`] variants, so routing the live path
//!   through this function changed no observable behaviour.
//!
//! Deliberate scope limits, matching the TUI's existing submit path:
//! * the legacy queue-processor arm (`queuedCommands?.length`, `:150-172`)
//!   belongs to `TurnQueue`'s drain, not to a keystroke, so it is not modelled
//!   here;
//! * `mode`/`skipSlashCommands` are not inputs: the TUI's buffer encodes bash
//!   mode as a leading `!` and has no bridge-origin submits, and both are
//!   carried through unchanged by every arm;
//! * `@`-mention files are surfaced on the submission but resolved by the
//!   prompt turn (`attachments::process_at_mentioned_files`), exactly where
//!   legacy's `processUserInput` does it. The contract owns the *dispatch*, not
//!   the attachment reads.

#[cfg(test)]
use serde_json::Value;

use super::prompt_editor::{self, PastedContents};
use super::trailing_backslashes;
use crate::attachments;

/// The handler an arm is handed to. Tests assert this directly; the live TUI
/// maps `Slash` and `Prompt` onto the same [`super::InteractiveOutcome::Submit`]
/// because `run_tui` resolves both through the slash dispatcher (a plain prompt
/// degrades to `Action::Prompt`), while `Queue` is the one arm that must not
/// start a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubmitHandler {
    /// `slash::dispatch_with_plugins`: the host's `Action` handler.
    Slash,
    /// The prompt turn (`run_prompt`/`ask`), including the `@`-mention
    /// attachment resolution it performs.
    Prompt,
    /// `TurnQueue::enqueue_user_prompt`: the busy-period producer
    /// (`handlePromptSubmit.ts:314-351`).
    Queue,
}

/// A slash invocation parsed the way legacy parses it at
/// `handlePromptSubmit.ts:230-237`: the name ends at the first ASCII space and
/// the arguments are the trimmed remainder. This is only the *classification*;
/// alias resolution and enablement stay in `slash::dispatch`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SlashInvocation {
    pub name: String,
    pub args: String,
}

/// One submit after the contract's rewrites, as the chosen handler receives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PromptSubmission {
    /// The value handed to the handler: trimmed, with `[Pasted text #N]`
    /// references expanded (`handlePromptSubmit.ts:216`).
    pub text: String,
    /// The trimmed value before expansion — legacy's `preExpansionValue`
    /// (`:339`, `:363`), which history and queued commands retain.
    pub pre_expansion: String,
    pub handler: SubmitHandler,
    /// `Some` only when the expanded text starts with `/`.
    pub slash: Option<SlashInvocation>,
    /// `@`-mentioned files in source order, deduplicated by the shared
    /// extractor (`attachments.ts:2755-2788`). Always empty for a slash arm:
    /// legacy lets the slash command own its own argument interpretation.
    pub mentions: Vec<String>,
    /// Live `[Pasted text #N]` references (`tengu_paste_text`'s
    /// `pastedTextCount`, `:220-224`).
    pub pasted_texts: usize,
    /// Their UTF-16 content length sum, because `String.length` is what legacy
    /// measures.
    pub pasted_text_bytes: usize,
    /// Image pastes whose `[Image #N]` placeholder is still in the text
    /// (`:178-187`). The TUI does not forward image payloads on this path yet;
    /// the count keeps the contract honest about what was dropped.
    pub images: usize,
}

/// Inputs to [`handle_prompt_submit`]. Borrowed so the contract never clones
/// the paste payloads just to classify them.
pub(crate) struct PromptSubmit<'a> {
    /// The raw prompt buffer, untrimmed.
    pub input: &'a str,
    pub pasted_contents: &'a PastedContents,
    /// `queryGuard.isActive || isExternalLoading` in legacy (`:314`).
    pub busy: bool,
}

/// The contract's result. The three non-dispatch arms are legacy's silent
/// returns; the TUI turns them back into `Ignore`/`Redraw`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SubmitDecision {
    /// `input.trim() === ''` (`handlePromptSubmit.ts:188-190`).
    Empty,
    /// A bare `/` keeps the live command list visible instead of submitting
    /// (this is the TUI's own guard at `tty.rs`'s `submit`).
    CommandList,
    /// An odd number of trailing backslashes continues on a fresh line rather
    /// than submitting.
    Continue,
    Dispatch(PromptSubmission),
}

/// Port of `handlePromptSubmit`'s input preprocessing and dispatch choice.
///
/// Order is legacy's own: blank input, the bare-slash guard, the continuation
/// check, paste expansion, slash classification, then the busy enqueue. The
/// first four checks run on the raw/trimmed buffer; only the classification
/// sees the expanded text, so a pasted `/model` expands first and then routes
/// as a slash command, exactly as `finalInput` does at `:216-229`.
pub(crate) fn handle_prompt_submit(request: PromptSubmit<'_>) -> SubmitDecision {
    let trimmed = request.input.trim();
    if trimmed.is_empty() {
        return SubmitDecision::Empty;
    }
    if trimmed == "/" {
        return SubmitDecision::CommandList;
    }
    // The TUI's continuation key (`tty.rs`'s `submit`) reads the untrimmed
    // buffer, and so does legacy's trailing-backslash check.
    if trailing_backslashes(request.input) % 2 == 1 {
        return SubmitDecision::Continue;
    }

    let text = prompt_editor::expand_pasted_text(trimmed, request.pasted_contents);
    let slash = slash_invocation(&text);
    let mentions = match slash {
        Some(_) => Vec::new(),
        None => attachments::extract_at_mentioned_files(&text),
    };
    // Legacy's order: an immediate local-jsx command may run while the guard is
    // active, and every other active submit is queued (`:248-351`). The TUI has
    // no immediate-command arm on this keystroke path, so busy always wins —
    // the same result the live `submit` produced before this seam.
    let handler = if request.busy {
        SubmitHandler::Queue
    } else if slash.is_some() {
        SubmitHandler::Slash
    } else {
        SubmitHandler::Prompt
    };
    let (pasted_texts, pasted_text_bytes) = pasted_text_stats(trimmed, request.pasted_contents);
    let images = retained_image_count(trimmed, request.pasted_contents);

    SubmitDecision::Dispatch(PromptSubmission {
        text,
        pre_expansion: trimmed.to_owned(),
        handler,
        slash,
        mentions,
        pasted_texts,
        pasted_text_bytes,
        images,
    })
}

/// `finalInput.trim().startsWith('/')` plus the name/args split at
/// `handlePromptSubmit.ts:229-237`.
fn slash_invocation(text: &str) -> Option<SlashInvocation> {
    let rest = text.strip_prefix('/')?;
    Some(match rest.find(' ') {
        Some(space) => SlashInvocation {
            name: rest[..space].to_owned(),
            args: rest[space + 1..].trim().to_owned(),
        },
        None => SlashInvocation {
            name: rest.to_owned(),
            args: String::new(),
        },
    })
}

/// Legacy's `tengu_paste_text` pair (`:217-224`): only references whose store
/// entry is a text paste count, and the sum is `content.length` in UTF-16.
fn pasted_text_stats(text: &str, pasted: &PastedContents) -> (usize, usize) {
    let mut count = 0;
    let mut bytes = 0;
    for id in prompt_editor::referenced_ids(text) {
        let Some(value) = pasted.get(&id) else {
            continue;
        };
        if value["type"] != "text" {
            continue;
        }
        count += 1;
        bytes += value["content"]
            .as_str()
            .map(|content| content.encode_utf16().count())
            .unwrap_or(0);
    }
    (count, bytes)
}

/// Images survive a submit only while their `[Image #N]` placeholder is still
/// in the text (`:178-187`); a deleted pill drops the image. `isValidImagePaste`
/// is `type === 'image' && content !== ''`.
fn retained_image_count(text: &str, pasted: &PastedContents) -> usize {
    let references = prompt_editor::referenced_ids(text);
    pasted
        .iter()
        .filter(|(id, value)| {
            value["type"] == "image"
                && references.iter().any(|reference| reference == *id)
                && value["content"]
                    .as_str()
                    .is_some_and(|content| !content.is_empty())
        })
        .count()
}

/// The shape a fixture uses for a text paste. Kept beside the contract so the
/// tests cannot drift from the `[Pasted text #N]` store layout
/// `prompt_editor::expand_pasted_text` reads.
#[cfg(test)]
fn text_paste(id: u64, content: &str) -> Value {
    serde_json::json!({ "id": id, "type": "text", "content": content })
}

/// The image-paste entry shape from `image_paste::image_paste_entry`.
#[cfg(test)]
fn image_paste(id: u64, content: &str) -> Value {
    serde_json::json!({ "id": id, "type": "image", "content": content, "mediaType": "image/png" })
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::tty::{HistoryStore, InputEvent, InteractiveOutcome, InteractiveState};

    fn empty() -> PastedContents {
        PastedContents::new()
    }

    fn fixture_state() -> InteractiveState {
        InteractiveState::with_history(HistoryStore::in_memory("submit-fixture", None), (80, 24))
    }

    fn dispatch(input: &str, pasted: &PastedContents, busy: bool) -> PromptSubmission {
        match handle_prompt_submit(PromptSubmit {
            input,
            pasted_contents: pasted,
            busy,
        }) {
            SubmitDecision::Dispatch(submission) => submission,
            other => panic!("expected a dispatch for {input:?}, got {other:?}"),
        }
    }

    /// A normal prompt is trimmed once and handed to the prompt turn with no
    /// rewrite: `handlePromptSubmit.ts:174-190` then `:360-387`.
    #[test]
    fn submit_normal_prompt_routes_to_the_prompt_handler() {
        let pasted = empty();
        let submission = dispatch("  fix the parser \n", &pasted, false);
        assert_eq!(submission.handler, SubmitHandler::Prompt);
        assert_eq!(submission.text, "fix the parser");
        assert_eq!(submission.pre_expansion, "fix the parser");
        assert_eq!(submission.slash, None);
        assert!(submission.mentions.is_empty());
        assert_eq!(
            (submission.pasted_texts, submission.pasted_text_bytes),
            (0, 0)
        );
        assert_eq!(submission.images, 0);
    }

    /// A leading slash is classified for the slash dispatcher, with the name
    /// ending at the first ASCII space and the arguments trimmed
    /// (`handlePromptSubmit.ts:229-237`).
    #[test]
    fn submit_slash_routes_to_the_slash_handler_with_name_and_args() {
        let pasted = empty();
        let submission = dispatch("/model  opus  4 ", &pasted, false);
        assert_eq!(submission.handler, SubmitHandler::Slash);
        assert_eq!(submission.text, "/model  opus  4");
        assert_eq!(
            submission.slash,
            Some(SlashInvocation {
                name: "model".to_owned(),
                args: "opus  4".to_owned(),
            })
        );
        assert!(submission.mentions.is_empty());

        let bare = dispatch("/compact", &pasted, false);
        assert_eq!(bare.handler, SubmitHandler::Slash);
        assert_eq!(
            bare.slash,
            Some(SlashInvocation {
                name: "compact".to_owned(),
                args: String::new(),
            })
        );
    }

    /// Paste references are expanded before classification, history keeps the
    /// placeholder, and the text-paste stats match legacy's UTF-16 count
    /// (`handlePromptSubmit.ts:216-224`).
    #[test]
    fn submit_pasted_text_expands_refs_and_keeps_the_placeholder_as_raw() {
        let mut pasted = empty();
        pasted.insert("1".to_owned(), text_paste(1, "line one\nline two"));
        let submission = dispatch("explain [Pasted text #1] please", &pasted, false);
        assert_eq!(submission.handler, SubmitHandler::Prompt);
        assert_eq!(submission.text, "explain line one\nline two please");
        assert_eq!(submission.pre_expansion, "explain [Pasted text #1] please");
        assert_eq!(submission.pasted_texts, 1);
        assert_eq!(
            submission.pasted_text_bytes,
            "line one\nline two".encode_utf16().count()
        );
        assert_eq!(submission.images, 0);
    }

    /// A paste whose own content contains a reference-looking string is not
    /// re-expanded: only references from the original buffer are replaced
    /// (`prompt_editor::expand_pasted_text`).
    #[test]
    fn submit_paste_expansion_is_not_recursive() {
        let mut pasted = empty();
        pasted.insert("1".to_owned(), text_paste(1, "keep [Pasted text #2]"));
        pasted.insert("2".to_owned(), text_paste(2, "DO NOT INSERT"));
        let submission = dispatch("[Pasted text #1]", &pasted, false);
        assert_eq!(submission.text, "keep [Pasted text #2]");
        assert_eq!(
            submission.pasted_texts, 1,
            "only the referenced store entry"
        );
    }

    /// An `@`-mention is surfaced for the prompt turn to resolve; the text is
    /// handed over unchanged (the attachment read is `processUserInput`'s job,
    /// `handlePromptSubmit.ts:360-387`).
    #[test]
    fn submit_attachment_mention_surfaces_the_mentions_for_the_prompt_turn() {
        let pasted = empty();
        let submission = dispatch(
            "compare @src/main.rs with @\"docs/notes.md\"",
            &pasted,
            false,
        );
        assert_eq!(submission.handler, SubmitHandler::Prompt);
        assert_eq!(
            submission.text,
            "compare @src/main.rs with @\"docs/notes.md\""
        );
        assert_eq!(
            submission.mentions,
            // The extractor's quoted pass runs first, exactly like
            // `extractAtMentionedFiles` (`attachments.ts:2755-2788`).
            vec!["docs/notes.md".to_owned(), "src/main.rs".to_owned()]
        );
    }

    /// A slash command keeps its mentions empty: the command owns its own
    /// argument interpretation, and the mention extractor only runs on the
    /// prompt arm.
    #[test]
    fn submit_slash_does_not_run_the_mention_extractor() {
        let pasted = empty();
        let submission = dispatch("/review @src/main.rs", &pasted, false);
        assert_eq!(submission.handler, SubmitHandler::Slash);
        assert!(submission.mentions.is_empty());
    }

    /// Images survive only with a live `[Image #N]` placeholder; an image whose
    /// pill was deleted is dropped, and a non-image paste is never counted
    /// (`handlePromptSubmit.ts:178-187`).
    #[test]
    fn submit_counts_only_referenced_image_pastes() {
        let mut pasted = empty();
        pasted.insert("1".to_owned(), image_paste(1, "AAAA"));
        pasted.insert("2".to_owned(), image_paste(2, "BBBB"));
        pasted.insert("3".to_owned(), image_paste(3, ""));
        pasted.insert("4".to_owned(), text_paste(4, "text"));
        let submission = dispatch("look [Image #1] and [Pasted text #4]", &pasted, false);
        assert_eq!(submission.images, 1, "only #1 is referenced and valid");
        assert_eq!(submission.pasted_texts, 1);
    }

    /// While busy, every non-empty submit takes the queue arm
    /// (`handlePromptSubmit.ts:314-351`), including slash-looking text: the
    /// TUI's busy path has no immediate-command arm, so queueing is the
    /// behaviour it always had.
    #[test]
    fn submit_while_busy_routes_to_the_queue_handler() {
        let pasted = empty();
        let normal = dispatch("keep this for later", &pasted, true);
        assert_eq!(normal.handler, SubmitHandler::Queue);
        assert_eq!(normal.text, "keep this for later");

        let slash = dispatch("/model opus", &pasted, true);
        assert_eq!(slash.handler, SubmitHandler::Queue);
        assert_eq!(
            slash.slash,
            Some(SlashInvocation {
                name: "model".to_owned(),
                args: "opus".to_owned(),
            }),
            "the payload stays classified even though the queue owns it"
        );
    }

    /// The three silent arms never reach a handler. Blank/bare-slash keep the
    /// live list; a trailing continuation stays in the editor.
    #[test]
    fn submit_rejections_are_named_and_dispatch_nothing() {
        let pasted = empty();
        for input in ["", "   ", "\n\t "] {
            assert_eq!(
                handle_prompt_submit(PromptSubmit {
                    input,
                    pasted_contents: &pasted,
                    busy: false,
                }),
                SubmitDecision::Empty
            );
        }
        assert_eq!(
            handle_prompt_submit(PromptSubmit {
                input: "  /  ",
                pasted_contents: &pasted,
                busy: false,
            }),
            SubmitDecision::CommandList
        );
        assert_eq!(
            handle_prompt_submit(PromptSubmit {
                input: "half a line\\",
                pasted_contents: &pasted,
                busy: false,
            }),
            SubmitDecision::Continue
        );
        assert_eq!(
            handle_prompt_submit(PromptSubmit {
                input: "escaped slash \\\\",
                pasted_contents: &pasted,
                busy: false,
            })
            .clone(),
            SubmitDecision::Dispatch(PromptSubmission {
                text: "escaped slash \\\\".to_owned(),
                pre_expansion: "escaped slash \\\\".to_owned(),
                handler: SubmitHandler::Prompt,
                slash: None,
                mentions: Vec::new(),
                pasted_texts: 0,
                pasted_text_bytes: 0,
                images: 0,
            })
        );
    }

    /// The live seam: `InteractiveState::submit` reports `Submit` for a normal
    /// prompt and keeps the old clearing contract.
    #[test]
    fn submit_path_dispatches_a_normal_prompt_through_the_contract() {
        let now = Instant::now();
        let mut state = fixture_state();
        state.input.set_text("run now");
        assert_eq!(
            state.apply(InputEvent::Submit, now),
            InteractiveOutcome::Submit("run now".into())
        );
        assert!(state.input.text().is_empty());
        assert!(state.queue.is_empty());
    }

    /// The live seam for pasted text: expansion happens before the host sees
    /// the text, while the input and the paste store are cleared.
    #[test]
    fn submit_path_expands_a_paste_before_dispatch() {
        let now = Instant::now();
        let mut state = fixture_state();
        state.input.set_text("[Pasted text #1]");
        state
            .pasted_contents
            .insert("1".to_owned(), text_paste(1, "one\ntwo"));
        assert_eq!(
            state.apply(InputEvent::Submit, now),
            InteractiveOutcome::Submit("one\ntwo".into())
        );
        assert!(state.pasted_contents.is_empty());
        assert!(state.input.text().is_empty());
    }

    /// The live seam for the slash arm: the text is reported to the host
    /// unchanged, and `run_tui` is the dispatcher (it resolves every `Submit`
    /// through `slash::dispatch`).
    #[test]
    fn submit_path_reports_slash_text_to_the_slash_dispatcher() {
        let now = Instant::now();
        let mut state = fixture_state();
        state.input.set_text("/model opus");
        assert_eq!(
            state.apply(InputEvent::Submit, now),
            InteractiveOutcome::Submit("/model opus".into())
        );
        assert!(state.queue.is_empty());
    }

    /// The queued arm: busy + submit enqueues exactly one `prompt`/`next`
    /// command (the pre-existing `command_queue_submit_tests` contract, now
    /// reached through `handle_prompt_submit`) and reports `Queued`.
    #[test]
    fn submit_busy_turn_lands_in_the_queue_once() {
        let now = Instant::now();
        let mut state = fixture_state();
        state.busy = true;
        state.input.set_text("  queue me  ");
        assert_eq!(
            state.apply(InputEvent::Submit, now),
            InteractiveOutcome::Queued("queue me".into())
        );
        assert_eq!(state.queue.len(), 1);
        assert_eq!(
            state.queue.snapshot()[0].value.extract_text(),
            "queue me",
            "the queued value is the expanded, trimmed submission"
        );
        assert!(state.input.text().is_empty());
    }

    /// Rejected submits are aborted before the enqueue: the queue is byte-for-
    /// byte unchanged, which is the failure-side invariant of the busy arm.
    #[test]
    fn submit_rejection_leaves_the_queue_untouched() {
        let now = Instant::now();
        let mut state = fixture_state();
        state.busy = true;
        state.queue.enqueue_user_prompt("already queued");
        let before = state.queue.snapshot();

        state.input.set_text("   ");
        assert_eq!(
            state.apply(InputEvent::Submit, now),
            InteractiveOutcome::Ignore
        );
        assert_eq!(state.queue.snapshot(), before);

        state.input.set_text("/");
        assert_eq!(
            state.apply(InputEvent::Submit, now),
            InteractiveOutcome::Ignore
        );
        assert_eq!(state.queue.snapshot(), before);

        state.input.set_text("continue\\");
        assert_eq!(
            state.apply(InputEvent::Submit, now),
            InteractiveOutcome::Redraw
        );
        assert_eq!(state.queue.snapshot(), before);
        assert_eq!(state.input.text(), "continue\n", "the editor owns the line");
    }

    /// The queue handler's own failure path: a blank value is refused and the
    /// queue stays empty (`enqueue_user_prompt` returns `None` only here).
    #[test]
    fn queue_handler_refuses_blank_commits_without_mutating_state() {
        let queue = crate::command_queue::TurnQueue::new();
        assert_eq!(queue.enqueue_user_prompt("  \n\t "), None);
        assert!(queue.is_empty());
    }
}
