use super::{
    TranscriptEntry, TranscriptKind, display_multiline_text, saved_transcript::saved_user_entry,
};
use crate::session_jsonl::{self, EntryKind};

#[derive(Default)]
pub(super) struct PreviewBody {
    pub(super) lines: Vec<String>,
    pub(super) messages: usize,
}

impl PreviewBody {
    pub(super) fn push(&mut self, entry: &TranscriptEntry) {
        match entry.kind {
            TranscriptKind::User | TranscriptKind::Assistant => {
                self.push_text(entry.kind, &entry.text)
            }
            TranscriptKind::ToolResult if entry.id.is_none() => {
                self.push_text(entry.kind, &entry.text)
            }
            _ => {}
        }
    }

    pub(super) fn push_live(&mut self, entry: &TranscriptEntry) {
        if entry.kind == TranscriptKind::User {
            self.push_body("user", &entry.text);
        } else {
            self.push(entry);
        }
    }

    fn push_text(&mut self, kind: TranscriptKind, raw: &str) {
        let text = display_multiline_text(raw);
        if text.trim().is_empty() {
            return;
        }
        self.messages += 1;
        if kind == TranscriptKind::ToolResult {
            for (i, line) in text.trim_end_matches('\n').split('\n').enumerate() {
                let marker = if i == 0 { kind.marker() } else { "     " };
                self.lines.push(format!("{marker}{line}"));
            }
        } else {
            self.lines.push(format!(
                "{}{}",
                kind.marker(),
                text.trim().replace('\n', " ")
            ));
        }
    }

    pub(super) fn push_body(&mut self, role: &str, body: &str) {
        match role {
            "assistant" => self.push_text(TranscriptKind::Assistant, body),
            "user" => {
                if let Some(entry) = saved_user_entry(body) {
                    self.push(&entry);
                }
            }
            _ => {}
        }
    }

    pub(super) fn push_legacy(&mut self, entry: &session_jsonl::TranscriptEntry) {
        if entry.is_meta || entry.is_compact_summary {
            return;
        }
        match entry.kind {
            EntryKind::Assistant => {
                self.push_text(TranscriptKind::Assistant, &entry.text_content())
            }
            EntryKind::User if !entry.has_tool_result() => {
                self.push_body("user", &legacy_prompt_text(entry));
            }
            _ => {}
        }
    }
}

fn legacy_prompt_text(entry: &session_jsonl::TranscriptEntry) -> String {
    let parts = entry
        .blocks
        .iter()
        .filter_map(session_jsonl::TranscriptBlock::as_text)
        .collect();
    session_jsonl::visible_prompt_blocks(parts).concat()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::path::Path;

    #[test]
    fn inner_example_cannot_close_its_outer_wrapper_or_hide_literal_prose() {
        let mut preview = PreviewBody::default();
        preview.push_legacy(&user(&[
            "<ide_selection>outer <ide_selection>example</ide_selection>",
            "private tail</ide_selection>\n正文",
        ]));
        preview.push_legacy(&user(&[
            "<ide_selection>unclosed",
            "Docs: <ide_sel",
            "ection>literal</ide_selection>.",
        ]));
        assert_eq!(
            preview.lines,
            ["❯ 正文", "❯ Docs: <ide_selection>literal</ide_selection>."]
        );
    }

    fn entry(role: &str, content: Value) -> session_jsonl::TranscriptEntry {
        let line = json!({"type":role, "message":{"role":role, "content":content}}).to_string();
        session_jsonl::parse_transcript(Path::new("preview.jsonl"), &line)
            .entries
            .remove(0)
    }

    fn user(parts: &[&str]) -> session_jsonl::TranscriptEntry {
        entry(
            "user",
            json!(
                parts
                    .iter()
                    .map(|text| json!({"type":"text", "text":text}))
                    .collect::<Vec<_>>()
            ),
        )
    }

    #[test]
    fn matching_wraps_can_cross_block_and_delimiter_boundaries() {
        for (open, close) in session_jsonl::PROMPT_WRAPPERS {
            for i in 1..=open.len() {
                for j in 0..=close.len() {
                    let message = user(&[
                        "prefix: ",
                        &open[..i],
                        &format!("{}private", &open[i..]),
                        " continuation ",
                        &close[..j],
                        &format!("{}\n  public <entry>literal</entry>", &close[j..]),
                        " end",
                    ]);
                    let mut preview = PreviewBody::default();
                    preview.push_legacy(&message);
                    assert_eq!(
                        preview.lines,
                        ["❯ prefix:   public <entry>literal</entry> end"],
                        "{open} split at {i}/{j}"
                    );
                    assert_eq!(preview.messages, 1);
                }
            }
        }
    }

    #[test]
    fn adjacent_text_and_nonprefix_markup_remain_literal() {
        let parts = [
            "One ",
            "<ide_selection>first</ide_selection><ide_opened_file>second",
            "</ide_opened_file>\nTwo  ",
            "words: <system-reminder>literal",
            " XML</system-reminder>",
            " + <ide_selection>documentation</ide_selection> <entry>keep</entry>",
        ];
        let mut preview = PreviewBody::default();
        preview.push_legacy(&user(&parts));
        assert_eq!(
            preview.lines,
            [
                "❯ One Two  words: <system-reminder>literal XML</system-reminder> + <ide_selection>documentation</ide_selection> <entry>keep</entry>"
            ]
        );
    }

    #[test]
    fn unterminated_prefix_does_not_consume_a_sibling_or_a_later_message() {
        let mut preview = PreviewBody::default();
        preview.push_legacy(&user(&[
            "<ide_selection>private",
            "Actual prompt. ",
            " <ide_selection>next context",
            "</ide_selection>Next prompt.",
        ]));
        preview.push_legacy(&user(&["<system-reminder>dangling"]));
        preview.push_legacy(&user(&["Show the literal </system-reminder> here."]));
        assert_eq!(
            preview.lines,
            [
                "❯ Actual prompt. Next prompt.",
                "❯ Show the literal </system-reminder> here."
            ]
        );
        assert_eq!(preview.messages, 2);
    }

    #[test]
    fn non_user_payloads_and_legacy_command_roles_are_unchanged() {
        let mut preview = PreviewBody::default();
        let mut meta = user(&["private metadata"]);
        meta.is_meta = true;
        preview.push_legacy(&meta);
        meta.is_meta = false;
        meta.is_compact_summary = true;
        preview.push_legacy(&meta);
        preview.push_legacy(&entry("user", json!([{"type":"tool_result","content":"private result"}, {"type":"text","text":"private sibling"}])));
        preview.push_legacy(&entry(
            "user",
            json!([{"type":"document","source":{"data":"private document"}}]),
        ));
        preview.push_legacy(&entry("user", json!([
            {"type":"text","text":"<local-command-caveat>private"}, {"type":"image","source":{"data":"private image"}},
            {"type":"text","text":"</local-command-caveat>\n<command-name>/cost</command-name>"}
        ])));
        preview.push_legacy(&user(&[
            "<local-command-stdout>Saved cost</local-command-stdout>",
        ]));
        preview.push_legacy(&entry(
            "assistant",
            json!("<ide_selection>literal answer</ide_selection>"),
        ));
        assert_eq!(
            preview.lines,
            [
                "❯ /cost",
                "  ⎿  Saved cost",
                "● <ide_selection>literal answer</ide_selection>"
            ]
        );
        assert_eq!(preview.messages, 3);
    }
}
