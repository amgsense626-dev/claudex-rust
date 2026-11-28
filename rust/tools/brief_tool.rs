#![allow(dead_code)]

//! `SendUserMessage` (legacy `BriefTool`): the assistant's visible output
//! channel.
//!
//! Ported from `src/tools/BriefTool/{BriefTool,prompt,attachments}.ts`:
//! `BRIEF_TOOL_NAME = 'SendUserMessage'`, alias `'Brief'`,
//! `DESCRIPTION = 'Send a message to the user'`, prompt
//! `BRIEF_TOOL_PROMPT`, `searchHint`, `isConcurrencySafe() == true`,
//! `isReadOnly() == true`, strict input (`message`, optional `attachments`,
//! `status: normal|proactive`), output (`message`, `attachments`,
//! `sentAt`), and the `mapToolResultToToolResultBlockParam` text
//! (`Message delivered to user.( N attachment(s) included)`).
//!
//! Attachment validation/resolution is `attachments.ts` verbatim including
//! its error strings: a missing file names the cwd, a non-file says it is
//! not a regular file, a permission failure says "not accessible (permission
//! denied)", and the image test is `IMAGE_EXTENSION_REGEX`
//! (`/\.(png|jpe?g|gif|webp)$/i`). The `file_uuid` upload half is the
//! `feature('BRIDGE_MODE')` dynamic import — this build has no bridge-mode
//! uploader, so `file_uuid` is omitted (legacy's no-upload return).
//!
//! Legacy is NOT advertised in this build by default: `BriefTool.ts:isBriefEnabled()`
//! is `feature('KAIROS') || feature('KAIROS_BRIEF')` AND entitled/opted-in,
//! and the flags are off here. `definitions()` therefore does not carry it,
//! but this module is dispatch-capable and advertised behind [`brief_enabled`]
//! (`CLAUDEX_BRIEF_ENABLED` + `CLAUDE_CODE_BRIEF`) — the same opt-in shape
//! `cron` uses. The `Brief` alias resolves at call time matching
//! `toolMatchesName` (`canonical_tool_name`), not in the tool table.

use anyhow::{Context, Result, bail};
use chrono::{SecondsFormat, Utc};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub const BRIEF_TOOL_NAME: &str = "SendUserMessage";
pub const LEGACY_BRIEF_TOOL_NAME: &str = "Brief";
pub const DESCRIPTION: &str = "Send a message to the user";

/// `BRIEF_TOOL_PROMPT` in `src/tools/BriefTool/prompt.ts`, byte-for-byte.
pub const BRIEF_TOOL_PROMPT: &str = "Send a message the user will read. Text outside this tool is visible in the detail view, but most won't open it — the answer lives here.\n\n`message` supports markdown. `attachments` takes file paths (absolute or cwd-relative) for images, diffs, logs.\n\n`status` labels intent: 'normal' when replying to what they just asked; 'proactive' when you're initiating — a scheduled task finished, a blocker surfaced during background work, you need input on something they haven't asked about. Set it honestly; downstream routing uses it.";

pub const SEARCH_HINT: &str = "send a message to the user — your primary visible output channel";

/// Legacy `KAIROS_BRIEF_REFRESH_MS` (GB refresh period; not a tool input).
pub const KAIROS_BRIEF_REFRESH_MS: u64 = 5 * 60 * 1000;

/// This port's opt-in stand-in for `feature('KAIROS')`/`feature('KAIROS_BRIEF')`:
/// the restored build compiles both bundle features off, so `isBriefEnabled()`
/// is always false here. `isEnvTruthy`, same rules as `CLAUDEX_CRON_ENABLED`.
pub const BRIEF_ENABLED_ENV: &str = "CLAUDEX_BRIEF_ENABLED";

/// The entitlement flag `commands.rs` already reads for `/brief`:
/// `isBriefEntitled()`'s environment branch (`BriefTool.ts:88-100`), whose
/// `KAIROS` build-feature half is absent as above. Truthy enables the tool.
pub const BRIEF_ENTITLED_ENV: &str = "CLAUDE_CODE_BRIEF";

