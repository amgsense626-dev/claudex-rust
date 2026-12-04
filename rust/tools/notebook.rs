
//! NotebookEdit: replace, insert and delete cells in a `.ipynb` file.
//!
//! Ported from `src/tools/NotebookEditTool/NotebookEditTool.ts`. Validation
//! order, error text and the `tool_result` wording follow the legacy tool; the
//! file is rewritten with `JSON.stringify(notebook, null, 1)` spacing via the
//! order-preserving [`super::json_ordered::Json`] document model.
//!
//! ## The read and the write agree about the encoding
//!
//! A notebook is read, parsed, mutated, re-serialised and written back, and the
//! bytes that come out must be in the same encoding as the bytes that went in.
//! That is what the pair [`read_notebook`] / [`write_notebook`] exists for, and
//! it is the same shape `rust/tools/file_tools.rs` uses for `Edit`/`Write`
//! (`read_editable_file` / `write_editable_file`): one
//! [`super::workspace::TextEncoding`] for the whole file, never a decode on one
//! side and an unconditional `fs::write` on the other.
//!
//! Before that pair existed this module was encoding-ASYMMETRIC: it read through
//! [`Workspace::read_utf8`], which decodes UTF-16LE/BE as well as UTF-8, and
//! wrote with `fs::write(&path, &updated)`, which is always UTF-8. A UTF-16
//! notebook therefore decoded, and would have been rewritten as UTF-8 —
//! silently corrupting it. The only thing that stopped it was an accident: the
//! decoded text began with U+FEFF (the `FF FE` BOM decodes to that code point),
//! [`Json::parse`] rejects it, and the caller got
//! `Notebook is not valid JSON.` with the file untouched. The BOM handling below
//! removes that accident by making the round trip correct instead: the marker is
//! stripped for parsing and re-emitted on write, so it is preserved rather than
//! relied on.
use super::file_tools::{LineEndings, apply_line_endings, detect_line_endings};
use super::json_ordered::Json;
use super::workspace::{TextEncoding, Workspace, path_lock};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

pub const NOTEBOOK_EDIT_TOOL_NAME: &str = "NotebookEdit";
const IPYNB_INDENT: usize = 1;
const NOTEBOOK_LIMIT_BYTES: u64 = 8 * 1024 * 1024;

/// The byte-order mark as a code point, `U+FEFF`.
///
/// Both BOMs this module can meet decode to this same `char`:
/// `TextEncoding::Utf8` keeps `EF BB BF` as `U+FEFF`, and `FF FE` / `FE FF` are
/// the little- and big-endian encodings of `U+FEFF` itself. That is exactly why
/// the round trip is lossless with no special case beyond "strip it for the JSON
/// parser, put it back before encoding": re-encoding the text reproduces the
/// marker's bytes in the file's own byte order.
const BOM: char = '\u{feff}';

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditMode {
    Replace,
    Insert,
    Delete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CellType {
    Code,
    Markdown,
}

impl CellType {
    fn as_str(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Markdown => "markdown",
        }
    }
}

/// `parseCellId` from `utils/notebook.ts`: `cell-<n>` maps to index `n`.
pub fn parse_cell_id(cell_id: &str) -> Option<usize> {
    let digits = cell_id.strip_prefix("cell-")?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn cell_id_token() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or_default();
    let mut state = nanos
        ^ (COUNTER
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15))
        ^ (std::process::id() as u64).wrapping_mul(0x2545_F491_4F6C_DD1D);
    let mut out = String::with_capacity(13);
    for _ in 0..13 {
        // xorshift64* keeps the id compact and collision-resistant per process.
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.push(ALPHABET[(state % 36) as usize] as char);
    }
    out
}

fn extension_is_ipynb(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("ipynb"))
}

/// A notebook as it exists on disk, with everything the write side needs to put
/// it back the way it found it.
struct NotebookFile {
    /// The decoded text, BOM included — exactly what `Read` recorded as its
    /// snapshot, and therefore what the staleness check has to compare against.
    text: String,
    /// The encoding the bytes arrived in. Re-encoding in this encoding, and no
    /// other, is what makes the round trip lossless.
    encoding: TextEncoding,
    /// The document's own line endings, sampled the way `readFileSyncWithMetadata`
    /// samples the raw head (`src/utils/fileRead.ts:92`).
    endings: LineEndings,
}

impl NotebookFile {
    /// The JSON body: the decoded text without a leading `U+FEFF`.
    ///
    /// This is the half of the BOM handling that fixes parsing. Legacy never has
    /// to do it on this path because it reaches `jsonParse` with the BOM already
    /// gone (`readFileInRange.ts:138`), but its `safeParseJSON` does the same
    /// thing explicitly (`stripBOM`, `src/utils/jsonRead.ts:14-16`, called from
    /// `src/utils/json.ts:33`) for exactly the same reason: `JSON.parse` throws
    /// `Unrecognized token '\u{FEFF}'` on a BOM. Measured under bun 1.4.0 —
    /// see `.loop/r81-lanes/NOTEBOOK/REPORT.md`.
    fn json(&self) -> &str {
        self.text.strip_prefix(BOM).unwrap_or(&self.text)
    }

    /// Whether the file carried a byte-order mark. `U+FEFF` is the decoded form
    /// of all three markers this module can meet, so one test covers them.
    fn has_bom(&self) -> bool {
        self.text.starts_with(BOM)
    }
}

/// Read a notebook: size ceiling, shared decoding, and the encoding/endings the
/// matching [`write_notebook`] must reproduce.
///
/// [`Workspace::read_utf8`] owns the ceiling and the refusal wording, so it stays
/// the text source. It does not report which decoding it chose, so the encoding
/// is detected separately — from the file's HEAD, which is all
/// `detectEncodingForResolvedPath` looks at anyway (`src/utils/fileRead.ts:23-24`
/// reads 4096 bytes, and a BOM is at most 3). Sampling the head instead of
/// re-reading the whole document keeps a large notebook from being pulled into
/// memory twice for a 3-byte decision. Both reads happen under the caller's held
/// path lock.
///
/// Reading the bytes once and decoding locally was rejected: the UTF-8 refusal
/// sentence (`NotebookEdit requires UTF-8 text`) is pinned by
/// `file_tools.rs::read_utf8_rejects_the_image_bytes_the_dispatch_now_accepts`
/// and its UTF-16 sibling is `read_utf8`'s private `decode_failure_context`, so a
/// local decoder would have to re-spell both.
fn read_notebook(path: &Path) -> Result<NotebookFile> {
    let text = Workspace::read_utf8(path, NOTEBOOK_LIMIT_BYTES, "NotebookEdit")?;
    let mut head = Vec::with_capacity(4);
    fs::File::open(path)
        .with_context(|| format!("could not read {}", path.display()))?
        .take(4)
        .read_to_end(&mut head)
        .with_context(|| format!("could not read {}", path.display()))?;
    let encoding = TextEncoding::detect(&head);
    // Sampled from the decoded text BEFORE any normalisation, exactly like
    // `readFileSyncWithMetadata` samples the raw head (`fileRead.ts:92`): after
    // normalising, every document would look LF.
    let endings = detect_line_endings(&text);
    Ok(NotebookFile {
        text,
        encoding,
        endings,
    })
}

