//! The nine result formatters of `src/tools/LSPTool/formatters.ts`.
//!
//! Every string here is the legacy template, including the long
//! "No definition found. This may occur if…" fallbacks, because those texts are
//! what the model reads. The helpers mirror the file's private functions:
//! [`format_uri`] is `formatUri`, [`group_by_file`] is `groupByFile`,
//! [`format_location`] is `formatLocation`, [`symbol_kind_to_string`] is
//! `symbolKindToString` and [`extract_markup_text`] is `extractMarkupText`.
//!
//! Results arrive as raw JSON-RPC `result` values, so the shapes are read
//! dynamically rather than typed: legacy casts `result as Location[]` and trusts
//! the server, and a malformed server response has to degrade the same way here.

use serde_json::Value;

/// `formatUri` (`formatters.ts:24-72`).
///
/// Strip `file://`, drop the leading slash of a Windows drive path, decode
/// percent-escapes (keeping the raw text when they are malformed), then prefer
/// `relative(cwd, path)` — but only when that is **shorter** *and* does not start
/// with `../../`. Separators are always normalized to `/` for display. An
/// absent/empty URI yields `<unknown location>`, the marker legacy uses for a
/// malformed server response.
pub fn format_uri(uri: Option<&str>, cwd: Option<&str>) -> String {
    let Some(uri) = uri.filter(|value| !value.is_empty()) else {
        return "<unknown location>".to_string();
    };
    let mut path = match uri.strip_prefix("file://") {
        Some(rest) => rest.to_string(),
        None => uri.to_string(),
    };
    if path.starts_with('/')
        && path
            .get(1..2)
            .is_some_and(|drive| drive.starts_with(char::is_alphabetic))
        && path.get(2..3) == Some(":")
    {
        path.remove(0);
    }
    let mut path = decode_uri_component(&path);
    if let Some(cwd) = cwd.filter(|value| !value.is_empty()) {
        let relative = relative_path(cwd, &path).replace('\\', "/");
        if relative.len() < path.len() && !relative.starts_with("../../") {
            return relative;
        }
    }
    path = path.replace('\\', "/");
    path
}

