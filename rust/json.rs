
//! `src/utils/json.ts` + `src/utils/jsonRead.ts`: JSONC parsing, JSONL
//! scanning and comment-preserving array insertion.
//!
//! Legacy splits these across two modules because `stripBOM` is a leaf that
//! breaks an import cycle (`json.ts` -> `log.ts` -> ... -> `settings`); this
//! port keeps them together. The VS Code-family `keybindings.json` surface
//! (`src/commands/terminalSetup/terminalSetup.tsx:225`, `:258`) is the reason
//! comments and trailing commas matter: the editor writes that file with both,
//! and a strict `JSON.parse` would refuse a file the editor itself produced.
//!
//! Differences from legacy, all deliberate:
//!
//! * Legacy's `jsonc-parser` recovers from malformed input (`[1,,2]` parses as
//!   `[1, 2]`, `{ not json` as `{}`). This port strips the JSONC extensions
//!   and then parses strictly, so malformed input yields `None` instead of a
//!   silently repaired value. Every legacy caller already treats `null` as
//!   "unparseable", so the strict answer is the safer half of the two.
//! * `parseJSONL` accepts `string | Buffer`; the Rust port takes `&str`, the
//!   only thing its callers have.
//! * `zodToJsonSchema` is not ported: it converts a Zod schema, and this crate
//!   has no Zod type. Rust tool definitions already carry JSON Schema
//!   (`rust/tools/mod.rs`'s wire fixtures), so there is no input to convert.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::chrome::{JsValue, js_stringify, js_stringify_pretty};

/// `JSON.stringify(value)` with JS semantics: insertion-order keys (array
/// indices first), shortest-round-trip numbers (`6`, not `6.0`), `-0` → `0`,
/// `NaN`/`±Infinity` → `null`, and JS's string escaping. Used by wire surfaces
/// whose bytes are compared against legacy.
pub fn stringify_js(value: &Value) -> String {
    js_stringify(&JsValue::from_serde(value))
}

/// `JSON.stringify(value, null, indent)` with the same JS semantics as
/// [`stringify_js`].
pub fn stringify_js_pretty(value: &Value, indent: usize) -> String {
    js_stringify_pretty(&JsValue::from_serde(value), indent)
}

/// `JSON.stringify(value)` for any `Serialize` type (structs included).
///
/// The value is converted through `serde_json::Value` so field order is the
/// serializer's declaration order and numeric formatting is [`stringify_js`]'s
/// JS spelling. Use this on wire/file producers whose bytes legacy compares.
pub fn to_string_js<T: Serialize + ?Sized>(value: &T) -> Result<String, serde_json::Error> {
    Ok(stringify_js(&serde_json::to_value(value)?))
}

/// `JSON.stringify(value, null, indent)` for any `Serialize` type.
pub fn to_string_pretty_js<T: Serialize + ?Sized>(
    value: &T,
    indent: usize,
) -> Result<String, serde_json::Error> {
    Ok(stringify_js_pretty(&serde_json::to_value(value)?, indent))
}

/// UTF-8 BOM (U+FEFF), the byte PowerShell 5.x prefixes to `Out-File` /
/// `Set-Content` output (`src/utils/jsonRead.ts:12`).
const UTF8_BOM: char = '\u{feff}';

/// `stripBOM` (`src/utils/jsonRead.ts:14`): drop one leading BOM.
pub fn strip_bom(content: &str) -> &str {
    content.strip_prefix(UTF8_BOM).unwrap_or(content)
}

/// `safeParseJSONC` (`src/utils/json.ts:65-76`): empty input is `None`, a BOM
/// is stripped first, comments and trailing commas are accepted, and a parse
/// failure is `None` after logging the error.
pub fn safe_parse_jsonc(json: &str) -> Option<Value> {
    if json.is_empty() {
        return None;
    }
    match serde_json::from_str(&strip_trailing_commas(&strip_comments(strip_bom(json)))) {
        Ok(value) => Some(value),
        Err(error) => {
            crate::error_log::log_error(&error.to_string());
            None
        }
    }
}