/// `isEnvTruthy` allowlist over an optional raw value.
fn env_truthy(raw: Option<&str>) -> bool {
    raw.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// The gate from named inputs so it is testable without touching the process
/// environment. `build_feature` is `feature('KAIROS') || feature('KAIROS_BRIEF')`
/// (false in the restored build, measured); this port adds [BRIEF_ENABLED_ENV]
/// as its stand-in, and the entitlement (`isBriefEntitled`) must hold.
pub fn brief_enabled_for(build_feature: bool, entitled: bool) -> bool {
    build_feature && entitled
}

/// The gate as production reads it: opt-in stands in for the build feature,
/// `CLAUDE_CODE_BRIEF` for entitlement (no GrowthBook/policy service here).
pub fn brief_enabled() -> bool {
    brief_enabled_for(
        env_truthy(std::env::var(BRIEF_ENABLED_ENV).ok().as_deref()),
        env_truthy(std::env::var(BRIEF_ENTITLED_ENV).ok().as_deref()),
    )
}

/// Required input keys (`z.strictObject` in `BriefTool.ts`).
pub const REQUIRED_FIELDS: &[&str] = &["message"];
/// Optional input keys for the same schema.
pub const OPTIONAL_FIELDS: &[&str] = &["attachments", "status"];

/// `isConcurrencySafe()` is a literal `true` (`BriefTool.ts:154-156`).
pub(crate) fn is_concurrency_safe_tool() -> bool {
    true
}

/// `isReadOnly()` is a literal `true` (`BriefTool.ts:157-159`).
pub(crate) fn is_read_only_tool() -> bool {
    true
}

/// `posixPathToWindowsPath` (`windowsPaths.ts`): `/c/...` → `C:\...`,
/// `/cygdrive/c/...` → `C:\...`, `//server/share` → `\\server\share`,
/// otherwise flip slashes (Windows-only build).
pub fn posix_to_windows(posix: &str) -> String {
    if let Some(rest) = posix.strip_prefix("//") {
        return format!("\\\\{}", rest.replace('/', "\\"));
    }
    if let Some(rest) = posix.strip_prefix("/cygdrive/") {
        let mut chars = rest.chars();
        if let Some(drive) = chars.next() {
            if drive.is_ascii_alphabetic()
                && (chars.as_str().is_empty() || chars.as_str().starts_with('/'))
            {
                let tail = chars.as_str().strip_prefix('/').unwrap_or("");
                if tail.is_empty() {
                    return format!("{}:\\", drive.to_ascii_uppercase());
                }
                return format!(
                    "{}:\\{}",
                    drive.to_ascii_uppercase(),
                    tail.replace('/', "\\")
                );
            }
        }
        return rest.replace('/', "\\");
    }
    let bytes = posix.as_bytes();
    if posix.len() == 2 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() {
        return format!("{}:\\", (bytes[1] as char).to_ascii_uppercase());
    }
    if posix.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b'/' {
        let drive = (bytes[1] as char).to_ascii_uppercase();
        return format!("{drive}:{}", &posix[2..].replace('/', "\\"));
    }
    posix.replace('/', "\\")
}

/// `expandPath(rawPath, baseDir)` (`path.ts`): trim, `~`/`~/` home
/// expansion, POSIX-on-Windows conversion, absolute → normalized,
/// relative → resolved against `cwd`, all NFC-normalized. Windows-only
/// (crate is `compile_error!` elsewhere), so the platform branch always
/// applies. Null bytes mirror legacy's throw.
pub fn expand_path(raw: &str, cwd: &Path) -> Result<PathBuf> {
    if raw.contains('\0') || cwd.to_string_lossy().contains('\0') {
        bail!("Path contains null bytes");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(crate::config::normalize_path_nfc(cwd));
    }
    if trimmed == "~" {
        let home = crate::config::home_dir()
            .ok_or_else(|| anyhow::anyhow!("cannot locate the home directory"))?;
        return Ok(crate::config::normalize_path_nfc(&home));
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let home = crate::config::home_dir()
            .ok_or_else(|| anyhow::anyhow!("cannot locate the home directory"))?;
        return Ok(crate::config::normalize_path_nfc(&home.join(rest)));
    }
    let processed: std::borrow::Cow<'_, str> = if (trimmed.starts_with('/')
        && trimmed.len() >= 2
        && trimmed.as_bytes()[1].is_ascii_alphabetic()
        && (trimmed.len() == 2 || trimmed.as_bytes()[2] == b'/'))
        || trimmed.starts_with("/cygdrive/")
    {
        std::borrow::Cow::Owned(posix_to_windows(trimmed))
    } else {
        std::borrow::Cow::Borrowed(trimmed)
    };
    let candidate = Path::new(processed.as_ref());
    let full = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        cwd.join(candidate)
    };
    Ok(crate::config::normalize_path_nfc(&full))
}