/// `decodeURIComponent`, which throws on a malformed escape; the caller keeps the
/// original text in that case (`formatters.ts:44-55`).
fn decode_uri_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len()
                || !bytes[index + 1].is_ascii_hexdigit()
                || !bytes[index + 2].is_ascii_hexdigit()
            {
                // `URIError: URI malformed` → the caller's catch branch.
                return input.to_string();
            }
            match u8::from_str_radix(&input[index + 1..index + 3], 16) {
                Ok(value) => {
                    out.push(value);
                    index += 3;
                    continue;
                }
                Err(_) => return input.to_string(),
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `path.relative(from, to)` for the display path.
///
/// Node's win32 flavour compares case-insensitively and emits `\` separators;
/// the posix flavour is case-sensitive with `/`. The flavour is inferred from the
/// inputs (a `\` or a drive letter can only mean win32), which the legacy call
/// site — `relative(cwd, filePath)`, both already absolute — always has available.
///
/// **Two paths on different roots are not related at all**: `path.win32.relative`
/// returns `resolve(to)` unchanged rather than walking up past the drive, and a
/// probe confirmed it (`relative('E:\\agent\\…', 'C:\\Windows\\notepad.exe')`
/// printed `C:\Windows\notepad.exe`, 22 chars — the same length as the input,
/// which is what makes `formatUri`'s `relative.length < filePath.length` test
/// fall through to the absolute form).
pub fn relative_path(from: &str, to: &str) -> String {
    let windows = looks_like_windows_path(from) || looks_like_windows_path(to);
    if windows {
        if let (Some(from_root), Some(to_root)) = (windows_root(from), windows_root(to)) {
            if !from_root.eq_ignore_ascii_case(&to_root) {
                return to.to_string();
            }
        }
    }
    // Two parallel views: `parts` keeps the original text for output, `keys` is
    // the case-folded form used only for comparison. Folding the output as well
    // would rewrite the file's real name into lowercase.
    let split = |path: &str| -> (Vec<String>, Vec<String>) {
        let parts: Vec<String> = path
            .split(['/', '\\'])
            .filter(|part| !part.is_empty() && *part != ".")
            .map(|part| part.to_string())
            .collect();
        let keys = parts
            .iter()
            .map(|part| {
                if windows {
                    part.to_lowercase()
                } else {
                    part.clone()
                }
            })
            .collect();
        (parts, keys)
    };
    let (from_parts, from_keys) = split(from);
    let (to_parts, to_keys) = split(to);
    let mut shared = 0;
    while shared < from_keys.len() && shared < to_keys.len() && from_keys[shared] == to_keys[shared]
    {
        shared += 1;
    }
    let mut parts: Vec<&str> = Vec::new();
    for _ in shared..from_parts.len() {
        parts.push("..");
    }
    let tail: Vec<&str> = to_parts[shared..].iter().map(String::as_str).collect();
    parts.extend(tail);
    // Measured: `path.relative(p, p)` is the empty string, not `.` (both flavours).
    if parts.is_empty() {
        return String::new();
    }
    parts.join(if windows { "\\" } else { "/" })
}

/// The root of a Windows path: `C:\` for a drive, `\\server\share\` for UNC.
/// `None` means the path is relative, so no root comparison applies.
fn windows_root(path: &str) -> Option<String> {
    if path.starts_with("\\\\") || path.starts_with("//") {
        let parts: Vec<&str> = path
            .trim_start_matches(['\\', '/'])
            .split(['\\', '/'])
            .filter(|part| !part.is_empty())
            .take(2)
            .collect();
        return match parts.len() {
            0 => None,
            1 => Some(format!("\\\\{}\\", parts[0])),
            _ => Some(format!("\\\\{}\\{}\\", parts[0], parts[1])),
        };
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Some(format!("{}:\\", char::from(bytes[0])).to_ascii_lowercase());
    }
    None
}

fn looks_like_windows_path(path: &str) -> bool {
    path.contains('\\') || path.as_bytes().get(1).is_some_and(|byte| *byte == b':')
}

/// `groupByFile` (`:78-94`): group items by their **display** path, keeping the
/// `Map` insertion order. `items` are (uri, item) pairs so the caller decides
/// where each item's URI lives (`uri` for a `Location`, `location.uri` for a
/// `SymbolInformation`).
pub fn group_by_file<T: Clone>(items: &[(String, T)], cwd: Option<&str>) -> Vec<(String, Vec<T>)> {
    // A Vec of (key, bucket) preserves the insertion order a JS `Map` would, so
    // the output sections follow first-seen order.
    let mut groups: Vec<(String, Vec<T>)> = Vec::new();
    for (uri, item) in items {
        let key = format_uri(Some(uri.as_str()), cwd);
        match groups.iter_mut().find(|(name, _)| *name == key) {
            Some((_, bucket)) => bucket.push(item.clone()),
            None => groups.push((key, vec![item.clone()])),
        }
    }
    groups
}

/// `formatLocation` (`:99-104`): `path:line:character`, both 1-based.
pub fn format_location(location: &Value, cwd: Option<&str>) -> String {
    let uri = location.get("uri").and_then(Value::as_str);
    let (line, character) = range_start(location);
    format!("{}:{}:{}", format_uri(uri, cwd), line, character)
}

/// `(start.line + 1, start.character + 1)` read from an LSP `Range` object.
fn start_of_range(range: &Value) -> (i64, i64) {
    let start = range.get("start");
    (
        start
            .and_then(|value| value.get("line"))
            .and_then(Value::as_i64)
            .map(|line| line + 1)
            .unwrap_or(0),
        start
            .and_then(|value| value.get("character"))
            .and_then(Value::as_i64)
            .map(|character| character + 1)
            .unwrap_or(0),
    )
}

/// The 1-based start of `value.range`. A missing range reads as `0:0`; legacy
/// only reaches that on a malformed server response, where its own arithmetic
/// would have produced `NaN`, so the port keeps a defined value instead.
fn range_start(value: &Value) -> (i64, i64) {
    match value.get("range") {
        Some(range) if !range.is_null() => start_of_range(range),
        _ => (0, 0),
    }
}

/// `locationLinkToLocation` (`:109-114`).
fn location_link_to_location(link: &Value) -> Value {
    let range = link
        .get("targetSelectionRange")
        .filter(|value| !value.is_null())
        .or_else(|| link.get("targetRange"))
        .cloned()
        .unwrap_or(Value::Null);
    serde_json::json!({
        "uri": link.get("targetUri").cloned().unwrap_or(Value::Null),
        "range": range,
    })
}

fn is_location_link(item: &Value) -> bool {
    item.get("targetUri").is_some()
}

const NO_DEFINITION: &str = "No definition found. This may occur if the cursor is not on a symbol, or if the definition is in an external library not indexed by the LSP server.";
const NO_REFERENCES: &str = "No references found. This may occur if the symbol has no usages, or if the LSP server has not fully indexed the workspace.";
const NO_HOVER: &str = "No hover information available. This may occur if the cursor is not on a symbol, or if the LSP server has not fully indexed the file.";
const NO_DOCUMENT_SYMBOLS: &str = "No symbols found in document. This may occur if the file is empty, not supported by the LSP server, or if the server has not fully indexed the file.";
const NO_WORKSPACE_SYMBOLS: &str = "No symbols found in workspace. This may occur if the workspace is empty, or if the LSP server has not finished indexing the project.";

/// `formatGoToDefinitionResult` (`:127-169`). A single object, an array, or
/// `null` are all valid `textDocument/definition` results, and an array may mix
/// `Location`s with `LocationLink`s.
pub fn format_go_to_definition_result(result: &Value, cwd: Option<&str>) -> String {
    let valid = valid_locations(result);
    if valid.is_empty() {
        return NO_DEFINITION.to_string();
    }
    if valid.len() == 1 {
        return format!("Defined in {}", format_location(&valid[0], cwd));
    }
    let list = valid
        .iter()
        .map(|location| format!("  {}", format_location(location, cwd)))
        .collect::<Vec<_>>()
        .join("\n");
    format!("Found {} definitions:\n{list}", valid.len())
}

/// Expand a definition/implementation result into `Location` form and drop the
/// entries with no URI, which is what both `formatResult` and the formatter do.
fn valid_locations(result: &Value) -> Vec<Value> {
    if result.is_null() {
        return Vec::new();
    }
    let raw: Vec<Value> = match result.as_array() {
        Some(items) => items.clone(),
        None => vec![result.clone()],
    };
    raw.into_iter()
        .map(|item| {
            if is_location_link(&item) {
                location_link_to_location(&item)
            } else {
                item
            }
        })
        .filter(|item| item.get("uri").is_some_and(|uri| !uri.is_null()))
        .collect()
}

/// `formatFindReferencesResult` (`:174-218`). One reference prints on its own
/// line; many are grouped by file, each group preceded by a blank line.
pub fn format_find_references_result(result: &Value, cwd: Option<&str>) -> String {
    let Some(items) = result.as_array() else {
        return NO_REFERENCES.to_string();
    };
    let valid: Vec<Value> = items
        .iter()
        .filter(|item| item.get("uri").is_some_and(|uri| !uri.is_null()))
        .cloned()
        .collect();
    if valid.is_empty() {
        return NO_REFERENCES.to_string();
    }
    if valid.len() == 1 {
        return format!("Found 1 reference:\n  {}", format_location(&valid[0], cwd));
    }
    let groups = group_by_file(
        &valid
            .iter()
            .map(|item| {
                (
                    item.get("uri")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    item.clone(),
                )
            })
            .collect::<Vec<_>>(),
        cwd,
    );
    let mut lines = vec![format!(
        "Found {} references across {} files:",
        valid.len(),
        groups.len()
    )];
    for (file, locations) in groups {
        lines.push(format!("\n{file}:"));
        for location in locations {
            let (line, character) = range_start(&location);
            lines.push(format!("  Line {line}:{character}"));
        }
    }
    lines.join("\n")
}

/// `extractMarkupText` (`:223-248`): an array joins with a blank line, a bare
/// string is itself, and both `MarkupContent` and `MarkedString` objects carry
/// `.value`.
pub fn extract_markup_text(contents: &Value) -> String {
    match contents {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => text.clone(),
                other => other
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        object => object
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    }
}

/// `formatHoverResult` (`:253-267`). Note the legacy text says
/// `Hover info at {line}:{character}` with no file, so `cwd` is unused (`_cwd` in
/// the spec).
pub fn format_hover_result(result: &Value, _cwd: Option<&str>) -> String {
    if result.is_null() {
        return NO_HOVER.to_string();
    }
    let content = extract_markup_text(result.get("contents").unwrap_or(&Value::Null));
    match result.get("range") {
        Some(range) if !range.is_null() => {
            let (line, character) = start_of_range(range);
            format!("Hover info at {line}:{character}:\n\n{content}")
        }
        _ => content,
    }
}

/// `symbolKindToString` (`:272-302`) — the 26 LSP `SymbolKind`s, `Unknown`
/// outside the range.
pub fn symbol_kind_to_string(kind: i64) -> &'static str {
    match kind {
        1 => "File",
        2 => "Module",
        3 => "Namespace",
        4 => "Package",
        5 => "Class",
        6 => "Method",
        7 => "Property",
        8 => "Field",
        9 => "Constructor",
        10 => "Enum",
        11 => "Interface",
        12 => "Function",
        13 => "Variable",
        14 => "Constant",
        15 => "String",
        16 => "Number",
        17 => "Boolean",
        18 => "Array",
        19 => "Object",
        20 => "Key",
        21 => "Null",
        22 => "EnumMember",
        23 => "Struct",
        24 => "Event",
        25 => "Operator",
        26 => "TypeParameter",
        _ => "Unknown",
    }
}

