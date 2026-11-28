#![allow(dead_code)]

//! `send_user_file`: file-delivery communication channel (sibling of `Brief`).
//!
//! Legacy name and wiring, measured from the restored tree:
//!
//! * `SEND_USER_FILE_TOOL_NAME = 'send_user_file'`
//!   (`src/tools/SendUserFileTool/prompt.ts:1` — the only surviving file;
//!   the compiled `SendUserFileTool.js` was never captured).
//! * Registry gate `feature('KAIROS')` (`src/tools.ts:42`): a bun:bundle
//!   build-time flag, resolved false in this build, so the tool is
//!   dispatch-capable but never advertised, exactly like `Sleep`,
//!   `discover_skills`, `Brief`/`SendUserMessage`, `Cron` and `Tungsten`.
//!   `definitions()` therefore does not carry it (advertising would
//!   manufacture a phantom the parity matrix counts as migrated).
//! * `src/tools/BriefTool/attachments.ts` — shared attachment validation +
//!   resolution for `SendUserMessage` and `SendUserFile`: existence,
//!   regular-file check, image-extension test (`IMAGE_EXTENSION_REGEX`,
//!   `/\.(png|jpe?g|gif|webp)$/i`), and the two exact error messages
//!   ("does not exist. Current working directory: ...", "not a regular
//!   file.", "not accessible (permission denied)."). The bridge-mode
//!   `file_uuid` upload half (`feature('BRIDGE_MODE')` dynamic import of
//!   `./upload.js`) has no uploader in this build, so `file_uuid` is
//!   omitted — legacy's no-upload return.
//! * `src/utils/transcriptSearch.ts:155` — the input carries `files[]`:
//!   "args[] (Tmux/TungstenTool), files[] (SendUserFile)". Input is a
//!   strict object `{ files: string[] }` with no replacement text —
//!   "SendUserFile delivers a file without replacement text"
//!   (`src/components/Messages.tsx:511`). The result mirrors the `Brief`
//!   output shape without the message line: `Output { files: Resolved[] }`
//!   where each entry is `{ path, size, isImage }`.
//! * `src/utils/conversationRecovery.ts:367` treats `send_user_file` like
//!   `SendUserMessage` when recovering a brief-mode turn: calling it alone
//!   is a complete turn, so the executor returns a success with the
//!   resolved file metadata, not an error.
//! * `ToolSearchTool/prompt.ts:96-104` — `shouldDefer` is suppressed for
//!   it when the REPL bridge is active; nothing in this build arms that,
//!   so deferral is always `false` here.
//!
//! No legacy body bytes exist in this tree to reproduce byte-for-byte;
//! the contract above is what the attesting files pin down, and every
//! string below is either quoted verbatim or marked as local formatting.
//! `is_concurrency_safe() == true` and `is_read_only() == true` follow
//! the `Brief` sibling (`BriefTool.ts:154-159`) so the tool can be
//! scheduled alongside other reads without a shell process.

use std::path::Path;

use anyhow::Result;
use serde_json::{Value, json};

use super::brief_tool::{ResolvedAttachment, resolve_attachments, validate_attachments};

/// Legacy wire name (`src/tools/SendUserFileTool/prompt.ts:1`).
pub const SEND_USER_FILE_TOOL_NAME: &str = "send_user_file";

/// Required input keys: `files` (`src/utils/transcriptSearch.ts:155`).
pub const REQUIRED_FIELDS: &[&str] = &["files"];
/// Optional input keys: none.
pub const OPTIONAL_FIELDS: &[&str] = &[];

/// Model-facing description. The sibling `DESCRIPTION` for `Brief` is
/// `'Send a message to the user'`; `send_user_file` has no surviving
/// description string in the restored tree (only the name), so this is
/// the minimal faithful wording composed from the attesting comments:
/// a file delivered without replacement text.
pub const DESCRIPTION: &str = "Send a file to the user without accompanying message text";

/// Result text when no files are attached. Mirrors the `Brief`
/// `mapToolResultToToolResultBlockParam` sentence minus the message,
/// using legacy `plural(n, 'file')`.
pub fn empty_result_text() -> &'static str {
    "File delivered to user."
}

