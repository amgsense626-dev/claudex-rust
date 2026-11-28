//! Port of `src/tools/PowerShellTool/modeValidation.ts` (404 lines) — the
//! acceptEdits auto-allow called from `powershellToolHasPermission`
//! (`powershellPermissions.ts:1349`, decision 4.7).
//!
//! The legacy module imports four helpers from `readOnlyValidation.ts`
//! (`argLeaksValue`, `isAllowlistedPipelineTail`, `isCwdChangingCmdlet`,
//! `resolveToCanonical`) and three from `parser.ts` (`deriveSecurityFlags`,
//! `getPipelineSegments`, `PS_TOKENIZER_DASH_CHARS`). This port reuses the
//! plain-string helpers from [`crate::tools::powershell_readonly_validation`]
//! and reimplements the JSON-shaped ones over `serde_json::Value`, because the
//! typed AST is private to the `tools` module (see the `#[path]` declaration
//! in `permissions.rs`).
//!
//! `isAllowlistedPipelineTail` is narrowed to what its callers can reach here:
//! every one of the 11 tail cmdlets carries `allowAllFlags: true` plus
//! `additionalCommandIsDangerousCallback: argLeaksValue`
//! (`readOnlyValidation.ts:521-578`), so `isAllowlistedCommand` reduces to the
//! fail-closed argument-type whitelist this module applies. No flag table is
//! consulted for those entries by legacy either.
//!
//! ## Fail-closed direction
//!
//! The mode result is only ever `allow` or `passthrough`; every uncertainty
//! (security flag, unknown element type, path-like name, expression pipeline
//! source, cwd/link compound) returns `passthrough`, which the permission
//! layer turns into the ordinary baseline ask. A command this module refuses
//! to classify can therefore only be *less* likely to auto-allow than one it
//! classifies.

use serde_json::Value;

use crate::tools::powershell_readonly_validation::{
    PIPELINE_TAIL_CMDLETS, is_cwd_changing_cmdlet, is_safe_output_command, resolve_to_canonical,
};
use crate::tools::{BashInput, PermissionBehavior, PermissionDecisionReason, PermissionResult};

/// `ACCEPT_EDITS_ALLOWED_CMDLETS` (`modeValidation.ts:33-38`).
const ACCEPT_EDITS_ALLOWED_CMDLETS: &[&str] =
    &["set-content", "add-content", "remove-item", "clear-content"];

/// `LINK_ITEM_TYPES` (`modeValidation.ts:56`).
const LINK_ITEM_TYPES: &[&str] = &["symboliclink", "junction", "hardlink"];

/// `PS_TOKENIZER_DASH_CHARS` (`parser.ts:1627`).
const PS_TOKENIZER_DASH_CHARS: [char; 4] = ['-', '\u{2013}', '\u{2014}', '\u{2015}'];

/// `deriveSecurityFlags` (`parser.ts:1728`).
#[derive(Clone, Copy, Debug, Default)]
struct SecurityFlags {
    has_sub_expressions: bool,
    has_script_blocks: bool,
    has_splatting: bool,
    has_expandable_strings: bool,
    has_member_invocations: bool,
    has_assignments: bool,
    has_stop_parsing: bool,
}