/// `parseJSONL` (`src/utils/json.ts:182-190`): one JSON value per line,
/// skipping blank and malformed lines.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn parse_jsonl<T: DeserializeOwned>(data: &str) -> Vec<T> {
    strip_bom(data)
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                None
            } else {
                serde_json::from_str(line).ok()
            }
        })
        .collect()
}

/// `addItemToJSONCArray` (`src/utils/json.ts:228-277`): append `new_item` to
/// the array in `content`, preserving comments and formatting. Empty or
/// non-array content is replaced by a fresh array; a parse failure falls back
/// to one.
///
/// Comments survive verbatim, but a comment that trailed the previous last
/// element ends up after the new item: legacy's `jsonc-parser` edits the tree
/// and keeps the two on their original sides. The output is still valid JSONC
/// and the comment text is unchanged.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn add_item_to_jsonc_array(content: &str, new_item: Value) -> String {
    let fresh_array = || pretty_json_4(&Value::Array(vec![new_item.clone()]));
    if content.trim().is_empty() {
        return fresh_array();
    }
    let clean = strip_bom(content);
    let Some(Value::Array(items)) = safe_parse_jsonc(clean) else {
        return fresh_array();
    };
    let Some(closing) = array_closing(clean) else {
        return fresh_array();
    };
    let item = pretty_json_4(&new_item);
    if items.is_empty() {
        let insert_at = clean[..closing].trim_end().len();
        return format!(
            "{}\n{}\n{}",
            &clean[..insert_at],
            indent_lines(&item, 4),
            &clean[closing..]
        );
    }
    let Some(last_end) = last_non_trivia_end(clean, closing) else {
        return fresh_array();
    };
    let separator = if clean.as_bytes()[last_end - 1] == b',' {
        String::new()
    } else {
        ",".to_owned()
    };
    format!(
        "{}{separator}\n{}{}",
        &clean[..last_end],
        item,
        &clean[last_end..]
    )
}

/// `jsonStringify(value, null, 4)`: the JS serializer with a four-space
/// indent, so number spelling and key order match `JSON.stringify` too.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn pretty_json_4(value: &Value) -> String {
    stringify_js_pretty(value, 4)
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn indent_lines(text: &str, spaces: usize) -> String {
    let padding = " ".repeat(spaces);
    text.lines()
        .map(|line| format!("{padding}{line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Index of the `]` that closes the top-level array, skipping strings and
/// comments. The input has already parsed as JSONC, so every opener closes.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn array_closing(input: &str) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut index = 0;
    let mut depth = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => index = string_end(input, index),
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                index = line_comment_end(input, index);
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index = block_comment_end(input, index);
            }
            b'[' | b'{' => {
                depth += 1;
                index += 1;
            }
            b']' | b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 && bytes[index] == b']' {
                    return Some(index);
                }
                index += 1;
            }
            _ => index += 1,
        }
    }
    None
}

/// Index just past the last non-whitespace token before `limit`, skipping
/// comments. A trailing comment is trivia, so it does not move the position.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn last_non_trivia_end(input: &str, limit: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut index = 0;
    let mut last = None;
    while index < limit {
        match bytes[index] {
            b'"' => {
                index = string_end(input, index);
                last = Some(index);
            }
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                index = line_comment_end(input, index);
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index = block_comment_end(input, index);
            }
            byte if byte.is_ascii_whitespace() => index += 1,
            _ => {
                last = Some(index + 1);
                index += 1;
            }
        }
    }
    last
}

/// Index just past the closing quote of the string starting at `start`.
fn string_end(input: &str, start: usize) -> usize {
    let bytes = input.as_bytes();
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'"' => return index + 1,
            _ => index += 1,
        }
    }
    bytes.len()
}

fn line_comment_end(input: &str, start: usize) -> usize {
    match input[start..].find('\n') {
        Some(offset) => start + offset + 1,
        None => input.len(),
    }
}

fn block_comment_end(input: &str, start: usize) -> usize {
    match input[start + 2..].find("*/") {
        Some(offset) => start + 2 + offset + 2,
        None => input.len(),
    }
}