/// `isConcurrencySafe() == true` — sibling of `Brief` (`BriefTool.ts:154`).
pub(crate) fn is_concurrency_safe_tool() -> bool {
    true
}

/// `isReadOnly() == true` — sibling of `Brief` (`BriefTool.ts:157`).
pub(crate) fn is_read_only_tool() -> bool {
    true
}

/// Extract and strictly validate `files`.
///
/// `files` must be present and be an array of strings. An empty array
/// is valid — a recovered session may replay a pre-attachment call
/// verbatim, exactly as `Brief` permits (`BriefTool.ts:23-26`).
pub fn parse_files(input: &Value) -> Result<Vec<String>> {
    super::workspace::Workspace::validate_input(input, REQUIRED_FIELDS, OPTIONAL_FIELDS)?;
    match input.get("files") {
        None => anyhow::bail!("send_user_file requires a 'files' field"),
        Some(Value::Null) => anyhow::bail!("send_user_file requires a 'files' field"),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| anyhow::anyhow!("each file must be a string"))
            })
            .collect(),
        Some(_) => anyhow::bail!("files must be an array of strings"),
    }
}

/// `plural` (`stringUtils.ts`), matching `brief_tool::plural`'s shape.
fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        word.to_owned()
    } else {
        format!("{word}s")
    }
}

/// `mapToolResultToToolResultBlockParam` content: file count only, no
/// message text — `Files delivered to user. (N file(s) included)`, or
/// the bare sentence when empty.
fn result_block_content(count: usize) -> String {
    if count == 0 {
        empty_result_text().to_owned()
    } else {
        let noun = plural(count, "file");
        format!("File delivered to user. ({count} {noun} included)")
    }
}

/// Execute a `send_user_file` call.
///
/// Validates every entry with `validate_attach_path` semantics from
/// `attachments.ts` (existence, regular-file, permission-denied), then
/// resolves metadata serially in input order. Returns the legacy-style
/// `Output` JSON: `files`, each `{path, size, isImage}`, with no
/// `file_uuid` (no bridge uploader in this build).
pub fn execute(input: &Value, cwd: &Path) -> Result<Value> {
    let files = parse_files(input)?;
    if files.is_empty() {
        return Ok(json!({ "files": [] }));
    }
    validate_attachments(&files, cwd)?;
    let resolved = resolve_attachments(&files, cwd)?;
    let files_json: Vec<Value> = resolved
        .iter()
        .map(|item: &ResolvedAttachment| {
            json!({
                "path": item.path,
                "size": item.size,
                "isImage": item.is_image,
            })
        })
        .collect();
    Ok(json!({ "files": files_json }))
}

/// The human-facing result text `LocalTools::try_execute` returns: the
/// `mapToolResultToToolResultBlockParam` sentence, not the `Output` JSON.
pub fn result_text(output: &Value) -> String {
    let count = output
        .get("files")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    result_block_content(count)
}

/// The advertised definition, behind the same [`super::brief_tool::brief_enabled`]
/// opt-in as its `SendUserMessage` sibling (legacy gates both on `KAIROS`).
pub fn definition() -> super::ToolDefinition {
    super::ToolDefinition::new(SEND_USER_FILE_TOOL_NAME, DESCRIPTION, input_schema())
}