impl SecurityFlags {
    fn any(self) -> bool {
        self.has_sub_expressions
            || self.has_script_blocks
            || self.has_member_invocations
            || self.has_splatting
            || self.has_assignments
            || self.has_stop_parsing
            || self.has_expandable_strings
    }
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn arg_at(args: &[Value], index: usize) -> &str {
    args.get(index).and_then(Value::as_str).unwrap_or("")
}

/// `getPipelineSegments` (`parser.ts:1690`) is `parsed.statements`.
fn get_pipeline_segments(parsed: &Value) -> &[Value] {
    array(parsed, "statements")
}

/// `deriveSecurityFlags` (`parser.ts:1728`) over the serialised AST.
fn derive_security_flags(parsed: &Value) -> SecurityFlags {
    let mut flags = SecurityFlags {
        has_stop_parsing: flag(parsed, "hasStopParsing"),
        ..SecurityFlags::default()
    };

    fn check_elements(command: &Value, flags: &mut SecurityFlags) {
        let Some(element_types) = command.get("elementTypes").and_then(Value::as_array) else {
            return;
        };
        for element_type in element_types {
            match element_type.as_str() {
                Some("ScriptBlock") => flags.has_script_blocks = true,
                Some("SubExpression") => flags.has_sub_expressions = true,
                Some("ExpandableString") => flags.has_expandable_strings = true,
                Some("MemberInvocation") => flags.has_member_invocations = true,
                _ => {}
            }
        }
    }

    for statement in array(parsed, "statements") {
        if text(statement, "statementType") == "AssignmentStatementAst" {
            flags.has_assignments = true;
        }
        for command in array(statement, "commands") {
            check_elements(command, &mut flags);
        }
        for command in array(statement, "nestedCommands") {
            check_elements(command, &mut flags);
        }
        if let Some(patterns) = statement.get("securityPatterns") {
            if flag(patterns, "hasMemberInvocations") {
                flags.has_member_invocations = true;
            }
            if flag(patterns, "hasSubExpressions") {
                flags.has_sub_expressions = true;
            }
            if flag(patterns, "hasExpandableStrings") {
                flags.has_expandable_strings = true;
            }
            if flag(patterns, "hasScriptBlocks") {
                flags.has_script_blocks = true;
            }
        }
    }

    for variable in array(parsed, "variables") {
        if flag(variable, "isSplatted") {
            flags.has_splatting = true;
            break;
        }
    }

    flags
}

/// `/[$(@{[]/` — the metacharacters that mark a non-static argument extent.
fn has_leak_marker(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(c, '$' | '(' | '@' | '{' | '['))
}