/// `formatDocumentSymbolNode` (`:307-333`), recursively.
fn format_document_symbol_node(symbol: &Value, indent: usize) -> Vec<String> {
    let prefix = "  ".repeat(indent);
    let name = symbol.get("name").and_then(Value::as_str).unwrap_or("");
    let kind = symbol_kind_to_string(symbol.get("kind").and_then(Value::as_i64).unwrap_or(0));
    let mut line = format!("{prefix}{name} ({kind})");
    if let Some(detail) = symbol.get("detail").and_then(Value::as_str) {
        if !detail.is_empty() {
            line.push(' ');
            line.push_str(detail);
        }
    }
    let (symbol_line, _) = range_start(symbol);
    line.push_str(&format!(" - Line {symbol_line}"));
    let mut lines = vec![line];
    for child in symbol
        .get("children")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        lines.extend(format_document_symbol_node(child, indent + 1));
    }
    lines
}

/// `formatDocumentSymbolResult` (`:340-366`). LSP allows either the hierarchical
/// `DocumentSymbol[]` or the flat `SymbolInformation[]`; the first element's
/// shape decides, and the flat form delegates to the workspace formatter.
pub fn format_document_symbol_result(result: &Value, cwd: Option<&str>) -> String {
    let Some(symbols) = result.as_array() else {
        return NO_DOCUMENT_SYMBOLS.to_string();
    };
    if symbols.is_empty() {
        return NO_DOCUMENT_SYMBOLS.to_string();
    }
    if symbols[0].get("location").is_some() {
        return format_workspace_symbol_result(result, cwd);
    }
    let mut lines = vec!["Document symbols:".to_string()];
    for symbol in symbols {
        lines.extend(format_document_symbol_node(symbol, 0));
    }
    lines.join("\n")
}