/// Write a notebook back in its own encoding and line endings, and return the
/// text the file now decodes to (for `record_read`).
///
/// This is the other half of [`read_notebook`], and the pair is the whole fix:
/// the previous code read through a UTF-16-capable decoder and then called
/// `fs::write(&path, &updated)`, which is UTF-8 unconditionally, so a UTF-16
/// notebook would have been rewritten as UTF-8. `rust/tools/file_tools.rs`
/// solves the identical problem for `Edit`/`Write` with
/// `read_editable_file`/`write_editable_file`; this is the same shape, over the
/// shared [`TextEncoding`] instead of a second two-variant enum.
///
/// Endings are re-expanded the way `writeTextContent` does (`src/utils/file.ts:84-98`)
/// — the whole document, after normalising, so a `new_source` that already
/// carries `\r\n` cannot become `\r\r\n`. Without this a CRLF notebook would be
/// rewritten LF-only by the re-serialisation, which is a whole-file rewrite the
/// model never asked for.
///
/// The BOM is re-inserted AFTER line-ending expansion and BEFORE encoding, so it
/// lands as the first code unit of the document and encodes to `EF BB BF`,
/// `FF FE` or `FE FF` depending on the file's own byte order.
fn write_notebook(path: &Path, file: &NotebookFile, body: &str) -> Result<String> {
    let mut text = apply_line_endings(body, file.endings);
    if file.has_bom() {
        text.insert(0, BOM);
    }
    fs::write(path, file.encoding.encode(&text))
        .with_context(|| format!("could not write {}", path.display()))?;
    Ok(text)
}

fn parse_edit_mode(raw: Option<&str>) -> Result<EditMode> {
    match raw.unwrap_or("replace") {
        "replace" => Ok(EditMode::Replace),
        "insert" => Ok(EditMode::Insert),
        "delete" => Ok(EditMode::Delete),
        _ => bail!("Edit mode must be replace, insert, or delete."),
    }
}

fn parse_cell_type(raw: Option<&str>) -> Result<Option<CellType>> {
    match raw {
        None => Ok(None),
        Some("code") => Ok(Some(CellType::Code)),
        Some("markdown") => Ok(Some(CellType::Markdown)),
        Some(_) => bail!("Cell type must be code or markdown."),
    }
}

/// Resolve the target cell index, mirroring the legacy lookup order.
fn resolve_cell_index(cells: &[Json], cell_id: Option<&str>, mode: EditMode) -> Result<usize> {
    let Some(cell_id) = cell_id else {
        if mode != EditMode::Insert {
            bail!("Cell ID must be specified when not inserting a new cell.");
        }
        return Ok(0);
    };
    let mut index = cells
        .iter()
        .position(|cell| cell.get("id").and_then(Json::as_str) == Some(cell_id));
    if index.is_none() {
        if let Some(parsed) = parse_cell_id(cell_id) {
            if parsed >= cells.len() {
                bail!("Cell with index {parsed} does not exist in notebook.");
            }
            index = Some(parsed);
        } else {
            bail!("Cell with ID \"{cell_id}\" not found in notebook.");
        }
    }
    let mut index = index.unwrap_or_default();
    if mode == EditMode::Insert {
        index += 1;
    }
    Ok(index)
}

fn language_of(notebook: &Json) -> String {
    notebook
        .get("metadata")
        .and_then(|metadata| metadata.get("language_info"))
        .and_then(|info| info.get("name"))
        .and_then(Json::as_str)
        .unwrap_or("python")
        .to_owned()
}

fn supports_cell_ids(notebook: &Json) -> bool {
    let major = notebook.get("nbformat").and_then(Json::as_u64).unwrap_or(0);
    let minor = notebook
        .get("nbformat_minor")
        .and_then(Json::as_u64)
        .unwrap_or(0);
    major > 4 || (major == 4 && minor >= 5)
}