/// `argLeaksValue` (`readOnlyValidation.ts:76-115`), plus the inline copy in
/// `isAllowlistedCommand` (`:1392-1424`) through `missing_types_is_leak`.
fn arg_leaks_value(command: &Value, missing_types_is_leak: bool) -> bool {
    let Some(element_types) = command.get("elementTypes").and_then(Value::as_array) else {
        return missing_types_is_leak;
    };
    let args = array(command, "args");
    for offset in 1..element_types.len() {
        let element_type = element_types[offset].as_str().unwrap_or("");
        let arg = arg_at(args, offset - 1);
        if element_type != "StringConstant" && element_type != "Parameter" {
            // ArrayLiteralAst (`Select-Object Name, Id`) also maps to 'Other';
            // a bare comma-list has no metachar and is not a leak.
            if !has_leak_marker(arg) {
                continue;
            }
            return true;
        }
        if element_type == "Parameter" {
            let children = command
                .get("children")
                .and_then(Value::as_array)
                .and_then(|children| children.get(offset - 1))
                .and_then(Value::as_array);
            match children {
                // `-Name:('payload' > file)` is a ParenExpressionAst child.
                Some(children) => {
                    if children
                        .iter()
                        .any(|child| text(child, "type") != "StringConstant")
                    {
                        return true;
                    }
                }
                // Fallback for parsers that do not populate `children`.
                None => {
                    if let Some(colon) = arg.find(':')
                        && colon > 0
                        && has_leak_marker(&arg[colon + 1..])
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// `isAllowlistedPipelineTail` (`readOnlyValidation.ts:1052-1061`) for the 11
/// migrated transformer cmdlets: name in the tail set, non-path `nameType`,
/// and `isAllowlistedCommand`'s fail-closed argument whitelist. All entries
/// are `allowAllFlags`, so there is no flag table to consult.
fn is_allowlisted_pipeline_tail(command: &Value) -> bool {
    let canonical = resolve_to_canonical(text(command, "name"));
    if !PIPELINE_TAIL_CMDLETS.contains(&canonical.as_str()) {
        return false;
    }
    // `isAllowlistedCommand` rejects `nameType: 'application'` (unless the raw
    // first token is `where.exe`, which can never be a tail cmdlet).
    if text(command, "nameType") == "application" {
        return false;
    }
    // elementTypes undefined ⇒ fail-closed (`readOnlyValidation.ts:1375`).
    let Some(element_types) = command.get("elementTypes").and_then(Value::as_array) else {
        return false;
    };
    let args = array(command, "args");
    for offset in 1..element_types.len() {
        let element_type = element_types[offset].as_str().unwrap_or("");
        let arg = arg_at(args, offset - 1);
        if element_type != "StringConstant" && element_type != "Parameter" {
            if !has_leak_marker(arg) {
                continue;
            }
            return false;
        }
        if element_type == "Parameter" {
            let children = command
                .get("children")
                .and_then(Value::as_array)
                .and_then(|children| children.get(offset - 1))
                .and_then(Value::as_array);
            match children {
                Some(children) => {
                    if children
                        .iter()
                        .any(|child| text(child, "type") != "StringConstant")
                    {
                        return false;
                    }
                }
                None => {
                    if let Some(colon) = arg.find(':')
                        && colon > 0
                        && has_leak_marker(&arg[colon + 1..])
                    {
                        return false;
                    }
                }
            }
        }
    }
    true
}

/// `isAcceptEditsAllowedCmdlet` (`modeValidation.ts:40-47`) — alias-aware.
fn is_accept_edits_allowed_cmdlet(name: &str) -> bool {
    let canonical = resolve_to_canonical(name);
    ACCEPT_EDITS_ALLOWED_CMDLETS.contains(&canonical.as_str())
}

/// `isItemTypeParamAbbrev` (`modeValidation.ts:64-69`).
fn is_item_type_param_abbrev(param: &str) -> bool {
    let length = param.chars().count();
    (length >= 3 && "-itemtype".starts_with(param)) || (length >= 3 && "-type".starts_with(param))
}

/// `isSymlinkCreatingCommand` (`modeValidation.ts:82-117`) — `New-Item
/// -ItemType SymbolicLink|Junction|HardLink` poisons later path resolution.
fn is_symlink_creating_command(command: &Value) -> bool {
    let canonical = resolve_to_canonical(text(command, "name"));
    if canonical != "new-item" {
        return false;
    }
    let args = array(command, "args");
    let mut index = 0usize;
    while index < args.len() {
        let raw = arg_at(args, index);
        if raw.is_empty() {
            index += 1;
            continue;
        }
        // PS 5.1 accepts `/` as a parameter prefix; U+2013/2014/2015 are
        // tokenizer dashes.
        let mut chars = raw.chars();
        let first = chars.next().unwrap_or(' ');
        let normalized = if PS_TOKENIZER_DASH_CHARS.contains(&first) || first == '/' {
            format!("-{}", chars.as_str())
        } else {
            raw.to_owned()
        };
        let lower = normalized.to_lowercase();
        // Split a colon-bound value: `-it:SymbolicLink`.
        let colon_index = lower
            .char_indices()
            .skip(1)
            .find(|(_, ch)| *ch == ':')
            .map(|(index, _)| index);
        let param_raw = match colon_index {
            Some(index) => &lower[..index],
            None => lower.as_str(),
        };
        let param = param_raw.replace('`', "");
        if !is_item_type_param_abbrev(&param) {
            index += 1;
            continue;
        }
        let raw_value = match colon_index {
            Some(index) => lower[index + 1..].to_owned(),
            None => args
                .get(index + 1)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase(),
        };
        // Backticks survive in the raw extent; strip them and any surrounding
        // quotes (`-it:'SymbolicLink'`).
        let mut value = raw_value.replace('`', "");
        if let Some(stripped) = value.strip_prefix('\'').or_else(|| value.strip_prefix('"')) {
            value = stripped.to_owned();
        }
        if let Some(stripped) = value.strip_suffix('\'').or_else(|| value.strip_suffix('"')) {
            value = stripped.to_owned();
        }
        if LINK_ITEM_TYPES.contains(&value.as_str()) {
            return true;
        }
        index += 1;
    }
    false
}

fn passthrough(message: &str) -> PermissionResult {
    PermissionResult::passthrough(message)
}

/// `checkPermissionMode` (`modeValidation.ts:132`).
pub(crate) fn check_permission_mode(
    command: &str,
    parsed: &Value,
    mode: &str,
    platform_windows: bool,
) -> PermissionResult {
    // Skip bypass and dontAsk modes (handled in the main permission flow).
    if mode == "bypassPermissions" || mode == "dontAsk" {
        return passthrough("Mode is handled in main permission flow");
    }
    if mode != "acceptEdits" {
        return passthrough("No mode-specific validation required");
    }
    if !flag(parsed, "valid") {
        return passthrough("Cannot validate mode for unparsed command");
    }

    // SECURITY: subexpressions, script blocks, member invocations, splatting,
    // assignments, stop-parsing and expandable strings can smuggle arbitrary
    // code through acceptEdits.
    if derive_security_flags(parsed).any() {
        return passthrough(
            "Command contains subexpressions, script blocks, or member invocations that require approval",
        );
    }

    let segments = get_pipeline_segments(parsed);
    if segments.is_empty() {
        return passthrough("No commands found to validate for acceptEdits mode");
    }

    // SECURITY: compound cwd-desync / link-create guards (BashTool parity).
    let total_commands: usize = segments
        .iter()
        .map(|segment| array(segment, "commands").len())
        .sum();
    if total_commands > 1 {
        let mut has_cd_command = false;
        let mut has_symlink_create = false;
        let mut has_write_command = false;
        for segment in segments {
            for command in array(segment, "commands") {
                if text(command, "elementType") != "CommandAst" {
                    continue;
                }
                let name = text(command, "name");
                if is_cwd_changing_cmdlet(name, platform_windows) {
                    has_cd_command = true;
                }
                if is_symlink_creating_command(command) {
                    has_symlink_create = true;
                }
                if is_accept_edits_allowed_cmdlet(name) {
                    has_write_command = true;
                }
            }
        }
        if has_cd_command && has_write_command {
            return passthrough(
                "Compound command contains a directory-changing command (Set-Location/Push-Location/Pop-Location) with a write operation — cannot auto-allow because path validation uses stale cwd",
            );
        }
        if has_symlink_create {
            return passthrough(
                "Compound command creates a filesystem link (New-Item -ItemType SymbolicLink/Junction/HardLink) — cannot auto-allow because path validation cannot follow just-created links",
            );
        }
    }

    for segment in segments {
        for command in array(segment, "commands") {
            if text(command, "elementType") != "CommandAst" {
                // Load-bearing for expression pipeline sources, control-flow
                // synthetics and non-PipelineAst redirection coverage.
                return passthrough(&format!(
                    "Pipeline contains expression source ({}) that cannot be statically validated",
                    text(command, "elementType")
                ));
            }
            let name = text(command, "name");
            // nameType is computed from the raw, pre-stripModulePrefix name.
            if text(command, "nameType") == "application" {
                return passthrough(&format!(
                    "Command '{name}' resolved from a path-like name and requires approval"
                ));
            }
            // elementTypes whitelist: bare Variable/Other elements have
            // runtime-determined values that checkPathConstraints would
            // resolve as literal cwd-relative paths.
            if let Some(element_types) = command.get("elementTypes").and_then(Value::as_array) {
                let args = array(command, "args");
                for offset in 1..element_types.len() {
                    let element_type = element_types[offset].as_str().unwrap_or("");
                    if element_type != "StringConstant" && element_type != "Parameter" {
                        return passthrough(&format!(
                            "Command argument has unvalidatable type ({element_type}) — variable paths cannot be statically resolved"
                        ));
                    }
                    if element_type == "Parameter" {
                        let arg = arg_at(args, offset - 1);
                        if let Some(colon) = arg.find(':')
                            && colon > 0
                            && has_leak_marker(&arg[colon + 1..])
                        {
                            return passthrough(
                                "Colon-bound parameter contains an expression that cannot be statically validated",
                            );
                        }
                    }
                }
            }
            // Safe output cmdlets and allowlisted tail transformers do not
            // change the semantics of the preceding command.
            if is_safe_output_command(name) || is_allowlisted_pipeline_tail(command) {
                continue;
            }
            if !is_accept_edits_allowed_cmdlet(name) {
                return passthrough(&format!(
                    "No mode-specific handling for '{name}' in acceptEdits mode"
                ));
            }
            if arg_leaks_value(command, false) {
                return passthrough(&format!(
                    "Arguments in '{name}' cannot be statically validated in acceptEdits mode"
                ));
            }
        }

        // Nested commands from control flow statements.
        for command in array(segment, "nestedCommands") {
            if text(command, "elementType") != "CommandAst" {
                return passthrough(&format!(
                    "Nested expression element ({}) cannot be statically validated",
                    text(command, "elementType")
                ));
            }
            let name = text(command, "name");
            if text(command, "nameType") == "application" {
                return passthrough(&format!(
                    "Nested command '{name}' resolved from a path-like name and requires approval"
                ));
            }
            if is_safe_output_command(name) || is_allowlisted_pipeline_tail(command) {
                continue;
            }
            if !is_accept_edits_allowed_cmdlet(name) {
                return passthrough(&format!(
                    "No mode-specific handling for '{name}' in acceptEdits mode"
                ));
            }
            if arg_leaks_value(command, false) {
                return passthrough(&format!(
                    "Arguments in nested '{name}' cannot be statically validated in acceptEdits mode"
                ));
            }
        }
    }

    // All commands are filesystem-modifying cmdlets — auto-allow.
    PermissionResult {
        behavior: PermissionBehavior::Allow,
        message: None,
        decision_reason: Some(PermissionDecisionReason::Mode {
            mode: "acceptEdits".to_owned(),
        }),
        suggestions: None,
        updated_input: Some(BashInput::from_command(command)),
        blocked_path: None,
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(name: &str, args: &[&str], element_types: Option<&[&str]>) -> Value {
        let mut types = vec![Value::String("StringConstant".to_owned())];
        for (index, arg) in args.iter().enumerate() {
            let element_type = element_types
                .and_then(|types| types.get(index))
                .copied()
                .unwrap_or(if arg.starts_with('-') && arg.len() > 1 {
                    "Parameter"
                } else {
                    "StringConstant"
                });
            types.push(Value::String(element_type.to_owned()));
        }
        serde_json::json!({
            "name": name,
            "nameType": "command",
            "elementType": "CommandAst",
            "args": args,
            "text": std::iter::once(name).chain(args.iter().copied()).collect::<Vec<_>>().join(" "),
            "elementTypes": types,
        })
    }

    fn expr_cmd(text: &str) -> Value {
        serde_json::json!({
            "name": text,
            "nameType": "unknown",
            "elementType": "CommandExpressionAst",
            "args": [],
            "text": text,
            "elementTypes": ["Other"],
        })
    }

    fn statement(commands: Vec<Value>) -> Value {
        let text = commands
            .iter()
            .map(|command| text(command, "text").to_owned())
            .collect::<Vec<_>>()
            .join(" | ");
        serde_json::json!({
            "statementType": "PipelineAst",
            "commands": commands,
            "redirections": [],
            "text": text,
            "securityPatterns": {},
        })
    }

    fn parsed(statements: Vec<Value>) -> Value {
        serde_json::json!({
            "valid": true,
            "errors": [],
            "statements": statements,
            "variables": [],
            "hasStopParsing": false,
            "originalCommand": "",
        })
    }

    /// Captured legacy `checkPermissionMode` decisions (r126 probe under bun
    /// 1.4.0). `allow` rows additionally assert the mode reason and the
    /// echoed input; `passthrough` rows assert the exact message.
    #[test]
    fn legacy_mode_decisions_replay() {
        struct Case {
            label: &'static str,
            command: &'static str,
            parsed: Value,
            mode: &'static str,
            allow: bool,
            message: &'static str,
        }

        let write = || {
            parsed(vec![statement(vec![cmd(
                "Set-Content",
                &["out.txt", "hi"],
                None,
            )])])
        };
        let cases = vec![
            Case {
                label: "mode-default-write",
                command: "Set-Content out.txt hi",
                parsed: write(),
                mode: "default",
                allow: false,
                message: "No mode-specific validation required",
            },
            Case {
                label: "mode-acceptedits-write",
                command: "Set-Content out.txt hi",
                parsed: write(),
                mode: "acceptEdits",
                allow: true,
                message: "",
            },
            Case {
                label: "mode-acceptedits-rm-alias",
                command: "rm ./x",
                parsed: parsed(vec![statement(vec![cmd("rm", &["./x"], None)])]),
                mode: "acceptEdits",
                allow: true,
                message: "",
            },
            Case {
                label: "mode-acceptedits-read",
                command: "Get-Content notes.txt",
                parsed: parsed(vec![statement(vec![cmd(
                    "Get-Content",
                    &["notes.txt"],
                    None,
                )])]),
                mode: "acceptEdits",
                allow: false,
                message: "No mode-specific handling for 'Get-Content' in acceptEdits mode",
            },
            Case {
                label: "mode-acceptedits-new-item",
                command: "New-Item ./x",
                parsed: parsed(vec![statement(vec![cmd("New-Item", &["./x"], None)])]),
                mode: "acceptEdits",
                allow: false,
                message: "No mode-specific handling for 'New-Item' in acceptEdits mode",
            },
            Case {
                label: "mode-bypass",
                command: "Set-Content out.txt hi",
                parsed: write(),
                mode: "bypassPermissions",
                allow: false,
                message: "Mode is handled in main permission flow",
            },
            Case {
                label: "mode-dontask",
                command: "Set-Content out.txt hi",
                parsed: write(),
                mode: "dontAsk",
                allow: false,
                message: "Mode is handled in main permission flow",
            },
            Case {
                label: "mode-acceptedits-variable",
                command: "Set-Content $env:X hi",
                parsed: parsed(vec![statement(vec![cmd(
                    "Set-Content",
                    &["$env:X", "hi"],
                    Some(&["Variable", "StringConstant"]),
                )])]),
                mode: "acceptEdits",
                allow: false,
                message: "Command argument has unvalidatable type (Variable) — variable paths cannot be statically resolved",
            },
            Case {
                label: "mode-acceptedits-cd-compound",
                command: "Set-Location ./sub; Set-Content ./x hi",
                parsed: parsed(vec![
                    statement(vec![cmd("Set-Location", &["./sub"], None)]),
                    statement(vec![cmd("Set-Content", &["./x", "hi"], None)]),
                ]),
                mode: "acceptEdits",
                allow: false,
                message: "Compound command contains a directory-changing command (Set-Location/Push-Location/Pop-Location) with a write operation — cannot auto-allow because path validation uses stale cwd",
            },
            Case {
                label: "mode-acceptedits-symlink-compound",
                command: "New-Item -ItemType SymbolicLink -Path ./link; Get-Content ./link/x",
                parsed: parsed(vec![
                    statement(vec![cmd(
                        "New-Item",
                        &["-ItemType", "SymbolicLink", "-Path", "./link"],
                        None,
                    )]),
                    statement(vec![cmd("Get-Content", &["./link/x"], None)]),
                ]),
                mode: "acceptEdits",
                allow: false,
                message: "Compound command creates a filesystem link (New-Item -ItemType SymbolicLink/Junction/HardLink) — cannot auto-allow because path validation cannot follow just-created links",
            },
            Case {
                label: "mode-acceptedits-expression-pipeline",
                command: "'x' | Set-Content ./y",
                parsed: parsed(vec![statement(vec![
                    expr_cmd("'x'"),
                    cmd("Set-Content", &["./y"], None),
                ])]),
                mode: "acceptEdits",
                allow: false,
                message: "Pipeline contains expression source (CommandExpressionAst) that cannot be statically validated",
            },
            Case {
                label: "mode-acceptedits-out-null",
                command: "Set-Content ./x hi | Out-Null",
                parsed: parsed(vec![statement(vec![
                    cmd("Set-Content", &["./x", "hi"], None),
                    cmd("Out-Null", &[], None),
                ])]),
                mode: "acceptEdits",
                allow: true,
                message: "",
            },
            Case {
                label: "mode-acceptedits-application",
                command: "scripts\\Set-Content ./x hi",
                parsed: serde_json::json!({
                    "valid": true,
                    "errors": [],
                    "statements": [{
                        "statementType": "PipelineAst",
                        "commands": [{
                            "name": "scripts\\Set-Content",
                            "nameType": "application",
                            "elementType": "CommandAst",
                            "args": ["./x", "hi"],
                            "text": "scripts\\Set-Content ./x hi",
                            "elementTypes": ["StringConstant", "StringConstant", "StringConstant"],
                        }],
                        "redirections": [],
                        "text": "scripts\\Set-Content ./x hi",
                        "securityPatterns": {},
                    }],
                    "variables": [],
                    "hasStopParsing": false,
                    "originalCommand": "",
                }),
                mode: "acceptEdits",
                allow: false,
                message: "Command 'scripts\\Set-Content' resolved from a path-like name and requires approval",
            },
            Case {
                label: "mode-acceptedits-remove-item-cwd",
                command: "Remove-Item ./x",
                parsed: parsed(vec![statement(vec![cmd("Remove-Item", &["./x"], None)])]),
                mode: "acceptEdits",
                allow: true,
                message: "",
            },
        ];

        for case in &cases {
            let result = check_permission_mode(case.command, &case.parsed, case.mode, true);
            if case.allow {
                assert_eq!(result.behavior, PermissionBehavior::Allow, "{}", case.label);
                assert_eq!(
                    result.decision_reason,
                    Some(PermissionDecisionReason::Mode {
                        mode: "acceptEdits".to_owned()
                    }),
                    "{}",
                    case.label
                );
                assert_eq!(
                    result.updated_input,
                    Some(BashInput::from_command(case.command)),
                    "{}",
                    case.label
                );
            } else {
                assert_eq!(
                    result.behavior,
                    PermissionBehavior::Passthrough,
                    "{}",
                    case.label
                );
                assert_eq!(
                    result.message.as_deref(),
                    Some(case.message),
                    "{}",
                    case.label
                );
            }
        }
    }

    #[test]
    fn symlink_item_types_are_detected_through_abbreviations_and_dashes() {
        for args in [
            vec!["-ItemType", "SymbolicLink"],
            vec!["-it", "junction"],
            vec!["-IT:HardLink"],
            vec!["–Type", "SymbolicLink"],
            vec!["/Type", "SymbolicLink"],
            vec!["-Item`Type", "SymbolicLink"],
            vec!["-it:'SymbolicLink'"],
        ] {
            assert!(
                is_symlink_creating_command(&cmd("New-Item", &args, None)),
                "{args:?}"
            );
        }
        for args in [vec!["-ItemType", "Directory"], vec!["-Path", "./x"], vec![]] {
            assert!(
                !is_symlink_creating_command(&cmd("New-Item", &args, None)),
                "{args:?}"
            );
        }
        assert!(!is_symlink_creating_command(&cmd(
            "Get-Item",
            &["-it", "symboliclink"],
            None
        )));
    }

    #[test]
    fn pipeline_tail_validation_fails_closed_on_untrusted_arguments() {
        assert!(is_allowlisted_pipeline_tail(&cmd(
            "Format-Table",
            &["-AutoSize"],
            None
        )));
        assert!(is_allowlisted_pipeline_tail(&cmd("ft", &["Name"], None)));
        assert!(!is_allowlisted_pipeline_tail(&cmd(
            "Format-Table",
            &["-InputObject", "$env:SECRET"],
            Some(&["Parameter", "Variable"]),
        )));
        // Missing elementTypes is a rejection, not a pass.
        assert!(!is_allowlisted_pipeline_tail(&serde_json::json!({
            "name": "Format-Table",
            "nameType": "command",
            "elementType": "CommandAst",
            "args": [],
            "text": "Format-Table",
        })));
        // A path-like name never reaches the tail shortcut.
        assert!(!is_allowlisted_pipeline_tail(&serde_json::json!({
            "name": "Format-Table",
            "nameType": "application",
            "elementType": "CommandAst",
            "args": [],
            "text": "scripts\\Format-Table",
            "elementTypes": ["StringConstant"],
        })));
    }

    #[test]
    fn security_flags_block_accept_edits() {
        let cases = [
            serde_json::json!({"hasStopParsing": true}),
            serde_json::json!({
                "statements": [{
                    "statementType": "PipelineAst",
                    "commands": [{"name": "Set-Content", "nameType": "command", "elementType": "CommandAst", "args": [], "text": "", "elementTypes": ["StringConstant", "SubExpression"]}],
                    "redirections": [],
                    "text": "",
                    "securityPatterns": {},
                }],
            }),
            serde_json::json!({
                "statements": [{
                    "statementType": "AssignmentStatementAst",
                    "commands": [{"name": "Set-Content", "nameType": "command", "elementType": "CommandAst", "args": ["./x"], "text": "", "elementTypes": ["StringConstant", "StringConstant"]}],
                    "redirections": [],
                    "text": "",
                    "securityPatterns": {},
                }],
            }),
            serde_json::json!({
                "statements": [{
                    "statementType": "PipelineAst",
                    "commands": [{"name": "Set-Content", "nameType": "command", "elementType": "CommandAst", "args": ["./x"], "text": "", "elementTypes": ["StringConstant", "StringConstant"]}],
                    "redirections": [],
                    "text": "",
                    "securityPatterns": {"hasScriptBlocks": true},
                }],
            }),
        ];
        for mut case in cases {
            case["valid"] = Value::Bool(true);
            let result = check_permission_mode("Set-Content ./x", &case, "acceptEdits", true);
            assert_eq!(result.behavior, PermissionBehavior::Passthrough);
            assert_eq!(
                result.message.as_deref(),
                Some(
                    "Command contains subexpressions, script blocks, or member invocations that require approval"
                )
            );
        }
    }
}