/// `plural(n, word)` (`src/utils/stringUtils.ts`): `n === 1 ? word : word + 's'`.
fn plural(count: usize, word: &str) -> String {
    if count == 1 {
        word.to_string()
    } else {
        format!("{word}s")
    }
}

/// `formatWorkspaceSymbolResult` (`:371-422`).
pub fn format_workspace_symbol_result(result: &Value, cwd: Option<&str>) -> String {
    let empty = || NO_WORKSPACE_SYMBOLS.to_string();
    let Some(symbols) = result.as_array() else {
        return empty();
    };
    let valid: Vec<Value> = symbols
        .iter()
        .filter(|symbol| {
            symbol
                .pointer("/location/uri")
                .is_some_and(|uri| !uri.is_null())
        })
        .cloned()
        .collect();
    if valid.is_empty() {
        return empty();
    }
    let groups = group_by_file(
        &valid
            .iter()
            .map(|symbol| {
                (
                    symbol
                        .pointer("/location/uri")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    symbol.clone(),
                )
            })
            .collect::<Vec<_>>(),
        cwd,
    );
    let mut lines = vec![format!(
        "Found {} {} in workspace:",
        valid.len(),
        plural(valid.len(), "symbol")
    )];
    for (file, file_symbols) in groups {
        lines.push(format!("\n{file}:"));
        for symbol in file_symbols {
            let name = symbol.get("name").and_then(Value::as_str).unwrap_or("");
            let kind =
                symbol_kind_to_string(symbol.get("kind").and_then(Value::as_i64).unwrap_or(0));
            let (line, _) = symbol
                .get("location")
                .map(|location| range_start(location))
                .unwrap_or((0, 0));
            let mut entry = format!("  {name} ({kind}) - Line {line}");
            if let Some(container) = symbol.get("containerName").and_then(Value::as_str) {
                if !container.is_empty() {
                    entry.push_str(&format!(" in {container}"));
                }
            }
            lines.push(entry);
        }
    }
    lines.join("\n")
}