/// Execute a `NotebookEdit` call and return the `tool_result` text.
pub fn execute(workspace: &mut Workspace, input: &Value) -> Result<String> {
    Workspace::validate_input(
        input,
        &["notebook_path", "new_source"],
        &["cell_id", "cell_type", "edit_mode"],
    )?;
    let notebook_path = Workspace::input_str(input, "notebook_path")?;
    let new_source = Workspace::input_str(input, "new_source")?;
    let cell_id = input.get("cell_id").and_then(Value::as_str);
    let raw_cell_type = input.get("cell_type").and_then(Value::as_str);
    let raw_edit_mode = input.get("edit_mode").and_then(Value::as_str);
    let edit_mode = parse_edit_mode(raw_edit_mode)?;
    let mut cell_type = parse_cell_type(raw_cell_type)?;

    // SECURITY: skip filesystem work for UNC paths, matching the legacy guard.
    if !(notebook_path.starts_with("\\\\") || notebook_path.starts_with("//")) {
        let requested = PathBuf::from(notebook_path);
        if !extension_is_ipynb(&requested) {
            bail!(
                "File must be a Jupyter notebook (.ipynb file). For editing other file types, use the FileEdit tool."
            );
        }
    }
    if edit_mode == EditMode::Insert && cell_type.is_none() {
        bail!("Cell type is required when using edit_mode=insert.");
    }

    let path = workspace.resolve_notebook(notebook_path)?;
    let lock = path_lock(&path)?;
    let _guard = lock
        .lock()
        .map_err(|_| anyhow::anyhow!("tool path lock is poisoned"))?;

    // Require Read-before-Edit, matching FileEditTool/FileWriteTool.
    if !workspace.has_snapshot(&path) {
        bail!("File has not been read yet. Read it first before writing to it.");
    }
    if !path.exists() {
        bail!("Notebook file does not exist.");
    }
    // One read, and the same text serves as the staleness comparison, the JSON
    // body and the encoding/endings the write reverses. The snapshot is what
    // `Read` recorded — the decoded text with its BOM and its own endings — so
    // comparing raw to raw is what legacy does
    // (`originalFileContents === lastRead.content`).
    let file = read_notebook(&path)?;
    if workspace.snapshot(&path) != Some(file.text.as_str()) {
        bail!(
            "File has been modified since read, either by the user or by a linter. Read it again before attempting to write it."
        );
    }
    let mut notebook =
        Json::parse(file.json()).map_err(|_| anyhow::anyhow!("Notebook is not valid JSON."))?;
    let cells = notebook
        .get("cells")
        .and_then(Json::as_array)
        .map(<[Json]>::to_vec)
        .unwrap_or_default();
    let mut cell_index = resolve_cell_index(&cells, cell_id, edit_mode)?;

    // Convert replace to insert when replacing one past the end of the file.
    let mut effective_mode = edit_mode;
    if effective_mode == EditMode::Replace && cell_index == cells.len() {
        effective_mode = EditMode::Insert;
        if cell_type.is_none() {
            cell_type = Some(CellType::Code);
        }
    }
    let language = language_of(&notebook);
    let new_cell_id = if supports_cell_ids(&notebook) {
        match effective_mode {
            EditMode::Insert => Some(cell_id_token()),
            _ => cell_id.map(str::to_owned),
        }
    } else {
        None
    };

    if effective_mode == EditMode::Insert && cell_index > cells.len() {
        cell_index = cells.len();
    }

    let cells_slot = notebook
        .get_mut("cells")
        .and_then(Json::as_array_mut)
        .context("notebook cells must be an array")?;
    match effective_mode {
        EditMode::Delete => {
            if cell_index >= cells_slot.len() {
                bail!("Cell with index {cell_index} does not exist in notebook.");
            }
            cells_slot.remove(cell_index);
        }
        EditMode::Insert => {
            let kind = cell_type.unwrap_or(CellType::Code);
            let mut fields = vec![("cell_type".to_owned(), Json::String(kind.as_str().into()))];
            // `id` is omitted (not null) when the notebook predates cell ids,
            // matching JSON.stringify dropping undefined properties.
            if let Some(id) = &new_cell_id {
                fields.push(("id".to_owned(), Json::String(id.clone())));
            }
            fields.push(("source".to_owned(), Json::String(new_source.to_owned())));
            fields.push(("metadata".to_owned(), Json::Object(Vec::new())));
            if kind == CellType::Code {
                fields.push(("execution_count".to_owned(), Json::Null));
                fields.push(("outputs".to_owned(), Json::Array(Vec::new())));
            }
            let at = cell_index.min(cells_slot.len());
            cells_slot.insert(at, Json::Object(fields));
        }
        EditMode::Replace => {
            let Some(target) = cells_slot.get_mut(cell_index) else {
                bail!("Cell with index {cell_index} does not exist in notebook.");
            };
            target.set("source", Json::String(new_source.to_owned()));
            let is_code = target
                .get("cell_type")
                .and_then(Json::as_str)
                .is_some_and(|value| value == "code");
            if is_code {
                // Reset execution count and clear outputs since the cell changed.
                target.set("execution_count", Json::Null);
                target.set("outputs", Json::Array(Vec::new()));
            }
            if let Some(requested) = cell_type {
                let current = target
                    .get("cell_type")
                    .and_then(Json::as_str)
                    .unwrap_or_default();
                if requested.as_str() != current {
                    target.set("cell_type", Json::String(requested.as_str().into()));
                }
            }
        }
    }
    let updated = notebook.to_string_indent(IPYNB_INDENT);
    // The write half of the pair. It is NOT `fs::write(&path, &updated)`: that
    // is UTF-8 unconditionally, and the read half above decodes UTF-16LE/BE, so
    // an unconditional UTF-8 write would rewrite a UTF-16 notebook as UTF-8
    // once the BOM stopped making the parse fail.
    let written = write_notebook(&path, &file, &updated)?;
    workspace.record_read(path.clone(), written);

    // Legacy interpolates the possibly-undefined cell id into a template
    // literal, so a missing id renders as the text `undefined`.
    let rendered_id = new_cell_id.as_deref().unwrap_or("undefined");
    let message = match effective_mode {
        EditMode::Replace => format!("Updated cell {rendered_id} with {new_source}"),
        EditMode::Insert => format!("Inserted cell {rendered_id} with {new_source}"),
        EditMode::Delete => format!("Deleted cell {rendered_id}"),
    };
    let _ = language;
    Ok(message)
}

// ─── `Read` on a `.ipynb` (FileReadTool's notebook arm) ───
//
// Legacy's `Read` has a dedicated notebook branch (`FileReadTool.ts:821-863`)
// that runs BEFORE the image and text arms: it reads the notebook into a
// processed cell list with `readNotebook` (`src/utils/notebook.ts:164-183`) and
// maps that list to the tool_result `content` ARRAY with
// `mapNotebookCellsToToolResult` (`:188-215`). This module previously served
// only `NotebookEdit`; a `Read` of a `.ipynb` therefore fell through the text
// arm and returned the raw JSON with line numbers, even though
// `READ_DESCRIPTION` promises "returns all cells with their outputs". The
// functions below are that missing arm. They are deliberately pure over a
// `NotebookCellSource` list so the cell shaping, the compact `cellsJson` and the
// wire blocks can each be tested without a filesystem.

/// One processed notebook cell — legacy's `NotebookCellSource`
/// (`src/types/notebook.ts`), after `processCell`
/// (`src/utils/notebook.ts:83-117`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NotebookCellSource {
    pub cell_type: String,
    pub source: String,
    /// Present only for a code cell whose `execution_count` is truthy, which is
    /// legacy's `cell.execution_count || undefined`.
    pub execution_count: Option<u64>,
    pub cell_id: String,
    /// Present only for a code cell; legacy does not give text cells a language.
    pub language: Option<String>,
    /// Empty for non-code cells and for code cells with no outputs. The `None`
    /// holes are legacy's `undefined` from an unrecognised `output_type`: they
    /// serialise as JSON `null` in `cellsJson` exactly as
    /// `JSON.stringify([undefined])` does.
    pub outputs: Vec<Option<NotebookCellOutput>>,
}

/// One processed cell output — legacy's `NotebookCellSourceOutput`
/// (`src/utils/notebook.ts:59-81`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NotebookCellOutput {
    pub output_type: String,
    pub text: String,
    /// Set only for `execute_result` / `display_data` whose `data` carries a
    /// PNG or JPEG payload (`extractImage`, `src/utils/notebook.ts:41-57`).
    pub image: Option<NotebookCellImage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NotebookCellImage {
    /// Base64 payload with all whitespace removed.
    pub data: String,
    pub media_type: String,
}

/// A notebook as `Read` sees it: the decoded text (the snapshot source) and the
/// processed cells.
pub(crate) struct NotebookRead {
    pub text: String,
    pub cells: Vec<NotebookCellSource>,
}

