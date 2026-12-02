use super::{
    TranscriptEntry, TranscriptKind, display_multiline_text, saved_transcript::saved_user_entry,
};
use crate::session_jsonl::{self, EntryKind};

pub(super) const MAX_PREVIEW_MESSAGES: usize = 256;
pub(super) const MAX_PREVIEW_LINES: usize = 512;
pub(super) const MAX_PREVIEW_BYTES: usize = 512 * 1024;
pub(super) const MAX_PREVIEW_LINE_CHARS: usize = 4096;
pub(super) const PREVIEW_TRUNCATED_NOTE: &str =
    "  … preview truncated (showing the first messages)";
pub(super) const NATIVE_PREVIEW_MAX_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Default)]
pub(super) struct PreviewBody {
    pub(super) lines: Vec<String>,
    pub(super) messages: usize,
    pub(super) truncated: bool,
    bytes: usize,
}

impl PreviewBody {
    pub(super) fn push(&mut self, entry: &TranscriptEntry) {
        if self.truncated {
            return;
        }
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
        if self.truncated {
            return;
        }
        if entry.kind == TranscriptKind::User {
            self.push_body("user", &entry.text);
        } else {
            self.push(entry);
        }
    }

    fn push_text(&mut self, kind: TranscriptKind, raw: &str) {
        if self.truncated {
            return;
        }
        if self.messages >= MAX_PREVIEW_MESSAGES {
            self.truncated = true;
            return;
        }
        let text = sanitized_preview_text(raw);
        if text.trim().is_empty() {
            return;
        }
        let mut added = false;
        if kind == TranscriptKind::ToolResult {
            for (i, line) in text.trim_end_matches('\n').split('\n').enumerate() {
                let marker = if i == 0 { kind.marker() } else { "     " };
                added |= self.push_line(format!("{marker}{line}"));
                if self.truncated {
                    break;
                }
            }
        } else {
            added = self.push_line(format!(
                "{}{}",
                kind.marker(),
                text.trim().replace('\n', " ")
            ));
        }
        if added {
            self.messages += 1;
        }
    }

    pub(super) fn push_body(&mut self, role: &str, body: &str) {
        if self.truncated {
            return;
        }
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
        if self.truncated || entry.is_meta || entry.is_compact_summary {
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

    fn push_line(&mut self, mut line: String) -> bool {
        if line.chars().count() > MAX_PREVIEW_LINE_CHARS {
            line = truncate_chars(&line, MAX_PREVIEW_LINE_CHARS);
            self.truncated = true;
        }
        if self.lines.len() >= MAX_PREVIEW_LINES
            || self.bytes.saturating_add(line.len()) > MAX_PREVIEW_BYTES
        {
            self.truncated = true;
            return false;
        }
        self.bytes = self.bytes.saturating_add(line.len());
        self.lines.push(line);
        true
    }

    pub(super) fn mark_truncated(&mut self) {
        self.truncated = true;
    }
}

pub(super) fn legacy_preview(path: &std::path::Path) -> Option<PreviewBody> {
    let transcript =
        session_jsonl::read_transcript_preview(path, session_jsonl::TRANSCRIPT_PREVIEW_READ_BYTES)
            .ok()?;
    let mut preview = PreviewBody::default();
    for index in transcript.main_conversation_chain() {
        preview.push_legacy(&transcript.entries[index]);
        if preview.truncated {
            break;
        }
    }
    if transcript.stats.truncated {
        preview.mark_truncated();
    }
    Some(preview)
}

fn sanitized_preview_text(raw: &str) -> String {
    let cleaned = display_multiline_text(raw);
    let mut safe = String::with_capacity(cleaned.len());
    for ch in cleaned.chars() {
        if is_bidi_control(ch) {
            continue;
        }
        match ch {
            '\u{2028}' | '\u{2029}' => safe.push('\n'),
            '\n' | '\t' => safe.push(ch),
            ch if !ch.is_control() => safe.push(ch),
            _ => {}
        }
    }
    safe
}

fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{206f}'
    )
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut cut = text
        .char_indices()
        .nth(max_chars)
        .map_or(text.len(), |(at, _)| at);
    if cut == text.len() {
        return text.to_owned();
    }
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &text[..cut])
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

    #[test]
    fn preview_strips_bidi_overrides_and_terminal_controls() {
        let mut preview = PreviewBody::default();
        let line =
            "safe \u{202e}reversed\u{202c} \u{2066}isolated\u{2069} \u{1b}[31mred\u{1b}[0m\u{0007}";
        preview.push_legacy(&user(&[line]));
        assert_eq!(
            preview.lines,
            ["❯ safe reversed isolated red"],
            "{:?}",
            preview.lines
        );
        assert!(!preview.lines[0].chars().any(|ch| {
            ch.is_control()
                || matches!(
                    ch,
                    '\u{061c}'
                        | '\u{200e}'
                        | '\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{206f}'
                )
        }));
    }

    #[test]
    fn preview_caps_lines_and_surfaces_truncation() {
        let mut preview = PreviewBody::default();
        let body = (0..(MAX_PREVIEW_LINES + 100))
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        preview.push(&TranscriptEntry::tool_result(body));
        assert!(preview.truncated);
        assert_eq!(preview.lines.len(), MAX_PREVIEW_LINES);
        assert_eq!(preview.messages, 1);
    }

    #[test]
    fn preview_caps_message_count_even_when_lines_are_short() {
        let mut preview = PreviewBody::default();
        for index in 0..(MAX_PREVIEW_MESSAGES + 10) {
            preview.push_legacy(&user(&[&format!("message {index}")]));
        }
        assert!(preview.truncated);
        assert_eq!(preview.messages, MAX_PREVIEW_MESSAGES);
    }

    #[test]
    fn legacy_preview_reads_a_bounded_prefix_and_marks_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large-preview.jsonl");
        let first = json!({
            "type":"user",
            "uuid":"u1",
            "parentUuid":null,
            "sessionId":"s",
            "message":{"role":"user","content":"first prompt"}
        })
        .to_string();
        let huge = format!(
            "{{\"type\":\"assistant\",\"uuid\":\"a1\",\"message\":{{\"content\":\"{}\"}}}}\n",
            "x".repeat(session_jsonl::TRANSCRIPT_PREVIEW_READ_BYTES as usize + 64)
        );
        std::fs::write(&path, format!("{first}\n{huge}")).unwrap();

        let preview = legacy_preview(&path).expect("bounded preview");
        assert!(preview.truncated);
        assert_eq!(preview.messages, 1);
        assert!(
            preview
                .lines
                .iter()
                .any(|line| line.contains("first prompt"))
        );
    }
}