/// Remove `//` and `/* */` comments outside string literals, replacing a
/// block comment with one space so adjacent tokens stay separated.
fn strip_comments(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = String::with_capacity(input.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                let end = string_end(input, index);
                output.push_str(&input[index..end]);
                index = end;
            }
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                index = line_comment_end(input, index);
                output.push('\n');
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index = block_comment_end(input, index);
                output.push(' ');
            }
            _ => {
                let character = input[index..]
                    .chars()
                    .next()
                    .expect("index is a char boundary");
                output.push(character);
                index += character.len_utf8();
            }
        }
    }
    output
}

/// Drop commas that are followed only by whitespace before `]` or `}`.
fn strip_trailing_commas(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = String::with_capacity(input.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'"' {
            let end = string_end(input, index);
            output.push_str(&input[index..end]);
            index = end;
            continue;
        }
        if bytes[index] == b',' {
            let mut next = index + 1;
            while next < bytes.len() && bytes[next].is_ascii_whitespace() {
                next += 1;
            }
            if next < bytes.len() && (bytes[next] == b']' || bytes[next] == b'}') {
                index += 1;
                continue;
            }
        }
        let character = input[index..]
            .chars()
            .next()
            .expect("index is a char boundary");
        output.push(character);
        index += character.len_utf8();
    }
    output
}

#[cfg(test)]
mod json_helpers {
    use super::*;
    use serde::Deserialize;
    use serde_json::json;

    #[derive(Debug, Deserialize, PartialEq)]
    struct JsonlRow {
        id: u32,
    }

    /// Every row is V8's own `JSON.stringify` output (the generator beside the
    /// golden file), compared byte for byte. This is the tripwire for number
    /// spelling, key order, duplicate keys and JS string escaping.
    #[test]
    fn stringify_js_matches_the_v8_oracle_byte_for_byte() {
        let corpus = include_str!("../tests/golden/js_json_stringify_oracle.jsonl");
        let mut rows = 0;
        for line in corpus.lines().filter(|line| !line.trim().is_empty()) {
            let row: Value = serde_json::from_str(line).expect("oracle row parses");
            let source = row["source"].as_str().expect("source string");
            let value: Value = serde_json::from_str(source).expect("source parses");
            assert_eq!(
                stringify_js(&value),
                row["compact"].as_str().expect("compact string"),
                "compact: {source}"
            );
            assert_eq!(
                stringify_js_pretty(&value, 2),
                row["pretty2"].as_str().expect("pretty string"),
                "pretty: {source}"
            );
            rows += 1;
        }
        assert_eq!(rows, 10, "the checked-in oracle has 10 rows");
    }

    #[derive(Serialize)]
    struct WireNumbers {
        b: f64,
        a: f64,
        n: Option<u32>,
    }

    #[test]
    fn to_string_js_matches_json_stringify_for_structs() {
        let value = WireNumbers {
            b: 6.0,
            a: -0.0,
            n: None,
        };
        assert_eq!(
            to_string_js(&value).unwrap(),
            "{\"b\":6,\"a\":0,\"n\":null}"
        );
        assert_eq!(
            to_string_pretty_js(&value, 2).unwrap(),
            "{\n  \"b\": 6,\n  \"a\": 0,\n  \"n\": null\n}"
        );
    }

    #[test]
    fn pretty_json_4_uses_js_number_spelling_for_keybindings_writes() {
        let updated = add_item_to_jsonc_array("", json!({ "weight": 6.0, "n": -0.0 }));
        assert_eq!(
            updated,
            "[\n    {\n        \"weight\": 6,\n        \"n\": 0\n    }\n]"
        );
    }

    #[test]
    fn strip_bom_removes_one_leading_mark_only() {
        assert_eq!(strip_bom("\u{feff}[1]"), "[1]");
        assert_eq!(strip_bom("[1]"), "[1]");
        assert_eq!(strip_bom("[\u{feff}1]"), "[\u{feff}1]");
        assert_eq!(strip_bom("\u{feff}\u{feff}"), "\u{feff}");
    }

