//! Facet *extraction* half of `/insights`, ported from
//! `src/commands/insights.ts:430-456`, `:831-868`, `:1001-1055`, `:3184-3198`.
//!
//! Legacy makes one analysis-model call per substantive session with no cached
//! facets: it formats the transcript (`formatTranscriptForFacets`), prepends
//! [`FACET_EXTRACTION_PROMPT`] and appends a JSON schema, then greps the first
//! `{` through the last `}` out of the reply and validates it. Any failure —
//! transport, unparseable text, a reply that misses
//! [`super::is_valid_session_facets`] — yields `null` for that session and is
//! never fatal (`insights.ts:1044-1053`).
//!
//! This module keeps the provider out: [`extract_facets`] takes the model call
//! as a `&mut dyn FnMut(&str) -> Result<String>` seam, so a caller wires
//! `queryWithModel` around it and the tests use a closure. Nothing here reads
//! or writes `<usage-data>/facets`; [`super::read_cached_facets`] still owns
//! the cache side.
//!
//! Known divergences from legacy:
//! - Legacy accepts any non-null `typeof object` for the three count maps, so
//!   an array passes `isValidSessionFacets`; [`parse_facets`] reuses the same
//!   validator, but its count collector keeps only integer entries, so a
//!   non-numeric count is dropped rather than turned into `NaN` downstream.
//! - Legacy slices transcripts by UTF-16 code units (`String.prototype.slice`);
//!   [`format_transcript`] truncates by `char`, so an astral character counts
//!   once instead of twice. The caps (500 user / 300 assistant) match.
//! - Legacy summarizes transcripts above 30k chars with extra model calls
//!   (`insights.ts:870-939`); this port sends [`FacetRequest::transcript`]
//!   as given and leaves chunked summarization to the caller.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::session_jsonl::{EntryKind, LegacyTranscript, TranscriptBlock};

/// Legacy `FACET_EXTRACTION_PROMPT` (`insights.ts:430-456`), including its
/// trailing `SESSION:\n` so the transcript follows on the next line.
pub const FACET_EXTRACTION_PROMPT: &str =
    "Analyze this Claude Code session and extract structured facets.

CRITICAL GUIDELINES:

1. **goal_categories**: Count ONLY what the USER explicitly asked for.
   - DO NOT count Claude's autonomous codebase exploration
   - DO NOT count work Claude decided to do on its own
   - ONLY count when user says \"can you...\", \"please...\", \"I need...\", \"let's...\"

2. **user_satisfaction_counts**: Base ONLY on explicit user signals.
   - \"Yay!\", \"great!\", \"perfect!\" → happy
   - \"thanks\", \"looks good\", \"that works\" → satisfied
   - \"ok, now let's...\" (continuing without complaint) → likely_satisfied
   - \"that's not right\", \"try again\" → dissatisfied
   - \"this is broken\", \"I give up\" → frustrated

3. **friction_counts**: Be specific about what went wrong.
   - misunderstood_request: Claude interpreted incorrectly
   - wrong_approach: Right goal, wrong solution method
   - buggy_code: Code didn't work correctly
   - user_rejected_action: User said no/stop to a tool call
   - excessive_changes: Over-engineered or changed too much

4. If very short or just warmup, use warmup_minimal for goal_category

SESSION:
";

/// The schema legacy appends after the transcript (`insights.ts:1012-1024`).
const FACET_RESPONSE_SCHEMA: &str = r#"RESPOND WITH ONLY A VALID JSON OBJECT matching this schema:
{
  "underlying_goal": "What the user fundamentally wanted to achieve",
  "goal_categories": {"category_name": count, ...},
  "outcome": "fully_achieved|mostly_achieved|partially_achieved|not_achieved|unclear_from_transcript",
  "user_satisfaction_counts": {"level": count, ...},
  "claude_helpfulness": "unhelpful|slightly_helpful|moderately_helpful|very_helpful|essential",
  "session_type": "single_task|multi_task|iterative_refinement|exploration|quick_question",
  "friction_counts": {"friction_type": count, ...},
  "friction_detail": "One sentence describing friction or empty",
  "primary_success": "none|fast_accurate_search|correct_code_edits|good_explanations|proactive_help|multi_file_changes|good_debugging",
  "brief_summary": "One sentence: what user wanted and whether they got it"
}"#;