/// `formatOutput(...).truncatedContent` for the non-image branch
/// (`src/tools/BashTool/utils.ts:133-166`) — the truncation `processOutputText`
/// applies to every stream / result / error payload.
///
/// The length check and the cut are in UTF-16 units, matching `String#length`
/// and `String#slice`. A cut that would split a surrogate pair stops at the last
/// whole code point instead, which is the only place this differs from JS and
/// only for a lone-surrogate tail no real notebook output contains.
fn format_output_text(text: &str) -> String {
    let max = super::shell_tools::max_output_length();
    if crate::attachments::js_len(text) <= max {
        return text.to_owned();
    }
    let mut truncated = String::new();
    let mut units = 0usize;
    let mut byte_cut = text.len();
    for (byte_index, ch) in text.char_indices() {
        let width = ch.len_utf16();
        if units + width > max {
            byte_cut = byte_index;
            break;
        }
        units += width;
        truncated.push(ch);
    }
    let remaining_lines = text[byte_cut..].matches('\n').count() + 1;
    format!("{truncated}\n\n... [{remaining_lines} lines truncated] ...")
}

/// `processOutputText` (`src/utils/notebook.ts:34-39`): join an array or take a
/// string, then truncate.
fn process_output_text(value: Option<&Json>) -> String {
    let raw = match value {
        Some(Json::String(text)) => text.clone(),
        Some(Json::Array(items)) => items.iter().filter_map(Json::as_str).collect::<String>(),
        _ => return String::new(),
    };
    if raw.is_empty() {
        return String::new();
    }
    format_output_text(&raw)
}

/// `extractImage` (`src/utils/notebook.ts:41-57`): PNG first, then JPEG, with
/// every whitespace character stripped from the base64 body.
fn extract_image(data: &Json) -> Option<NotebookCellImage> {
    for (key, media_type) in [("image/png", "image/png"), ("image/jpeg", "image/jpeg")] {
        if let Some(payload) = data.get(key).and_then(Json::as_str) {
            return Some(NotebookCellImage {
                data: payload.chars().filter(|c| !c.is_whitespace()).collect(),
                media_type: media_type.to_owned(),
            });
        }
    }
    None
}

/// `processOutput` (`src/utils/notebook.ts:59-81`). Returns `None` for an
/// output type legacy's `switch` has no case for, which JSON-stringifies as
/// `null` inside the outputs array.
fn process_output(output: &Json) -> Option<NotebookCellOutput> {
    let output_type = output.get("output_type").and_then(Json::as_str)?;
    match output_type {
        "stream" => Some(NotebookCellOutput {
            output_type: output_type.to_owned(),
            text: process_output_text(output.get("text")),
            image: None,
        }),
        "execute_result" | "display_data" => {
            let data = output.get("data");
            Some(NotebookCellOutput {
                output_type: output_type.to_owned(),
                text: process_output_text(data.and_then(|value| value.get("text/plain"))),
                image: data.and_then(extract_image),
            })
        }
        "error" => {
            let ename = output
                .get("ename")
                .and_then(Json::as_str)
                .unwrap_or_default();
            let evalue = output
                .get("evalue")
                .and_then(Json::as_str)
                .unwrap_or_default();
            let traceback = output
                .get("traceback")
                .and_then(Json::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Json::as_str)
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            Some(NotebookCellOutput {
                output_type: output_type.to_owned(),
                text: format_output_text(&format!("{ename}: {evalue}\n{traceback}")),
                image: None,
            })
        }
        _ => None,
    }
}

/// `isLargeOutputs` (`src/utils/notebook.ts:22-32`): sum of each processed
/// output's text and base64 lengths, against the 10 000 budget.
fn is_large_outputs(outputs: &[Option<NotebookCellOutput>]) -> bool {
    let mut size = 0usize;
    for output in outputs.iter().flatten() {
        size += crate::attachments::js_len(&output.text)
            + output.image.as_ref().map_or(0, |image| image.data.len());
        if size > 10_000 {
            return true;
        }
    }
    false
}

/// The replacement output for a cell whose outputs are too large to include
/// (`src/utils/notebook.ts:104-110`). `notebook_path` is the literal
/// `<notebook_path>` placeholder legacy writes, not a real path.
fn large_outputs_placeholder(index: usize) -> NotebookCellOutput {
    NotebookCellOutput {
        output_type: "stream".to_owned(),
        text: format!(
            "Outputs are too large to include. Use Bash with: cat <notebook_path> | jq '.cells[{index}].outputs'"
        ),
        image: None,
    }
}