/// `formatCallHierarchyItem` (`:428-449`).
fn format_call_hierarchy_item(item: &Value, cwd: Option<&str>) -> String {
    let name = item.get("name").and_then(Value::as_str).unwrap_or("");
    let kind = symbol_kind_to_string(item.get("kind").and_then(Value::as_i64).unwrap_or(0));
    let uri = item.get("uri").and_then(Value::as_str);
    if uri.is_none() {
        // Malformed data: the location is named as unknown, the rest still prints.
        return format!("{name} ({kind}) - <unknown location>");
    }
    let (line, _) = range_start(item);
    let mut result = format!("{name} ({kind}) - {}:{line}", format_uri(uri, cwd));
    if let Some(detail) = item.get("detail").and_then(Value::as_str) {
        if !detail.is_empty() {
            result.push_str(&format!(" [{detail}]"));
        }
    }
    result
}

/// `formatPrepareCallHierarchyResult` (`:455-472`).
pub fn format_prepare_call_hierarchy_result(result: &Value, cwd: Option<&str>) -> String {
    let Some(items) = result.as_array() else {
        return "No call hierarchy item found at this position".to_string();
    };
    if items.is_empty() {
        return "No call hierarchy item found at this position".to_string();
    }
    if items.len() == 1 {
        return format!(
            "Call hierarchy item: {}",
            format_call_hierarchy_item(&items[0], cwd)
        );
    }
    let mut lines = vec![format!("Found {} call hierarchy items:", items.len())];
    for item in items {
        lines.push(format!("  {}", format_call_hierarchy_item(item, cwd)));
    }
    lines.join("\n")
}