/// Legacy caps one formatted user message at 500 chars and one assistant
/// message at 300 (`insights.ts:845-858`).
const MAX_USER_CHARS: usize = 500;
const MAX_ASSISTANT_CHARS: usize = 300;

/// What one extraction call needs: the session id (written back into
/// [`FacetResult`] like legacy's `{ ...parsed, session_id }`) and the formatted
/// transcript.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FacetRequest {
    pub session_id: String,
    /// `formatTranscriptForFacets` output: the `Session:`/`Date:`/`Project:`/
    /// `Duration:` header plus `[User]`/`[Assistant]`/`[Tool: name]` lines.
    pub transcript: String,
}

impl FacetRequest {
    pub fn new(session_id: impl Into<String>, transcript: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            transcript: transcript.into(),
        }
    }

    /// [`format_transcript`] with the header fields taken from a session meta.
    pub fn from_transcript(
        session_id: &str,
        start_time: &str,
        project_path: &str,
        duration_minutes: i64,
        transcript: &LegacyTranscript,
    ) -> Self {
        Self::new(
            session_id,
            format_transcript(
                session_id,
                start_time,
                project_path,
                duration_minutes,
                transcript,
            ),
        )
    }

    /// Legacy's `FACET_EXTRACTION_PROMPT + transcript + schema` prompt
    /// (`insights.ts:1010-1024`).
    pub fn prompt(&self) -> String {
        format!(
            "{FACET_EXTRACTION_PROMPT}{}\n\n{FACET_RESPONSE_SCHEMA}",
            self.transcript
        )
    }
}

/// Legacy `SessionFacets` (`insights.ts:260-273`). Field order matches the
/// object legacy writes to `<usage-data>/facets/<session_id>.json`, so a
/// serialized [`FacetResult`] stays readable by [`super::read_cached_facets`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FacetResult {
    pub session_id: String,
    pub underlying_goal: String,
    #[serde(default)]
    pub goal_categories: BTreeMap<String, u64>,
    pub outcome: String,
    #[serde(default)]
    pub user_satisfaction_counts: BTreeMap<String, u64>,
    #[serde(default)]
    pub claude_helpfulness: String,
    #[serde(default)]
    pub session_type: String,
    #[serde(default)]
    pub friction_counts: BTreeMap<String, u64>,
    #[serde(default)]
    pub friction_detail: String,
    #[serde(default)]
    pub primary_success: String,
    pub brief_summary: String,
    /// Optional in legacy (`insights.ts:272`); absent and `[]` stay distinct.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_instructions_to_claude: Option<Vec<String>>,
}

/// Extract facets for every request, in legacy's 50-wide fan-out
/// (`insights.ts:2952-2970`), returning one answer per request in input order.
///
/// Each element is `None` when the seam returned an error or the reply failed
/// [`parse_facets`]; one bad session never affects the others, matching
/// legacy's per-session `catch` (`insights.ts:1051-1054`).
pub fn extract_facets(
    call: super::ModelCall<'_>,
    sessions: &[FacetRequest],
) -> Vec<Option<FacetResult>> {
    super::parallel_map(sessions, super::FACET_CONCURRENCY, |session| {
        extract_one(call, session)
    })
}

/// One session's extraction. The prompt is built even when the transcript is
/// empty: legacy would still ask the model, and the reply is judged on its own.
pub fn extract_one(call: super::ModelCall<'_>, session: &FacetRequest) -> Option<FacetResult> {
    let response = call(&session.prompt()).ok()?;
    parse_facets(&session.session_id, &response)
}

/// Parse a model reply the way `extractFacetsFromAPI` does
/// (`insights.ts:1041-1050`): take the greedy `{...}` slice, parse it, require
/// [`super::is_valid_session_facets`], then stamp the real session id.
pub fn parse_facets(session_id: &str, response: &str) -> Option<FacetResult> {
    let snippet = json_object_slice(response)?;
    let value = serde_json::from_str::<serde_json::Value>(snippet).ok()?;
    if !super::is_valid_session_facets(&value) {
        return None;
    }
    Some(FacetResult {
        session_id: session_id.to_owned(),
        underlying_goal: string_field(&value, "underlying_goal"),
        goal_categories: count_map(value.get("goal_categories")),
        outcome: string_field(&value, "outcome"),
        user_satisfaction_counts: count_map(value.get("user_satisfaction_counts")),
        claude_helpfulness: string_field(&value, "claude_helpfulness"),
        session_type: string_field(&value, "session_type"),
        friction_counts: count_map(value.get("friction_counts")),
        friction_detail: string_field(&value, "friction_detail"),
        primary_success: string_field(&value, "primary_success"),
        brief_summary: string_field(&value, "brief_summary"),
        user_instructions_to_claude: value
            .get("user_instructions_to_claude")
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            }),
    })
}