/// The wire input schema: strict object `{ files: string[] }`.
fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "files": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Optional file paths (absolute or relative to cwd) to deliver to the user without accompanying message text. Use for photos, screenshots, diffs, logs, or any file the user should see."
            }
        },
        "required": ["files"],
        "additionalProperties": false
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    /// Protocol test: strict-object validation rejects unknown keys,
    /// missing `files`, non-array `files`, and non-string entries.
    #[test]
    fn parse_files_rejects_nonconforming_inputs() {
        // Extra key: strict object.
        assert!(parse_files(&json!({"files": [], "extra": 1})).is_err());
        // Missing `files`.
        assert!(parse_files(&json!({})).is_err());
        // Null `files`.
        assert!(parse_files(&json!({"files": null})).is_err());
        // Non-array `files`.
        assert!(parse_files(&json!({"files": "a.png"})).is_err());
        // Non-string element.
        assert!(parse_files(&json!({"files": ["a.png", 42]})).is_err());
        // Non-object input.
        assert!(parse_files(&json!([1, 2])).is_err());
        // Empty array is accepted.
        assert!(parse_files(&json!({"files": []})).is_ok());
        // Single string is accepted.
        assert_eq!(
            parse_files(&json!({"files": ["a.png"]})).unwrap(),
            vec!["a.png".to_owned()]
        );
    }

    /// Protocol test: name, gate facts and legacy predicates.
    #[test]
    fn wire_name_and_predicates_match_legacy() {
        assert_eq!(SEND_USER_FILE_TOOL_NAME, "send_user_file");
        assert_eq!(REQUIRED_FIELDS, &["files"]);
        assert_eq!(OPTIONAL_FIELDS, &[] as &[&str]);
        assert!(is_concurrency_safe_tool());
        assert!(is_read_only_tool());
    }

    /// Protocol test: delivering zero files yields `files: []` and the
    /// bare "File delivered to user." sentence.
    #[test]
    fn empty_files_is_success() {
        let dir = tempdir().unwrap();
        let out = execute(&json!({"files": []}), dir.path()).unwrap();
        assert_eq!(out, json!({ "files": [] }));
        assert_eq!(result_text(&out), "File delivered to user.");
    }

    /// Protocol test: a missing file fails with the legacy message that
    /// names the current working directory.
    #[test]
    fn missing_file_reports_cwd() {
        let dir = tempdir().unwrap();
        let err = execute(&json!({"files": ["nope.txt"]}), dir.path())
            .unwrap_err()
            .to_string();
        assert!(err.contains("Attachment \"nope.txt\" does not exist."));
        assert!(err.contains(dir.path().to_str().unwrap()));
    }

    /// Protocol test: a non-file path is rejected with the legacy
    /// "not a regular file" message.
    #[test]
    fn directory_is_rejected() {
        let dir = tempdir().unwrap();
        std::fs::create_dir(dir.path().join("subdir")).unwrap();
        let err = execute(&json!({"files": ["subdir"]}), dir.path())
            .unwrap_err()
            .to_string();
        assert!(err.contains("Attachment \"subdir\" is not a regular file."));
    }

    /// Protocol test: image/log files resolve with size + isImage flag,
    /// in input order, and `result_text` counts them.
    #[test]
    fn files_resolve_with_sizes_and_image_flags() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("shot.png"), [1u8, 2, 3, 4]).unwrap();
        std::fs::write(dir.path().join("out.log"), b"ok").unwrap();
        let out = execute(&json!({"files": ["shot.png", "out.log"]}), dir.path()).unwrap();
        let files = out["files"].as_array().unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0]["size"], 4);
        assert_eq!(files[0]["isImage"], true);
        assert_eq!(files[1]["size"], 2);
        assert_eq!(files[1]["isImage"], false);
        assert_eq!(
            result_text(&out),
            "File delivered to user. (2 files included)"
        );
    }

    /// Protocol test: a single file uses the singular noun.
    #[test]
    fn single_file_uses_singular() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.jpg"), [9u8]).unwrap();
        let out = execute(&json!({"files": ["a.jpg"]}), dir.path()).unwrap();
        assert_eq!(
            result_text(&out),
            "File delivered to user. (1 file included)"
        );
    }

    /// Protocol test: an absolute path resolves without cwd rewriting.
    #[test]
    fn absolute_path_resolves() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("pic.webp");
        std::fs::write(&file, [0u8; 3]).unwrap();
        let raw = file.to_str().unwrap().to_owned();
        let out = execute(&json!({"files": [raw]}), dir.path()).unwrap();
        assert_eq!(out["files"][0]["isImage"], true);
        assert_eq!(out["files"][0]["size"], 3);
        assert!(out["files"][0].get("file_uuid").is_none());
    }

    /// Protocol test: `definition()` carries the wire name and strict
    /// schema so a host layer can advertise it when the KAIROS gate is on.
    #[test]
    fn definition_carries_name_and_strict_schema() {
        let def = definition();
        assert_eq!(def.name, "send_user_file");
        let schema = def.input_schema.clone();
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(
            schema["required"],
            json!(["files"]),
            "files is the only required key"
        );
    }
}