/// `processCell` (`src/utils/notebook.ts:83-117`).
fn process_cell(
    cell: &Json,
    index: usize,
    code_language: &str,
    include_large_outputs: bool,
) -> NotebookCellSource {
    let cell_type = cell
        .get("cell_type")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_owned();
    let source = match cell.get("source") {
        Some(Json::String(text)) => text.clone(),
        Some(Json::Array(items)) => items.iter().filter_map(Json::as_str).collect::<String>(),
        _ => String::new(),
    };
    let execution_count = if cell_type == "code" {
        cell.get("execution_count")
            .and_then(Json::as_u64)
            .filter(|count| *count != 0)
    } else {
        None
    };
    let cell_id = cell
        .get("id")
        .and_then(Json::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("cell-{index}"));
    let language = (cell_type == "code").then(|| code_language.to_owned());
    let outputs = if cell_type == "code" {
        match cell.get("outputs").and_then(Json::as_array) {
            Some(items) if !items.is_empty() => {
                let processed: Vec<Option<NotebookCellOutput>> =
                    items.iter().map(process_output).collect();
                if !include_large_outputs && is_large_outputs(&processed) {
                    vec![Some(large_outputs_placeholder(index))]
                } else {
                    processed
                }
            }
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    NotebookCellSource {
        cell_type,
        source,
        execution_count,
        cell_id,
        language,
        outputs,
    }
}

/// Read a notebook for the `Read` tool.
///
/// Mirrors `readNotebook` (`src/utils/notebook.ts:164-183`): decode, parse, then
/// process every cell with `includeLargeOutputs = false` (the full-notebook
/// read; only the single-cell overload passes `true`, and legacy's `Read` never
/// calls that overload). The decoded text is returned alongside so the caller
/// can record the same snapshot `NotebookEdit`'s staleness check compares
/// against.
pub(crate) fn read_for_tool(path: &Path) -> Result<NotebookRead> {
    let text = Workspace::read_utf8(path, NOTEBOOK_LIMIT_BYTES, "Read")?;
    let notebook =
        Json::parse(&text).map_err(|_| anyhow::anyhow!("Notebook is not valid JSON."))?;
    let language = language_of(&notebook);
    let cells = notebook
        .get("cells")
        .and_then(Json::as_array)
        .map(|cells| {
            cells
                .iter()
                .enumerate()
                .map(|(index, cell)| process_cell(cell, index, &language, false))
                .collect()
        })
        .unwrap_or_default();
    Ok(NotebookRead { text, cells })
}

fn output_to_json(output: &NotebookCellOutput) -> Json {
    let mut entries = vec![
        (
            "output_type".to_owned(),
            Json::String(output.output_type.clone()),
        ),
        ("text".to_owned(), Json::String(output.text.clone())),
    ];
    if let Some(image) = &output.image {
        entries.push((
            "image".to_owned(),
            Json::Object(vec![
                ("image_data".to_owned(), Json::String(image.data.clone())),
                (
                    "media_type".to_owned(),
                    Json::String(image.media_type.clone()),
                ),
            ]),
        ));
    }
    Json::Object(entries)
}

fn cell_to_json(cell: &NotebookCellSource) -> Json {
    // Key order is `processCell`'s insertion order, so the compact serialisation
    // is the `jsonStringify(cells)` byte shape the size gate and token estimate
    // were measured against: cellType, source, execution_count, cell_id,
    // language, outputs.
    let mut entries = vec![
        ("cellType".to_owned(), Json::String(cell.cell_type.clone())),
        ("source".to_owned(), Json::String(cell.source.clone())),
    ];
    if let Some(count) = cell.execution_count {
        entries.push((
            "execution_count".to_owned(),
            Json::Number(count.to_string()),
        ));
    }
    entries.push(("cell_id".to_owned(), Json::String(cell.cell_id.clone())));
    if let Some(language) = &cell.language {
        entries.push(("language".to_owned(), Json::String(language.clone())));
    }
    if !cell.outputs.is_empty() {
        entries.push((
            "outputs".to_owned(),
            Json::Array(
                cell.outputs
                    .iter()
                    .map(|output| match output {
                        Some(output) => output_to_json(output),
                        None => Json::Null,
                    })
                    .collect(),
            ),
        ));
    }
    Json::Object(entries)
}

/// `jsonStringify(cells)`: the compact serialisation the size gate and token
/// estimate are computed over (`FileReadTool.ts:824`, `:838`).
pub(crate) fn cells_json(cells: &[NotebookCellSource]) -> String {
    Json::Array(cells.iter().map(cell_to_json).collect()).to_string_indent(0)
}

/// `Notebook content (…) exceeds maximum allowed size (…)`
/// (`FileReadTool.ts:828-835`), verbatim including the four `jq` hints.
pub(crate) fn notebook_too_large_message(cells_json_bytes: u64, file_path: &str) -> String {
    format!(
        "Notebook content ({}) exceeds maximum allowed size ({}). Use Bash with jq to read specific portions:\n  cat \"{}\" | jq '.cells[:20]' # First 20 cells\n  cat \"{}\" | jq '.cells[100:120]' # Cells 100-120\n  cat \"{}\" | jq '.cells | length' # Count total cells\n  cat \"{}\" | jq '.cells[] | select(.cell_type==\"code\") | .source' # All code sources",
        crate::format::format_file_size(cells_json_bytes as f64),
        crate::format::format_file_size(crate::attachments::MAX_OUTPUT_SIZE as f64),
        file_path,
        file_path,
        file_path,
        file_path,
    )
}

/// `cellContentToToolResult` (`src/utils/notebook.ts:119-132`): the `<cell>`
/// wrapper with its conditional metadata.
fn cell_content_text(cell: &NotebookCellSource) -> String {
    let mut metadata = String::new();
    if cell.cell_type != "code" {
        metadata.push_str(&format!("<cell_type>{}</cell_type>", cell.cell_type));
    }
    if let Some(language) = &cell.language {
        if language != "python" && cell.cell_type == "code" {
            metadata.push_str(&format!("<language>{language}</language>"));
        }
    }
    format!(
        "<cell id=\"{}\">{}{}</cell id=\"{}\">",
        cell.cell_id, metadata, cell.source, cell.cell_id
    )
}

/// Merge a text block into the last block when it is also text, else append a
/// new one — `mapNotebookCellsToToolResult`'s reduce
/// (`src/utils/notebook.ts:198-213`).
fn push_text_block(blocks: &mut Vec<Value>, text: &str) {
    if let Some(Value::Object(map)) = blocks.last_mut() {
        if map.get("type").and_then(Value::as_str) == Some("text") {
            if let Some(Value::String(existing)) = map.get_mut("text") {
                existing.push('\n');
                existing.push_str(text);
                return;
            }
        }
    }
    blocks.push(json!({"type": "text", "text": text}));
}

/// `mapNotebookCellsToToolResult(...).content` as the wire block array: one text
/// block per cell plus its outputs, adjacent text merged, images between them
/// breaking the run (`src/utils/notebook.ts:134-215`).
pub(crate) fn cells_to_blocks(cells: &[NotebookCellSource]) -> Vec<Value> {
    let mut blocks: Vec<Value> = Vec::new();
    for cell in cells {
        push_text_block(&mut blocks, &cell_content_text(cell));
        for output in cell.outputs.iter().flatten() {
            if !output.text.is_empty() {
                push_text_block(&mut blocks, &format!("\n{}", output.text));
            }
            if let Some(image) = &output.image {
                blocks.push(json!({
                    "type": "image",
                    "source": {
                        "data": image.data,
                        "media_type": image.media_type,
                        "type": "base64",
                    },
                }));
            }
        }
    }
    blocks
}

/// Structured output for callers that need the notebook bookkeeping fields.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn outcome_json(
    new_source: &str,
    cell_type: Option<&str>,
    language: &str,
    edit_mode: &str,
    cell_id: Option<&str>,
    notebook_path: &str,
    original_file: &str,
    updated_file: &str,
) -> Value {
    json!({
        "new_source": new_source,
        "cell_type": cell_type.unwrap_or("code"),
        "language": language,
        "edit_mode": edit_mode,
        "cell_id": cell_id,
        "notebook_path": notebook_path,
        "original_file": original_file,
        "updated_file": updated_file,
    })
}

pub(crate) fn definition() -> super::ToolDefinition {
    super::ToolDefinition::new(
        NOTEBOOK_EDIT_TOOL_NAME,
        "Completely replaces the contents of a specific cell in a Jupyter notebook (.ipynb file) with new source. Jupyter notebooks are interactive documents that combine code, text, and visualizations, commonly used for data analysis and scientific computing. The notebook_path parameter must be an absolute path, not a relative path. The cell_number is 0-indexed. Use edit_mode=insert to add a new cell at the index specified by cell_number. Use edit_mode=delete to delete the cell at the index specified by cell_number.",
        json!({
            "type": "object",
            "properties": {
                "notebook_path": {
                    "type": "string",
                    "description": "The absolute path to the Jupyter notebook file to edit (must be absolute, not relative)"
                },
                "cell_id": {
                    "type": "string",
                    "description": "The ID of the cell to edit. When inserting a new cell, the new cell will be inserted after the cell with this ID, or at the beginning if not specified."
                },
                "new_source": {"type": "string", "description": "The new source for the cell"},
                "cell_type": {
                    "type": "string",
                    "enum": ["code", "markdown"],
                    "description": "The type of the cell (code or markdown). If not specified, it defaults to the current cell type. If using edit_mode=insert, this is required."
                },
                "edit_mode": {
                    "type": "string",
                    "enum": ["replace", "insert", "delete"],
                    "description": "The type of edit to make (replace, insert, delete). Defaults to replace."
                }
            },
            "required": ["notebook_path", "new_source"],
            "additionalProperties": false
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOTEBOOK: &str = r#"{
 "cells": [
  {
   "cell_type": "markdown",
   "id": "intro",
   "metadata": {},
   "source": "hello"
  },
  {
   "cell_type": "code",
   "id": "code-1",
   "metadata": {},
   "source": "print(1)",
   "execution_count": 3,
   "outputs": [{"output_type": "stream", "name": "stdout", "text": "1\n"}]
  }
 ],
 "metadata": {"language_info": {"name": "python"}},
 "nbformat": 4,
 "nbformat_minor": 5
}
"#;

    /// A fixture directory under `target/lane-r81-notebook/`.
    ///
    /// `tempfile::tempdir()` — i.e. `%TEMP%` — fails with `Os { code: 5,
    /// PermissionDenied }` on this host for every module in this crate, so this
    /// module's seven pre-existing tests could not even reach their assertions.
    /// Measured: without a redirect, `tools::notebook` was `0 passed; 7 failed`,
    /// all of them on the fixture line. Rooting the fixtures inside the checkout
    /// fixes that without exporting a process-wide `TEMP`, which would change
    /// `is_git_repository`'s answer for every other test in the binary and
    /// fabricate failures elsewhere. `tempdir_in` keeps the drop-time cleanup —
    /// no assertion in this module was changed to accommodate the move.
    fn scratch() -> tempfile::TempDir {
        let root = crate::test_support::root().join("lane-r81-notebook");
        fs::create_dir_all(&root).expect("the fixture root under target/");
        tempfile::Builder::new()
            .prefix("module-")
            .tempdir_in(&root)
            .expect("a fixture dir under target/lane-r81-notebook")
    }

    fn setup() -> (tempfile::TempDir, Workspace, PathBuf) {
        let dir = scratch();
        let path = dir.path().join("nb.ipynb");
        fs::write(&path, NOTEBOOK).unwrap();
        let mut workspace = Workspace::new(dir.path(), &[]).unwrap();
        workspace.record_read(path.clone(), NOTEBOOK.to_owned());
        (dir, workspace, path)
    }

    #[test]
    fn replaces_a_cell_and_clears_code_outputs() {
        let (_dir, mut workspace, path) = setup();
        let message = execute(
            &mut workspace,
            &json!({"notebook_path": path.to_string_lossy(), "cell_id": "code-1", "new_source": "print(2)"}),
        )
        .unwrap();
        assert_eq!(message, "Updated cell code-1 with print(2)");
        let written = fs::read_to_string(&path).unwrap();
        let parsed = Json::parse(&written).unwrap();
        let cells = parsed.get("cells").unwrap().as_array().unwrap();
        assert_eq!(cells[1].get("source").unwrap().as_str(), Some("print(2)"));
        assert_eq!(cells[1].get("execution_count"), Some(&Json::Null));
        assert_eq!(
            cells[1].get("outputs").unwrap().as_array().unwrap().len(),
            0
        );
        // Object key order from the original file is preserved.
        assert!(written.contains("\"cell_type\": \"code\""), "{written}");
        assert!(
            written.find("\"cell_type\"").unwrap() < written.find("\"id\"").unwrap(),
            "{written}"
        );
    }

    #[test]
    fn inserts_after_the_named_cell_with_a_generated_id() {
        let (_dir, mut workspace, path) = setup();
        let message = execute(
            &mut workspace,
            &json!({
                "notebook_path": path.to_string_lossy(),
                "cell_id": "intro",
                "new_source": "x = 1",
                "cell_type": "code",
                "edit_mode": "insert"
            }),
        )
        .unwrap();
        assert!(message.starts_with("Inserted cell "), "{message}");
        assert!(message.ends_with(" with x = 1"), "{message}");
        let parsed = Json::parse(&fs::read_to_string(&path).unwrap()).unwrap();
        let cells = parsed.get("cells").unwrap().as_array().unwrap();
        assert_eq!(cells.len(), 3);
        assert_eq!(cells[1].get("cell_type").unwrap().as_str(), Some("code"));
        assert_eq!(cells[1].get("source").unwrap().as_str(), Some("x = 1"));
        assert_eq!(cells[1].get("execution_count"), Some(&Json::Null));
        assert!(cells[1].get("id").unwrap().as_str().is_some());
    }

    #[test]
    fn deletes_a_cell_by_index_alias() {
        let (_dir, mut workspace, path) = setup();
        let message = execute(
            &mut workspace,
            &json!({
                "notebook_path": path.to_string_lossy(),
                "cell_id": "cell-0",
                "new_source": "",
                "edit_mode": "delete"
            }),
        )
        .unwrap();
        assert_eq!(message, "Deleted cell cell-0");
        let parsed = Json::parse(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed.get("cells").unwrap().as_array().unwrap().len(), 1);
    }

    #[test]
    fn insert_after_the_last_cell_appends() {
        let (_dir, mut workspace, path) = setup();
        // A numeric index one past the end is rejected by validateInput, which
        // runs before the replace-to-insert conversion could apply.
        let rejected = execute(
            &mut workspace,
            &json!({"notebook_path": path.to_string_lossy(), "cell_id": "cell-2", "new_source": "tail"}),
        );
        assert!(rejected.is_err(), "{rejected:?}");
        let message = execute(
            &mut workspace,
            &json!({
                "notebook_path": path.to_string_lossy(),
                "cell_id": "code-1",
                "new_source": "tail",
                "cell_type": "code",
                "edit_mode": "insert"
            }),
        )
        .unwrap();
        assert!(message.starts_with("Inserted cell "), "{message}");
        let parsed = Json::parse(&fs::read_to_string(&path).unwrap()).unwrap();
        let cells = parsed.get("cells").unwrap().as_array().unwrap();
        assert_eq!(cells.len(), 3);
        assert_eq!(cells[2].get("source").unwrap().as_str(), Some("tail"));
        assert_eq!(cells[2].get("cell_type").unwrap().as_str(), Some("code"));
    }

    #[test]
    fn validation_errors_match_the_legacy_text() {
        let (_dir, mut workspace, path) = setup();
        let error = execute(
            &mut workspace,
            &json!({"notebook_path": path.to_string_lossy(), "new_source": "x", "edit_mode": "nope"}),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Edit mode must be replace, insert, or delete."
        );

        let error = execute(
            &mut workspace,
            &json!({"notebook_path": path.to_string_lossy(), "new_source": "x", "edit_mode": "insert"}),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Cell type is required when using edit_mode=insert."
        );

        let txt = _dir.path().join("notes.txt");
        fs::write(&txt, "x").unwrap();
        let error = execute(
            &mut workspace,
            &json!({"notebook_path": txt.to_string_lossy(), "new_source": "x"}),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "File must be a Jupyter notebook (.ipynb file). For editing other file types, use the FileEdit tool."
        );

        let error = execute(
            &mut workspace,
            &json!({"notebook_path": path.to_string_lossy(), "new_source": "x", "cell_id": "missing"}),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Cell with ID \"missing\" not found in notebook."
        );

        let error = execute(
            &mut workspace,
            &json!({"notebook_path": path.to_string_lossy(), "new_source": "x", "cell_id": "cell-9"}),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Cell with index 9 does not exist in notebook."
        );

        let error = execute(
            &mut workspace,
            &json!({"notebook_path": path.to_string_lossy(), "new_source": "x"}),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Cell ID must be specified when not inserting a new cell."
        );
    }

    #[test]
    fn read_before_edit_and_staleness_are_enforced() {
        let dir = scratch();
        let path = dir.path().join("nb.ipynb");
        fs::write(&path, NOTEBOOK).unwrap();
        let mut workspace = Workspace::new(dir.path(), &[]).unwrap();
        let error = execute(
            &mut workspace,
            &json!({"notebook_path": path.to_string_lossy(), "new_source": "x", "cell_id": "intro"}),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "File has not been read yet. Read it first before writing to it."
        );
        workspace.record_read(path.clone(), NOTEBOOK.to_owned());
        fs::write(&path, NOTEBOOK.replace("hello", "changed")).unwrap();
        let error = execute(
            &mut workspace,
            &json!({"notebook_path": path.to_string_lossy(), "new_source": "x", "cell_id": "intro"}),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "File has been modified since read, either by the user or by a linter. Read it again before attempting to write it."
        );
    }

    #[test]
    fn invalid_json_and_missing_files_report_legacy_messages() {
        let dir = scratch();
        let path = dir.path().join("nb.ipynb");
        fs::write(&path, "{not json").unwrap();
        let mut workspace = Workspace::new(dir.path(), &[]).unwrap();
        workspace.record_read(path.clone(), "{not json".to_owned());
        let error = execute(
            &mut workspace,
            &json!({"notebook_path": path.to_string_lossy(), "new_source": "x", "cell_id": "intro"}),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "Notebook is not valid JSON.");

        // A file that was read and then removed reports the missing-file error,
        // which the legacy tool checks after the read-before-edit gate.
        let missing = dir.path().join("gone.ipynb");
        fs::write(&missing, NOTEBOOK).unwrap();
        workspace.record_read(missing.clone(), NOTEBOOK.to_owned());
        fs::remove_file(&missing).unwrap();
        let error = execute(
            &mut workspace,
            &json!({"notebook_path": missing.to_string_lossy(), "new_source": "x", "cell_id": "intro"}),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "Notebook file does not exist.");
    }

    #[test]
    fn parse_cell_id_matches_the_legacy_pattern() {
        assert_eq!(parse_cell_id("cell-0"), Some(0));
        assert_eq!(parse_cell_id("cell-12"), Some(12));
        assert_eq!(parse_cell_id("cell-"), None);
        assert_eq!(parse_cell_id("cell-x"), None);
        assert_eq!(parse_cell_id("intro"), None);
    }

    /// The module-level half of the encoding fix: [`read_notebook`] and
    /// [`write_notebook`] are a round trip, in every encoding
    /// [`TextEncoding`] detects, byte for byte.
    ///
    /// The integration suite (`tests/notebook_lane_r81.rs`) drives this through
    /// the whole dispatcher; this pins the pair itself, so a future caller that
    /// reaches the writer without the reader cannot silently get `TextEncoding`'s
    /// `Utf8` default and rewrite a wide document. `Utf16Be` is included
    /// deliberately even though no test drives a BE notebook end to end: it is
    /// the encoding where a `to_le_bytes`/`to_be_bytes` mix-up is invisible in
    /// ASCII-only content.
    #[test]
    fn read_and_write_round_trip_every_encoding_and_the_bom() {
        let dir = scratch();
        for (label, encoding, bom) in [
            ("utf8", TextEncoding::Utf8, false),
            ("utf8-bom", TextEncoding::Utf8, true),
            ("utf16le", TextEncoding::Utf16Le, true),
            ("utf16be", TextEncoding::Utf16Be, true),
        ] {
            let path = dir.path().join(format!("{label}.ipynb"));
            let body = format!("{NOTEBOOK}\n// {label} 🙂");
            let text = if bom {
                format!("{BOM}{body}")
            } else {
                body.clone()
            };
            fs::write(&path, encoding.encode(&text)).unwrap();

            let file = read_notebook(&path).unwrap();
            assert_eq!(file.encoding, encoding, "{label}: detected encoding");
            assert_eq!(file.text, text, "{label}: decoded text");
            assert_eq!(file.has_bom(), bom, "{label}: BOM flag");
            // The JSON the parser is handed must not begin with the marker.
            assert!(
                !file.json().starts_with(BOM),
                "{label}: the marker must be stripped for parsing"
            );
            assert_eq!(file.json(), body, "{label}: JSON body");

            // A no-op write reproduces the input bytes exactly, marker included.
            let written = write_notebook(&path, &file, file.json()).unwrap();
            assert_eq!(written, text, "{label}: recorded text");
            assert_eq!(
                fs::read(&path).unwrap(),
                encoding.encode(&text),
                "{label}: bytes on disk after the round trip"
            );
        }
    }

    /// `write_notebook` re-expands CRLF the way `writeTextContent` does
    /// (`src/utils/file.ts:91-95`), and puts the BOM in front of the expanded
    /// document rather than inside it.
    #[test]
    fn write_notebook_keeps_crlf_and_puts_the_bom_first() {
        let dir = scratch();
        let path = dir.path().join("crlf.ipynb");
        // The fixture carries the marker as a CODE POINT, so `encode` emits
        // `FF FE` and the port's own detector recognises it. Encoding bare text
        // would produce a BOM-less wide file, which `TextEncoding::detect`
        // deliberately reads as UTF-8 (legacy's rule: `FF FE` or nothing).
        let crlf = format!("{BOM}{}", NOTEBOOK.replace('\n', "\r\n"));
        fs::write(&path, TextEncoding::Utf16Le.encode(&crlf)).unwrap();
        assert_eq!(&fs::read(&path).unwrap()[..2], &[0xff, 0xfe]);

        let file = read_notebook(&path).unwrap();
        assert_eq!(
            file.endings,
            LineEndings::Crlf,
            "sampled before normalising"
        );
        assert!(file.has_bom(), "`FF FE` decodes to a leading U+FEFF");

        // The serializer always emits LF; the writer must restore CRLF.
        let written = write_notebook(&path, &file, NOTEBOOK).unwrap();
        assert!(written.starts_with(BOM), "{written:?}");
        assert!(
            !written.starts_with(&format!("{BOM}\r\n")),
            "the BOM must be followed by the document, not by a line ending: {written:?}"
        );
        assert_eq!(
            written, crlf,
            "every LF in the body is re-expanded, the BOM is not"
        );
        let bytes = fs::read(&path).unwrap();
        assert_eq!(&bytes[..2], &[0xff, 0xfe], "still UTF-16LE");
        assert_eq!(bytes.len() % 2, 0, "even UTF-16 byte count");
    }

    /// The dispatcher half of the encoding fix: a UTF-16BE notebook edited
    /// through [`execute`], not only through the [`read_notebook`]/
    /// [`write_notebook`] pair.
    ///
    /// The round-trip helper above asserts [`read_notebook`] and
    /// [`write_notebook`] are a byte-for-byte inverse, but it calls each side
    /// directly and never runs the sequence `execute` does between them: it
    /// compares the decoded text to the `Read` snapshot before editing
    /// (`:330`, the staleness gate), parses the BOM-stripped `json()` body
    /// (`:336`, which rejects trailing bytes — so a fixture comment like the
    /// helper's cannot be used here), and re-serialises through the same
    /// encoding it read. A mix-up confined to the dispatcher (e.g. writing the
    /// cell text in the wrong byte order) survives the symmetric helper test and
    /// corrupts the file on the real path.
    ///
    /// The `new_source` carries CJK and an emoji precisely so byte order is
    /// observable: a big-endian encode that swapped to little-endian would leave
    /// the BOM bytes and the ASCII skeleton intact (both are byte-identical
    /// patterns) while scrambling the wide characters, which the final read back
    /// through [`read_notebook`] catches.
    #[test]
    fn execute_edits_a_utf16_be_notebook_end_to_end() {
        let dir = scratch();
        let path = dir.path().join("be.ipynb");
        // UTF-16BE with a BOM, LF endings — `Read` would record the decoded text
        // with the marker retained (`Workspace::read_utf8` keeps the BOM), so
        // that is the snapshot the staleness gate must see.
        let decoded = format!("{BOM}{NOTEBOOK}");
        fs::write(&path, TextEncoding::Utf16Be.encode(&decoded)).unwrap();
        assert_eq!(&fs::read(&path).unwrap()[..2], &[0xfe, 0xff], "FE FF is BE");

        let mut workspace = Workspace::new(dir.path(), &[]).unwrap();
        workspace.record_read(path.clone(), decoded.clone());

        let new_source = "你好 print(2) 🙂";
        let message = execute(
            &mut workspace,
            &json!({
                "notebook_path": path.to_string_lossy(),
                "cell_id": "code-1",
                "new_source": new_source,
            }),
        )
        .unwrap();
        assert_eq!(message, format!("Updated cell code-1 with {new_source}"));

        // Still UTF-16BE on disk: the write reused the read's encoding, and the
        // even byte count means no half-written code unit escaped the round trip.
        let bytes = fs::read(&path).unwrap();
        assert_eq!(&bytes[..2], &[0xfe, 0xff], "dispatcher preserved BE");
        assert_eq!(bytes.len() % 2, 0, "even UTF-16 byte count");

        // Read it back the way the next turn would and confirm the wide cell
        // text survived intact.
        let file = read_notebook(&path).unwrap();
        assert_eq!(file.encoding, TextEncoding::Utf16Be, "still detected as BE");
        assert!(file.has_bom(), "marker preserved through the dispatcher");
        let parsed = Json::parse(file.json()).unwrap();
        let cells = parsed.get("cells").unwrap().as_array().unwrap();
        assert_eq!(
            cells[1].get("source").unwrap().as_str(),
            Some(new_source),
            "CJK + emoji cell survived a BE encode/decode"
        );
    }

    /// `Read` of a `.ipynb` must serve the PROCESSED cells through the public
    /// tool path, not the raw JSON the text arm used to return. Without the
    /// notebook arm this fails two ways: the text is numbered raw JSON (so the
    /// exact `expected` equality fails) and `blocks` is `None`.
    #[test]
    fn read_serves_processed_notebook_cells_through_the_public_read_path() {
        let dir = scratch();
        let path = dir.path().join("read.ipynb");
        fs::write(&path, NOTEBOOK).unwrap();
        let mut workspace = Workspace::new(dir.path(), &[]).unwrap();
        let mut blocks = None;
        let text = super::super::file_tools::execute_capturing_blocks(
            &mut workspace,
            "Read",
            &json!({"file_path": "read.ipynb"}),
            &|| false,
            &mut blocks,
            &mut Vec::new(),
        )
        .expect("Read of a valid notebook must succeed");
        // `mapNotebookCellsToToolResult` merges adjacent text blocks with `\n`:
        // the markdown cell, the code cell, then its `\n1\n` stream output.
        let expected = "<cell id=\"intro\"><cell_type>markdown</cell_type>hello</cell id=\"intro\">\n<cell id=\"code-1\">print(1)</cell id=\"code-1\">\n\n1\n";
        assert_eq!(text, expected);
        let blocks = blocks.expect("the notebook arm emits a content array");
        assert_eq!(blocks.len(), 1, "{blocks:?}");
        assert_eq!(blocks[0], json!({"type": "text", "text": expected}));
        assert!(
            !text.contains("\"cells\""),
            "the raw notebook JSON leaked into the result: {text}"
        );

        // The arm records the raw decoded text as the snapshot, so a NotebookEdit
        // immediately after this Read still clears the read-before-edit and
        // staleness gates (`notebook::execute`'s content comparison).
        let message = execute(
            &mut workspace,
            &json!({"notebook_path": "read.ipynb", "cell_id": "code-1", "new_source": "print(2)"}),
        )
        .expect("a Read must authorize an immediate NotebookEdit");
        assert_eq!(message, "Updated cell code-1 with print(2)");
    }

    #[test]
    fn definition_matches_the_legacy_schema_shape() {
        let definition = definition();
        assert_eq!(definition.name, "NotebookEdit");
        assert_eq!(definition.input_schema["required"][0], "notebook_path");
        assert_eq!(definition.input_schema["required"][1], "new_source");
        assert_eq!(
            definition.input_schema["properties"]["edit_mode"]["enum"][2],
            "delete"
        );
        assert_eq!(definition.input_schema["additionalProperties"], false);
    }
}