/// `text.match(/\{[\s\S]*\}/)` (`insights.ts:1044`): the first `{` through the
/// last `}`, so prose or a markdown fence around the object is tolerated.
fn json_object_slice(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    (start < end).then(|| &text[start..=end])
}

fn string_field(value: &serde_json::Value, key: &str) -> String {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Legacy's `safeEntries` rollup later does `count > 0` on each entry; keep only
/// integer counts so a stray string or float cannot poison the aggregate.
fn count_map(value: Option<&serde_json::Value>) -> BTreeMap<String, u64> {
    value
        .and_then(serde_json::Value::as_object)
        .map(|object| {
            object
                .iter()
                .filter_map(|(name, count)| Some((name.clone(), count.as_u64()?)))
                .collect()
        })
        .unwrap_or_default()
}

/// `formatTranscriptForFacets` (`insights.ts:831-868`).
pub fn format_transcript(
    session_id: &str,
    start_time: &str,
    project_path: &str,
    duration_minutes: i64,
    transcript: &LegacyTranscript,
) -> String {
    let mut lines = vec![
        format!("Session: {}", short_session_id(session_id)),
        format!("Date: {start_time}"),
        format!("Project: {project_path}"),
        format!("Duration: {duration_minutes} min"),
        String::new(),
    ];
    for entry in &transcript.entries {
        match entry.kind {
            EntryKind::User => {
                for block in &entry.blocks {
                    if let TranscriptBlock::Text { text } = block {
                        lines.push(format!("[User]: {}", truncate_chars(text, MAX_USER_CHARS)));
                    }
                }
            }
            EntryKind::Assistant => {
                for block in &entry.blocks {
                    match block {
                        TranscriptBlock::Text { text } => lines.push(format!(
                            "[Assistant]: {}",
                            truncate_chars(text, MAX_ASSISTANT_CHARS)
                        )),
                        TranscriptBlock::ToolUse { name, .. } => {
                            lines.push(format!("[Tool: {name}]"))
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    lines.join("\n")
}

fn short_session_id(session_id: &str) -> String {
    session_id.chars().take(8).collect()
}

fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const SESSION_ID: &str = "11111111-1111-4111-8111-111111111111";

    fn request() -> FacetRequest {
        FacetRequest::new(
            SESSION_ID,
            "Session: 11111111\nDate: 2026-11-01T10:00:00.000Z\nProject: C:/work/demo\n\
             Duration: 5 min\n\n[User]: fix the build\n[Assistant]: done",
        )
    }

    fn valid_response() -> &'static str {
        r#"Here is the JSON:
{
  "underlying_goal": "fix the failing build",
  "goal_categories": {"fix_bug": 2, "write_tests": 1},
  "outcome": "fully_achieved",
  "user_satisfaction_counts": {"satisfied": 2},
  "claude_helpfulness": "very_helpful",
  "session_type": "single_task",
  "friction_counts": {"buggy_code": 1},
  "friction_detail": "The first edit broke a test.",
  "primary_success": "good_debugging",
  "brief_summary": "You fixed the build and added a regression test.",
  "user_instructions_to_claude": ["always run tests"]
}
Wait for instruction."#
    }

    #[test]
    fn parses_a_valid_response_into_legacy_facets() {
        let facets = parse_facets(SESSION_ID, valid_response()).expect("valid facets");
        assert_eq!(facets.session_id, SESSION_ID);
        assert_eq!(facets.underlying_goal, "fix the failing build");
        assert_eq!(facets.goal_categories.get("fix_bug"), Some(&2));
        assert_eq!(facets.goal_categories.get("write_tests"), Some(&1));
        assert_eq!(facets.outcome, "fully_achieved");
        assert_eq!(facets.user_satisfaction_counts.get("satisfied"), Some(&2));
        assert_eq!(facets.claude_helpfulness, "very_helpful");
        assert_eq!(facets.session_type, "single_task");
        assert_eq!(facets.friction_counts.get("buggy_code"), Some(&1));
        assert_eq!(facets.friction_detail, "The first edit broke a test.");
        assert_eq!(facets.primary_success, "good_debugging");
        assert_eq!(
            facets.brief_summary,
            "You fixed the build and added a regression test."
        );
        assert_eq!(
            facets.user_instructions_to_claude.as_deref(),
            Some(["always run tests".to_owned()].as_slice())
        );

        // Round-trips through the cache shape `read_cached_facets` reads.
        let encoded = serde_json::to_value(&facets).unwrap();
        assert!(super::super::is_valid_session_facets(&encoded));
    }

    #[test]
    fn invalid_or_empty_responses_return_none_without_panicking() {
        assert!(parse_facets(SESSION_ID, "").is_none());
        assert!(parse_facets(SESSION_ID, "no json here").is_none());
        assert!(parse_facets(SESSION_ID, "{ not json }").is_none());
        assert!(parse_facets(SESSION_ID, "{}").is_none());
        // `isValidSessionFacets` requires the three count objects.
        assert!(
            parse_facets(
                SESSION_ID,
                r#"{"underlying_goal":"g","outcome":"o","brief_summary":"b"}"#
            )
            .is_none()
        );

        let failing = |_prompt: &str| -> Result<String> { anyhow::bail!("transport down") };
        assert!(extract_one(&failing, &request()).is_none());

        let garbage = |_prompt: &str| Ok("sorry, I cannot help".to_owned());
        assert!(extract_one(&garbage, &request()).is_none());
    }

    #[test]
    fn prompt_carries_the_legacy_extraction_fields() {
        let prompts = std::sync::Mutex::new(Vec::new());
        let call = |prompt: &str| {
            prompts
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(prompt.to_owned());
            Ok(valid_response().to_owned())
        };
        let results = extract_facets(&call, &[request()]);
        assert_eq!(results.len(), 1);
        assert!(results[0].is_some());
        let prompts = prompts.into_inner().unwrap();
        assert_eq!(prompts.len(), 1);
        let prompt = &prompts[0];

        for needle in [
            "Analyze this Claude Code session and extract structured facets.",
            "CRITICAL GUIDELINES:",
            "**goal_categories**",
            "**user_satisfaction_counts**",
            "**friction_counts**",
            "warmup_minimal",
            "misunderstood_request",
            "user_rejected_action",
            "SESSION:",
            "Session: 11111111",
            "[User]: fix the build",
            "RESPOND WITH ONLY A VALID JSON OBJECT matching this schema:",
            "\"underlying_goal\"",
            "\"outcome\"",
            "\"fully_achieved|mostly_achieved|partially_achieved|not_achieved|unclear_from_transcript\"",
            "\"claude_helpfulness\"",
            "\"session_type\"",
            "\"friction_detail\"",
            "\"primary_success\"",
            "\"brief_summary\"",
        ] {
            assert!(prompt.contains(needle), "prompt is missing {needle:?}");
        }
        // The prompt is the constant plus transcript plus schema, in that
        // order (`insights.ts:1010-1024`).
        let body = prompt.find("Session: 11111111").expect("transcript header");
        let schema = prompt
            .find("RESPOND WITH ONLY A VALID JSON OBJECT")
            .expect("schema");
        assert!(body < schema);
    }

    #[test]
    fn extracts_each_session_independently() {
        let requests = [
            request(),
            FacetRequest::new("22222222-2222-4222-8222-222222222222", "Session: 22222222"),
        ];
        let call = |prompt: &str| {
            if prompt.contains("Session: 22222222") {
                Ok("not json".to_owned())
            } else {
                Ok(valid_response().to_owned())
            }
        };
        let results = extract_facets(&call, &requests);
        assert_eq!(results.len(), 2);
        assert_eq!(
            results[0].as_ref().map(|f| f.session_id.as_str()),
            Some(SESSION_ID)
        );
        assert!(results[1].is_none());
    }

    #[test]
    fn formats_the_transcript_like_legacy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let long_user = "u".repeat(520);
        let long_assistant = "a".repeat(320);
        std::fs::write(
            &path,
            [
                format!(
                    r#"{{"type":"user","uuid":"u1","message":{{"content":"{long_user}"}}}}"#
                ),
                r#"{"type":"assistant","uuid":"a1","message":{"content":[{"type":"text","text":"PLACEHOLDER"},{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}"#
                    .replace("PLACEHOLDER", &long_assistant),
            ]
            .join("\n"),
        )
        .unwrap();
        let transcript = crate::session_jsonl::read_transcript(&path).unwrap();

        let formatted = format_transcript(
            SESSION_ID,
            "2026-11-01T10:00:00.000Z",
            "C:/work/demo",
            5,
            &transcript,
        );
        let lines = formatted.lines().collect::<Vec<_>>();
        assert_eq!(lines[0], "Session: 11111111");
        assert_eq!(lines[1], "Date: 2026-11-01T10:00:00.000Z");
        assert_eq!(lines[2], "Project: C:/work/demo");
        assert_eq!(lines[3], "Duration: 5 min");
        assert_eq!(lines[4], "");
        assert_eq!(lines[5], format!("[User]: {}", "u".repeat(500)));
        assert_eq!(lines[6], format!("[Assistant]: {}", "a".repeat(300)));
        assert_eq!(lines[7], "[Tool: Bash]");
        assert_eq!(lines.len(), 8);
    }

    /// The three required strings plus the three required count maps, without
    /// `user_instructions_to_claude`, so each test can add what it exercises.
    const MINIMAL_FACET_FIELDS: &str = "\"underlying_goal\":\"g\",\"outcome\":\"o\",\
         \"brief_summary\":\"b\",\"goal_categories\":{},\
         \"user_satisfaction_counts\":{},\"friction_counts\":{}";

    fn minimal_response() -> String {
        format!("{{{MINIMAL_FACET_FIELDS}}}")
    }

    fn transcript_of(lines: &[String]) -> LegacyTranscript {
        let contents = lines
            .iter()
            .map(|line| format!("{line}\n"))
            .collect::<String>();
        crate::session_jsonl::parse_transcript(std::path::Path::new("session.jsonl"), &contents)
    }

    fn next_uuid(prefix: &str) -> String {
        // A transcript file must not repeat a uuid; the parser treats a
        // duplicate as one branch and drops the later line.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        format!(
            "{prefix}{}",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        )
    }

    fn user_entry(text: &str) -> String {
        serde_json::json!({"type": "user", "uuid": next_uuid("u"), "message": {"content": text}})
            .to_string()
    }

    fn assistant_entry(blocks: serde_json::Value) -> String {
        // `role` is part of legacy's assistant record; the transcript parser
        // reads it to classify a block-bearing message.
        serde_json::json!({"type": "assistant", "uuid": next_uuid("a"), "message": {"role": "assistant", "content": blocks}})
            .to_string()
    }

    #[test]
    fn parse_facets_accepts_markdown_fenced_and_prose_wrapped_json() {
        let fenced = format!("```json\n{}\n```", minimal_response());
        let facets = parse_facets(SESSION_ID, &fenced).expect("fenced object");
        assert_eq!(facets.session_id, SESSION_ID);
        assert_eq!(facets.outcome, "o");

        // Prose on both sides is tolerated as long as the only braces are the
        // object's own: `json_object_slice` takes the first `{` through the
        // last `}`.
        let prose = format!(
            "Sure, here is my analysis.\n\n{}\n\nLet me know if you need more.",
            minimal_response()
        );
        assert!(parse_facets(SESSION_ID, &prose).is_some());

        // A `{` in trailing prose widens the slice past the object, so the
        // greedy slice no longer parses (legacy's greedy regex behaves the
        // same way).
        let trailing_brace = format!("{}\n(see {{notes}} above)", minimal_response());
        assert!(parse_facets(SESSION_ID, &trailing_brace).is_none());
    }

    #[test]
    fn parse_facets_rejects_objects_missing_required_fields() {
        // `{}` and prose-only replies carry no facet fields at all.
        assert!(parse_facets(SESSION_ID, "{}").is_none());
        assert!(parse_facets(SESSION_ID, "```json\n{}\n```").is_none());

        // Every required field is load-bearing: drop one and validation fails.
        let complete: serde_json::Value = serde_json::from_str(&minimal_response()).unwrap();
        for missing in [
            "underlying_goal",
            "outcome",
            "brief_summary",
            "goal_categories",
            "user_satisfaction_counts",
            "friction_counts",
        ] {
            let mut stripped = complete.clone();
            stripped.as_object_mut().unwrap().remove(missing);
            assert!(
                parse_facets(SESSION_ID, &stripped.to_string()).is_none(),
                "missing {missing} should fail validation"
            );
            assert!(
                !super::super::is_valid_session_facets(&stripped),
                "validator accepted a record without {missing}"
            );
        }

        // Present but the wrong type: the required strings must be strings and
        // the required count maps must be objects.
        for (key, wrong) in [
            ("underlying_goal", serde_json::json!(1)),
            ("outcome", serde_json::json!(null)),
            ("brief_summary", serde_json::json!(["b"])),
            ("goal_categories", serde_json::json!("none")),
        ] {
            let mut wrong_typed = complete.clone();
            wrong_typed[key] = wrong;
            assert!(
                parse_facets(SESSION_ID, &wrong_typed.to_string()).is_none(),
                "wrong-typed {key} should fail validation"
            );
        }
    }

    #[test]
    fn parse_facets_slices_greedily_from_first_brace_to_last() {
        // An array holding exactly one object: the braces are the object's, so
        // the reply is accepted and the object is what gets validated.
        let one_object_array = format!("[{}]", minimal_response());
        let facets = parse_facets(SESSION_ID, &one_object_array).expect("single object in array");
        assert_eq!(facets.outcome, "o");

        // Two objects widen the slice to `{...},{...}`, which is not JSON.
        let two_object_array = format!("[{},{}]", minimal_response(), minimal_response());
        assert!(parse_facets(SESSION_ID, &two_object_array).is_none());

        // An array with no object braces at all has nothing to slice.
        assert!(parse_facets(SESSION_ID, "[]").is_none());
    }

    #[test]
    fn parse_facets_drops_non_integer_count_values() {
        let response = format!(
            r#"{{"underlying_goal":"g","outcome":"o","brief_summary":"b",
                "goal_categories":{{"kept":2,"float":2.5,"whole_float":2.0,"text":"3","negative":-1,"null":null}},
                "user_satisfaction_counts":{{"satisfied":1}},
                "friction_counts":{{"buggy_code":1}}}}"#
        );
        let facets = parse_facets(SESSION_ID, &response).expect("count maps are objects");
        // Only the nonnegative integer survives; the rest are dropped rather
        // than folded in as `NaN`/negative values.
        assert_eq!(facets.goal_categories.len(), 1);
        assert_eq!(facets.goal_categories.get("kept"), Some(&2));
        assert_eq!(facets.user_satisfaction_counts.get("satisfied"), Some(&1));
        assert_eq!(facets.friction_counts.get("buggy_code"), Some(&1));

        // A count map that is an array fails the validator outright. Note this
        // differs from legacy, where `typeof [] === 'object'` lets it through.
        let array_counts = format!(
            r#"{{"underlying_goal":"g","outcome":"o","brief_summary":"b",
                "goal_categories":[1],"user_satisfaction_counts":{{}},"friction_counts":{{}}}}"#
        );
        assert!(parse_facets(SESSION_ID, &array_counts).is_none());
    }

    #[test]
    fn parse_facets_keeps_user_instructions_absent_vs_empty() {
        let absent = parse_facets(SESSION_ID, &minimal_response()).expect("absent instructions");
        assert_eq!(absent.user_instructions_to_claude, None);

        let empty = format!("{{{MINIMAL_FACET_FIELDS},\"user_instructions_to_claude\":[]}}");
        let empty = parse_facets(SESSION_ID, &empty).expect("empty instructions");
        assert_eq!(empty.user_instructions_to_claude, Some(Vec::new()));

        let filled = format!(
            "{{{MINIMAL_FACET_FIELDS},\"user_instructions_to_claude\":[\"run tests\",7,null,\"use rustfmt\"]}}"
        );
        let filled = parse_facets(SESSION_ID, &filled).expect("filled instructions");
        assert_eq!(
            filled.user_instructions_to_claude.as_deref(),
            Some(["run tests".to_owned(), "use rustfmt".to_owned()].as_slice())
        );

        // A non-array value is ignored rather than failing the whole record.
        let scalar =
            format!("{{{MINIMAL_FACET_FIELDS},\"user_instructions_to_claude\":\"run tests\"}}");
        let scalar = parse_facets(SESSION_ID, &scalar).expect("scalar instructions");
        assert_eq!(scalar.user_instructions_to_claude, None);
    }

    #[test]
    fn prompt_places_transcript_before_the_response_schema() {
        let tail = "[Assistant]: last words of the session";
        let request = FacetRequest::new(SESSION_ID, format!("Session: 11111111\n{tail}"));
        let prompt = request.prompt();

        assert!(prompt.starts_with(FACET_EXTRACTION_PROMPT));
        assert_eq!(
            &prompt[FACET_EXTRACTION_PROMPT.len()..FACET_EXTRACTION_PROMPT.len() + 17],
            "Session: 11111111"
        );

        let transcript_at = prompt.find(tail).expect("transcript tail");
        let schema_at = prompt
            .find("RESPOND WITH ONLY A VALID JSON OBJECT")
            .expect("schema");
        assert!(transcript_at < schema_at);
        // Exactly the transcript, a blank line, then the schema.
        assert_eq!(&prompt[transcript_at..schema_at], format!("{tail}\n\n"));
        assert!(prompt.ends_with('}'));

        // An empty transcript still yields the full constant plus schema.
        let bare = FacetRequest::new(SESSION_ID, "").prompt();
        assert!(bare.starts_with(FACET_EXTRACTION_PROMPT));
        assert!(bare.contains("\n\nRESPOND WITH ONLY A VALID JSON OBJECT"));
    }

    #[test]
    fn format_transcript_truncates_at_the_legacy_caps() {
        let transcript = transcript_of(&[
            user_entry(&"u".repeat(500)),
            assistant_entry(serde_json::json!([{"type": "text", "text": "a".repeat(300)}])),
            user_entry(&"v".repeat(501)),
            assistant_entry(serde_json::json!([{"type": "text", "text": "b".repeat(301)}])),
        ]);
        let lines = format_transcript(SESSION_ID, "t0", "/p", 0, &transcript)
            .lines()
            .map(ToOwned::to_owned)
            .collect::<Vec<_>>();

        // At the cap the text is untouched; one char over loses exactly the tail.
        // Filter by prefix rather than by fixed offsets: the parser's entry
        // list may legitimately drop an assistant line that carries only a
        // blank/duplicate block, and the cap assertion must not depend on it.
        let users = lines
            .iter()
            .filter(|line| line.starts_with("[User]: "))
            .cloned()
            .collect::<Vec<_>>();
        let assistants = lines
            .iter()
            .filter(|line| line.starts_with("[Assistant]: "))
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(users[0], format!("[User]: {}", "u".repeat(500)));
        assert_eq!(users[1], format!("[User]: {}", "v".repeat(500)));
        assert_eq!(assistants[0], format!("[Assistant]: {}", "a".repeat(300)));
        assert_eq!(assistants[1], format!("[Assistant]: {}", "b".repeat(300)));
    }

    #[test]
    fn format_transcript_emits_only_tool_names() {
        let transcript = transcript_of(&[assistant_entry(serde_json::json!([
            {"type": "thinking", "thinking": "secret reasoning"},
            {"type": "text", "text": "running it"},
            {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "rm -rf /tmp/secret"}},
            {"type": "tool_use", "id": "t2", "name": "Read", "input": {"file_path": "/tmp/secret"}},
            {"type": "tool_result", "tool_use_id": "t1", "is_error": false, "content": "tool output"}
        ]))]);
        let formatted = format_transcript(SESSION_ID, "t0", "/p", 1, &transcript);

        assert!(formatted.contains("[Tool: Bash]"));
        assert!(formatted.contains("[Tool: Read]"));
        // No input payload, no id, no thinking, no tool result.
        assert!(!formatted.contains("rm -rf"));
        assert!(!formatted.contains("/tmp/secret"));
        assert!(!formatted.contains("t1]"));
        assert!(!formatted.contains("secret reasoning"));
        assert!(!formatted.contains("tool output"));
        let tool_lines = formatted
            .lines()
            .filter(|line| line.starts_with("[Tool:"))
            .collect::<Vec<_>>();
        assert_eq!(tool_lines, ["[Tool: Bash]", "[Tool: Read]"]);
    }

    #[test]
    fn format_transcript_truncates_multibyte_text_without_panicking() {
        // 600 astral chars: a byte-based cut at 500 would land mid-character.
        let emoji = "😀".repeat(600);
        // 600 two-byte chars after a one-byte prefix, so the 500-char cap is
        // not a 500-byte boundary either.
        let accented = format!("a{}", "é".repeat(600));
        let transcript = transcript_of(&[
            user_entry(&emoji),
            assistant_entry(serde_json::json!([{"type": "text", "text": accented}])),
        ]);
        let lines = format_transcript(SESSION_ID, "t0", "/p", 0, &transcript)
            .lines()
            .map(ToOwned::to_owned)
            .collect::<Vec<_>>();

        // Truncation counts chars, so 500 astral chars survive (legacy's
        // UTF-16 slice would keep 250 of them and split the last pair).
        assert_eq!(lines[5], format!("[User]: {}", "😀".repeat(500)));
        assert_eq!(lines[5].trim_start_matches("[User]: ").chars().count(), 500);
        assert_eq!(lines[6], format!("[Assistant]: a{}", "é".repeat(299)));

        // Raw invalid UTF-8 in the file is decoded lossily, then truncated by
        // chars; neither step may panic.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut bytes = br#"{"type":"user","uuid":"u1","message":{"content":""#.to_vec();
        bytes.extend_from_slice(&[0xFF, 0xFE]);
        bytes.extend_from_slice(br#""}}"#);
        std::fs::write(&path, &bytes).unwrap();
        let transcript = crate::session_jsonl::read_transcript(&path).unwrap();
        let formatted = format_transcript(SESSION_ID, "t0", "/p", 0, &transcript);
        assert!(formatted.contains('\u{FFFD}'));
        assert!(formatted.contains("[User]: "));
    }

    #[test]
    fn extract_facets_isolates_each_session_failure() {
        let requests = [
            FacetRequest::new("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", "Session: aaaaaaaa"),
            FacetRequest::new("bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb", "Session: bbbbbbbb"),
            FacetRequest::new("cccccccc-cccc-4ccc-8ccc-cccccccccccc", "Session: cccccccc"),
            FacetRequest::new("dddddddd-dddd-4ddd-8ddd-dddddddddddd", "Session: dddddddd"),
        ];
        let seen = std::sync::Mutex::new(Vec::new());
        let call = |prompt: &str| {
            seen.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(prompt.to_owned());
            if prompt.contains("Session: aaaaaaaa") {
                anyhow::bail!("transport down")
            } else if prompt.contains("Session: bbbbbbbb") {
                Ok("I could not analyze that.".to_owned())
            } else if prompt.contains("Session: cccccccc") {
                Ok(format!("```json\n{}\n```", minimal_response()))
            } else {
                anyhow::bail!("rate limited")
            }
        };

        let results = extract_facets(&call, &requests);
        assert_eq!(results.len(), 4);
        // Errors and unparseable replies are per-session `None`, never fatal.
        assert!(results[0].is_none());
        assert!(results[1].is_none());
        assert_eq!(
            results[2].as_ref().map(|facets| facets.session_id.as_str()),
            Some("cccccccc-cccc-4ccc-8ccc-cccccccccccc")
        );
        assert!(results[3].is_none());
        // Every session was still attempted. Which worker reached which session
        // first is up to the scheduler, so this is a set, not an order.
        let seen = seen.into_inner().unwrap();
        assert_eq!(seen.len(), 4);
        for expected in [
            "Session: aaaaaaaa",
            "Session: bbbbbbbb",
            "Session: cccccccc",
            "Session: dddddddd",
        ] {
            assert!(
                seen.iter()
                    .filter(|prompt| prompt.contains(expected))
                    .count()
                    == 1,
                "prompt lost {expected}: {seen:?}"
            );
        }

        // No sessions means no calls.
        let calls = AtomicUsize::new(0);
        let counting = |_prompt: &str| {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(minimal_response())
        };
        assert!(extract_facets(&counting, &[]).is_empty());
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }
}