/// The `fromRanges`/`to.fromRanges` call-site list: `line:character` pairs,
/// 1-based, comma-joined (`:520-525`, `:580-585`). Empty or absent yields `None`,
/// which is legacy's `call.fromRanges && length > 0` guard.
fn format_ranges(value: Option<&Value>) -> Option<String> {
    let ranges = value
        .and_then(Value::as_array)
        .filter(|ranges| !ranges.is_empty())?;
    Some(
        ranges
            .iter()
            .map(|range| {
                let (line, character) = start_of_range(range);
                format!("{line}:{character}")
            })
            .collect::<Vec<_>>()
            .join(", "),
    )
}

/// `formatIncomingCallsResult` (`:478-532`).
pub fn format_incoming_calls_result(result: &Value, cwd: Option<&str>) -> String {
    let Some(calls) = result.as_array() else {
        return "No incoming calls found (nothing calls this function)".to_string();
    };
    if calls.is_empty() {
        return "No incoming calls found (nothing calls this function)".to_string();
    }
    let mut lines = vec![format!(
        "Found {} incoming {}:",
        calls.len(),
        plural(calls.len(), "call")
    )];
    // A call with no `from` is skipped (and warned about) upstream, so grouping
    // only sees the ones with a URI.
    let grouped: Vec<(String, Vec<Value>)> = group_by_file(
        &calls
            .iter()
            .filter(|call| call.get("from").is_some_and(|from| !from.is_null()))
            .map(|call| {
                (
                    call.pointer("/from/uri")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    call.clone(),
                )
            })
            .collect::<Vec<_>>(),
        cwd,
    );
    for (file, file_calls) in grouped {
        lines.push(format!("\n{file}:"));
        for call in file_calls {
            let from = call.get("from").cloned().unwrap_or(Value::Null);
            let name = from.get("name").and_then(Value::as_str).unwrap_or("");
            let kind = symbol_kind_to_string(from.get("kind").and_then(Value::as_i64).unwrap_or(0));
            let (line, _) = range_start(&from);
            let mut entry = format!("  {name} ({kind}) - Line {line}");
            if let Some(sites) = format_ranges(call.get("fromRanges")) {
                entry.push_str(&format!(" [calls at: {sites}]"));
            }
            lines.push(entry);
        }
    }
    lines.join("\n")
}

/// `formatOutgoingCallsResult` (`:538-592`).
pub fn format_outgoing_calls_result(result: &Value, cwd: Option<&str>) -> String {
    let Some(calls) = result.as_array() else {
        return "No outgoing calls found (this function calls nothing)".to_string();
    };
    if calls.is_empty() {
        return "No outgoing calls found (this function calls nothing)".to_string();
    }
    let mut lines = vec![format!(
        "Found {} outgoing {}:",
        calls.len(),
        plural(calls.len(), "call")
    )];
    let grouped: Vec<(String, Vec<Value>)> = group_by_file(
        &calls
            .iter()
            .filter(|call| call.get("to").is_some_and(|to| !to.is_null()))
            .map(|call| {
                (
                    call.pointer("/to/uri")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    call.clone(),
                )
            })
            .collect::<Vec<_>>(),
        cwd,
    );
    for (file, file_calls) in grouped {
        lines.push(format!("\n{file}:"));
        for call in file_calls {
            let to = call.get("to").cloned().unwrap_or(Value::Null);
            let name = to.get("name").and_then(Value::as_str).unwrap_or("");
            let kind = symbol_kind_to_string(to.get("kind").and_then(Value::as_i64).unwrap_or(0));
            let (line, _) = range_start(&to);
            let mut entry = format!("  {name} ({kind}) - Line {line}");
            if let Some(sites) = format_ranges(call.get("fromRanges")) {
                entry.push_str(&format!(" [called from: {sites}]"));
            }
            lines.push(entry);
        }
    }
    lines.join("\n")
}