    #[test]
    fn safe_parse_jsonc_accepts_comments_and_trailing_commas() {
        let text = r#"{
  // The editor writes this file with comments.
  "bindings": [
    { "context": "Global", "bindings": { "ctrl+o": "app:exit", } }, /* block */
  ],
}"#;
        let parsed = safe_parse_jsonc(text).expect("JSONC parses");
        assert_eq!(parsed["bindings"][0]["bindings"]["ctrl+o"], "app:exit");
    }

    #[test]
    fn safe_parse_jsonc_strips_a_bom() {
        let parsed = safe_parse_jsonc("\u{feff}[1, 2]").expect("BOM-prefixed JSONC parses");
        assert_eq!(parsed, json!([1, 2]));
    }

    #[test]
    fn safe_parse_jsonc_keeps_comment_markers_inside_strings() {
        let parsed = safe_parse_jsonc(r#"{"url": "https://example.com//x", "doc": "/* keep */"}"#)
            .expect("string contents are not comments");
        assert_eq!(parsed["url"], "https://example.com//x");
        assert_eq!(parsed["doc"], "/* keep */");
    }

    #[test]
    fn safe_parse_jsonc_rejects_empty_and_malformed_input() {
        assert_eq!(safe_parse_jsonc(""), None);
        assert_eq!(safe_parse_jsonc("{ not json"), None);
        assert_eq!(safe_parse_jsonc("['single quotes']"), None);
    }

    #[test]
    fn parse_jsonl_skips_blank_and_malformed_lines() {
        let data = "\u{feff}{\"id\":1}\n\nnot json\n{\"id\":2}\r\n";
        assert_eq!(
            parse_jsonl::<JsonlRow>(data),
            vec![JsonlRow { id: 1 }, JsonlRow { id: 2 }]
        );
    }

    #[test]
    fn add_item_to_jsonc_array_creates_a_four_space_indented_array_for_empty_content() {
        for content in ["", "  \n "] {
            assert_eq!(
                add_item_to_jsonc_array(content, json!({ "key": "shift+enter" })),
                "[\n    {\n        \"key\": \"shift+enter\"\n    }\n]"
            );
        }
    }

    #[test]
    fn add_item_to_jsonc_array_appends_while_preserving_comments() {
        let content = "// top comment\n[\n  // inner comment\n  {\n    \"key\": \"ctrl+enter\" // trailing comment\n  }\n]";
        let updated = add_item_to_jsonc_array(content, json!({ "key": "shift+enter" }));
        for comment in ["// top comment", "// inner comment", "// trailing comment"] {
            assert!(updated.contains(comment), "lost {comment}: {updated}");
        }
        let parsed = safe_parse_jsonc(&updated).expect("updated content is valid JSONC");
        let entries = parsed.as_array().expect("array");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["key"], "ctrl+enter");
        assert_eq!(entries[1]["key"], "shift+enter");
    }

    #[test]
    fn add_item_to_jsonc_array_reuses_a_trailing_comma() {
        let content = "[\n  { \"key\": \"ctrl+enter\" },\n]";
        let updated = add_item_to_jsonc_array(content, json!({ "key": "shift+enter" }));
        assert!(!updated.contains(",,"), "double comma: {updated}");
        let parsed = safe_parse_jsonc(&updated).expect("updated content is valid JSONC");
        assert_eq!(parsed.as_array().expect("array").len(), 2);
    }

    #[test]
    fn add_item_to_jsonc_array_strips_a_bom() {
        let updated = add_item_to_jsonc_array(
            "\u{feff}[\n  { \"key\": \"ctrl+enter\" }\n]",
            json!({ "key": "shift+enter" }),
        );
        assert!(!updated.starts_with(UTF8_BOM), "BOM survived: {updated:?}");
        assert_eq!(
            safe_parse_jsonc(&updated)
                .expect("array parses")
                .as_array()
                .expect("array")
                .len(),
            2
        );
    }

    #[test]
    fn add_item_to_jsonc_array_replaces_non_array_content() {
        assert_eq!(
            add_item_to_jsonc_array("{\"bindings\":[]}", json!({ "key": "shift+enter" })),
            "[\n    {\n        \"key\": \"shift+enter\"\n    }\n]"
        );
    }

    #[test]
    fn add_item_to_jsonc_array_falls_back_on_malformed_content() {
        assert_eq!(
            add_item_to_jsonc_array("{ not json", json!({ "key": "shift+enter" })),
            "[\n    {\n        \"key\": \"shift+enter\"\n    }\n]"
        );
    }
}