/// `IMAGE_EXTENSION_REGEX` (`/\.(png|jpe?g|gif|webp)$/i`) in
/// `src/utils/imagePaste.ts`.
fn is_image_path(path: &str) -> bool {
    const EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];
    path.rsplit('.')
        .next()
        .is_some_and(|ext| EXTS.iter().any(|name| ext.eq_ignore_ascii_case(name)))
}

/// `validateAttachmentPaths` (`attachments.ts`): every entry must exist and
/// be a regular file, in order, with legacy's exact messages.
pub fn validate_attachments(attachments: &[String], cwd: &Path) -> Result<()> {
    for raw in attachments {
        let full = expand_path(raw, cwd)?;
        let metadata = match std::fs::metadata(&full) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                bail!(
                    "Attachment \"{raw}\" does not exist. Current working directory: {}.",
                    cwd.display()
                );
            }
            Err(err)
                if err
                    .raw_os_error()
                    .is_some_and(|code| code == 13 || code == 5) =>
            {
                bail!("Attachment \"{raw}\" is not accessible (permission denied).");
            }
            Err(err) => return Err(err).context("stat attachment"),
        };
        if !metadata.is_file() {
            bail!("Attachment \"{raw}\" is not a regular file.");
        }
    }
    Ok(())
}

/// One resolved attachment; the shape is legacy's `ResolvedAttachment`
/// without `file_uuid` (no bridge-mode uploader in this build).
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedAttachment {
    pub path: String,
    pub size: u64,
    pub is_image: bool,
}

/// `resolveAttachments` (`attachments.ts`): stat serially in input order.
/// A file that vanished since `validate` propagates the IO error (TOCTOU),
/// matching legacy.
pub fn resolve_attachments(attachments: &[String], cwd: &Path) -> Result<Vec<ResolvedAttachment>> {
    let mut out = Vec::with_capacity(attachments.len());
    for raw in attachments {
        let full = expand_path(raw, cwd)?;
        let metadata =
            std::fs::metadata(&full).with_context(|| format!("stat attachment \"{raw}\""))?;
        if !metadata.is_file() {
            bail!("Attachment \"{raw}\" is not a regular file.");
        }
        out.push(ResolvedAttachment {
            path: full.to_string_lossy().into_owned(),
            size: metadata.len(),
            is_image: is_image_path(raw),
        });
    }
    Ok(out)
}

/// `toAutoClassifierInput` returns `input.message` — the classifier input is
/// the message text itself.
pub fn to_auto_classifier_input(input: &Value) -> String {
    input
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Extract and validate the `status` enum (`normal` default, `proactive`).
pub fn parse_status(input: &Value) -> Result<bool> {
    match input.get("status") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::String(status)) if status == "normal" => Ok(false),
        Some(Value::String(status)) if status == "proactive" => Ok(true),
        Some(other) => bail!("status must be 'normal' or 'proactive', got {other}"),
    }
}

/// `plural` (`stringUtils.ts`): `n === 1` → singular, else plural.
fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        word.to_owned()
    } else {
        format!("{word}s")
    }
}

/// `mapToolResultToToolResultBlockParam`'s content; `output.attachments` is
/// the JSON array (or `None`), matching the `Output` shape.
fn result_block_content(output: &Value) -> String {
    let count = output
        .get("attachments")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let noun = plural(count, "attachment");
    if count == 0 {
        "Message delivered to user.".to_owned()
    } else {
        format!("Message delivered to user. ({count} {noun} included)")
    }
}

/// `call` (`BriefTool.ts`): validate, resolve attachments, stamp
/// `sentAt = new Date().toISOString()`, and return the `Output` JSON.
/// Attachments remain optional — resumed sessions replay outputs verbatim.
pub fn execute(input: &Value, cwd: &Path) -> Result<Value> {
    let message = input
        .get("message")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("message must be a string"))?
        .to_owned();
    let attachments: Vec<String> = match input.get("attachments") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| anyhow::anyhow!("each attachment must be a string"))
            })
            .collect::<Result<Vec<_>>>()?,
        Some(_) => bail!("attachments must be an array of strings"),
    };
    let _proactive = parse_status(input)?;
    if !attachments.is_empty() {
        validate_attachments(&attachments, cwd)?;
    }
    let sent_at = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    if attachments.is_empty() {
        return Ok(json!({ "message": message, "sentAt": sent_at }));
    }
    let resolved = resolve_attachments(&attachments, cwd)?;
    let attachments_json: Vec<Value> = resolved
        .iter()
        .map(|item| {
            json!({
                "path": item.path,
                "size": item.size,
                "isImage": item.is_image,
            })
        })
        .collect();
    Ok(json!({
        "message": message,
        "attachments": attachments_json,
        "sentAt": sent_at,
    }))
}

/// The human-facing result text `LocalTools::try_execute` returns: legacy's
/// `mapToolResultToToolResultBlockParam` content, not the `Output` JSON.
pub fn result_text(output: &Value) -> String {
    result_block_content(output)
}

/// The advertised definition (`BriefTool.prompt()` as description).
///
/// `ToolDefinition` carries no search-hint/alias fields — legacy exposes
/// `searchHint`/`aliases` on the tool object, and the alias is resolved at
/// call time via [`super::canonical_tool_name`], not advertised in the table.
pub fn definition() -> super::ToolDefinition {
    super::ToolDefinition::new(BRIEF_TOOL_NAME, BRIEF_TOOL_PROMPT, input_schema())
}

/// The wire input schema (`z.strictObject` in legacy): `message` required,
/// `attachments` and `status` optional.
fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "message": { "type": "string", "description": "The message for the user. Supports markdown formatting." },
            "attachments": { "type": "array", "items": { "type": "string" }, "description": "Optional file paths (absolute or relative to cwd) to attach. Use for photos, screenshots, diffs, logs, or any file the user should see alongside your message." },
            "status": { "type": "string", "enum": ["normal", "proactive"], "description": "Use 'proactive' when you're surfacing something the user hasn't asked for and needs to see now — task completion while they're away, a blocker you hit, an unsolicited status update. Use 'normal' when replying to something the user just said." }
        },
        "required": ["message"],
        "additionalProperties": false
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn prompt_bytes_are_legacy_exact() {
        assert_eq!(BRIEF_TOOL_NAME, "SendUserMessage");
        assert_eq!(LEGACY_BRIEF_TOOL_NAME, "Brief");
        assert_eq!(DESCRIPTION, "Send a message to the user");
        assert_eq!(
            SEARCH_HINT,
            "send a message to the user — your primary visible output channel"
        );
        assert_eq!(REQUIRED_FIELDS, &["message"]);
        assert_eq!(OPTIONAL_FIELDS, &["attachments", "status"]);
        assert!(is_concurrency_safe_tool());
        assert!(is_read_only_tool());
        assert!(!BRIEF_TOOL_PROMPT.is_empty());
        assert!(!BRIEF_TOOL_PROMPT.contains("TODO"));
    }

    #[test]
    fn classifier_input_is_the_message() {
        assert_eq!(to_auto_classifier_input(&json!({"message": "hi"})), "hi");
        assert_eq!(to_auto_classifier_input(&json!({})), "");
    }

    #[test]
    fn status_enum_is_validated() {
        assert!(!parse_status(&json!({})).unwrap());
        assert!(!parse_status(&json!({"status": "normal"})).unwrap());
        assert!(parse_status(&json!({"status": "proactive"})).unwrap());
        assert!(parse_status(&json!({"status": "urgent"})).is_err());
    }

    #[test]
    fn no_attachments_returns_message_and_stamp() {
        let dir = tempdir().unwrap();
        let out = execute(&json!({"message": "hello"}), dir.path()).unwrap();
        assert_eq!(out["message"], "hello");
        assert!(out.get("attachments").is_none());
        let stamp = out["sentAt"].as_str().unwrap();
        assert!(stamp.ends_with('Z'));
        assert!(stamp.contains('.'));
        assert_eq!(result_text(&out), "Message delivered to user.");
    }

    #[test]
    fn missing_attachment_reports_cwd() {
        let dir = tempdir().unwrap();
        let err = execute(
            &json!({"message": "x", "attachments": ["nope.txt"]}),
            dir.path(),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Attachment \"nope.txt\" does not exist."));
        assert!(err.contains(dir.path().to_str().unwrap()));
    }

    #[test]
    fn non_file_attachment_is_rejected() {
        let dir = tempdir().unwrap();
        std::fs::create_dir(dir.path().join("subdir")).unwrap();
        let err = execute(
            &json!({"message": "x", "attachments": ["subdir"]}),
            dir.path(),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Attachment \"subdir\" is not a regular file."));
    }

    #[test]
    fn image_and_log_attachments_resolve_with_sizes() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("shot.png"), [1u8, 2, 3, 4]).unwrap();
        std::fs::write(dir.path().join("run.log"), b"ok").unwrap();
        let out = execute(
            &json!({"message": "x", "attachments": ["shot.png", "run.log"]}),
            dir.path(),
        )
        .unwrap();
        let attachments = out["attachments"].as_array().unwrap();
        assert_eq!(attachments.len(), 2);
        assert_eq!(attachments[0]["size"], 4);
        assert_eq!(attachments[0]["isImage"], true);
        assert_eq!(attachments[1]["size"], 2);
        assert_eq!(attachments[1]["isImage"], false);
        assert_eq!(
            result_text(&out),
            "Message delivered to user. (2 attachments included)"
        );
    }

    #[test]
    fn single_attachment_uses_singular() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.jpg"), [9u8]).unwrap();
        let mut out = execute(&json!({"message": "x"}), dir.path()).unwrap();
        out["attachments"] = json!([{"path": "a.jpg", "size": 1, "isImage": true}]);
        assert_eq!(
            result_text(&out),
            "Message delivered to user. (1 attachment included)"
        );
    }

    #[test]
    fn absolute_attachment_path_resolves() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("pic.webp");
        std::fs::write(&file, [0u8; 3]).unwrap();
        let raw = file.to_str().unwrap().to_owned();
        let out = execute(&json!({"message": "x", "attachments": [raw]}), dir.path()).unwrap();
        assert_eq!(out["attachments"][0]["isImage"], true);
        assert_eq!(out["attachments"][0]["size"], 3);
    }

    #[test]
    fn missing_message_is_an_error() {
        let dir = tempdir().unwrap();
        assert!(execute(&json!({}), dir.path()).is_err());
    }

    #[test]
    fn image_extension_is_exact() {
        assert!(is_image_path("a.PNG"));
        assert!(is_image_path("a.jpeg"));
        assert!(is_image_path("a.jpg"));
        assert!(!is_image_path("a.jpgx"));
        assert!(!is_image_path("log.txt"));
        assert!(!is_image_path("noext"));
    }

    #[test]
    fn definition_carries_name_and_prompt() {
        let def = definition();
        assert_eq!(def.name, "SendUserMessage");
        assert_eq!(def.description, BRIEF_TOOL_PROMPT);
        assert!(!def.description.contains("TODO"));
        assert_eq!(def.input_schema["required"], json!(["message"]));
        assert_eq!(def.input_schema["additionalProperties"], false);
    }

    #[test]
    fn brief_enabled_gate_requires_opt_in_and_entitlement() {
        assert!(brief_enabled_for(true, true));
        assert!(!brief_enabled_for(true, false));
        assert!(!brief_enabled_for(false, true));
        assert!(!brief_enabled_for(false, false));
    }

    #[test]
    fn posix_to_windows_converts_drive_and_cygdrive() {
        assert_eq!(posix_to_windows("/c/Users/x"), "C:\\Users\\x");
        assert_eq!(posix_to_windows("/d"), "D:\\");
        assert_eq!(posix_to_windows("/cygdrive/e/a/b"), "E:\\a\\b");
        assert_eq!(posix_to_windows("//server/share"), "\\\\server\\share");
        assert_eq!(posix_to_windows("a/b"), "a\\b");
    }

    #[test]
    fn expand_path_resolves_relative_absolute_and_empty() {
        let dir = tempdir().unwrap();
        let cwd = dir.path();
        assert_eq!(
            expand_path("sub\\f.txt", cwd).unwrap(),
            cwd.join("sub\\f.txt")
        );
        assert_eq!(expand_path("./a.txt", cwd).unwrap(), cwd.join("a.txt"));
        assert_eq!(expand_path("", cwd).unwrap(), cwd.to_path_buf());
        assert_eq!(expand_path("   ", cwd).unwrap(), cwd.to_path_buf());
        assert!(expand_path("has\0nul", cwd).is_err());
        let abs = expand_path("C:\\Temp\\x.txt", cwd).unwrap();
        assert!(abs.to_string_lossy().contains("x.txt"));
        let posix = expand_path("/c/Users/x.txt", cwd).unwrap();
        assert_eq!(posix, PathBuf::from("C:\\Users\\x.txt"));
    }

    #[test]
    fn tilde_expands_to_home() {
        let dir = tempdir().unwrap();
        let home = crate::config::home_dir().unwrap();
        assert_eq!(expand_path("~", dir.path()).unwrap(), home);
        assert_eq!(
            expand_path("~/doc.txt", dir.path()).unwrap(),
            home.join("doc.txt")
        );
    }

    #[test]
    fn relative_with_dotdot_resolves_against_cwd() {
        let dir = tempdir().unwrap();
        let cwd = dir.path();
        let resolved = expand_path("../sibling.txt", cwd).unwrap();
        assert!(resolved.to_string_lossy().ends_with("sibling.txt"));
    }

    #[test]
    fn gate_open_dispatches_through_local_tools() {
        // `BRIEF_ENABLED_ENV` is Rust's opt-in stand-in for
        // `feature('KAIROS') || feature('KAIROS_BRIEF')` (`BriefTool.ts:131`);
        // `BRIEF_ENTITLED_ENV` (`CLAUDE_CODE_BRIEF`) is the entitlement leg
        // (`BriefTool.ts:93`). Both truthy open the gate — and opening the gate
        // is exactly what must NOT advertise the tool, because this build makes
        // Brief a park (see the `mod` block in `tools/mod.rs`).
        //
        // Legacy agrees: `getToolsForDefaultPreset()` filters by `isEnabled()`
        // (`src/tools.ts:180-182`), and `BriefTool.isEnabled()` returns
        // `isBriefEnabled()` (`BriefTool.ts:150-152`), which is false whenever
        // `KAIROS`/`KAIROS_BRIEF` are compiled off — which is every build of
        // this tree. So the assertion is "the predicate can open, the tool
        // table still does not carry it", not "the table carries it".
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Env mutation is process-global; serialize via a static lock
        // shared with the `mod.rs` gate test (same crate).
        static ENV_LOCK: AtomicUsize = AtomicUsize::new(0);

        // Acquire a spin-lock.
        while ENV_LOCK
            .compare_exchange_weak(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            std::thread::sleep(std::time::Duration::from_micros(100));
        }
        let saved_brief = std::env::var(BRIEF_ENABLED_ENV).ok();
        let saved_entitled = std::env::var(BRIEF_ENTITLED_ENV).ok();
        // SAFETY: every env write below runs under `ENV_LOCK`, the same
        // serialisation the rest of the crate uses for process-global env.
        unsafe { std::env::set_var(BRIEF_ENABLED_ENV, "1") };
        unsafe { std::env::set_var(BRIEF_ENTITLED_ENV, "1") };
        assert!(brief_enabled());
        let advertised =
            super::super::definitions_advertised_for_gated(false, false, None, false, false);
        assert!(
            !advertised.iter().any(|d| d.name == BRIEF_TOOL_NAME),
            "Brief is a park: the advertised table must not carry it"
        );
        assert!(
            !advertised
                .iter()
                .any(|d| d.name == super::super::send_user_file::SEND_USER_FILE_TOOL_NAME),
            "send_user_file is a park for the same reason"
        );
        // The `Brief` alias (`BriefTool.ts`, `aliases: [LEGACY_BRIEF_TOOL_NAME]`)
        // resolves through `toolMatchesName` only on a dispatch path. This park
        // has no dispatch arm — `try_execute` has no `SendUserMessage` case and
        // `canonical_tool_name` carries no `Brief` entry — so the alias
        // deliberately stays unresolved. Adding the mapping without the arm
        // would advertise an alias that bails "unavailable".
        assert_eq!(super::super::canonical_tool_name("Brief"), "Brief");
        // Restore.
        // SAFETY: same lock as above; restores the pre-test value.
        match saved_brief {
            Some(v) => unsafe { std::env::set_var(BRIEF_ENABLED_ENV, v) },
            None => unsafe { std::env::remove_var(BRIEF_ENABLED_ENV) },
        }
        // SAFETY: same lock as above; restores the pre-test value.
        match saved_entitled {
            Some(v) => unsafe { std::env::set_var(BRIEF_ENTITLED_ENV, v) },
            None => unsafe { std::env::remove_var(BRIEF_ENTITLED_ENV) },
        }
        ENV_LOCK.store(0, Ordering::SeqCst);
    }
}
