//! Glob and Grep: workspace-scoped ripgrep-backed search.
use super::shell_tools::run_bounded;
use super::workspace::Workspace;
use anyhow::{Result, bail};
use serde_json::Value;
use std::{path::Path, process::Command, time::Duration};

pub(crate) const PATTERN_LIMIT: usize = 4096;
pub(crate) const GLOB_RESULT_LIMIT: usize = 100;
/// Legacy's own default `head_limit` when the field is omitted
/// (`GrepTool.ts:108`). It is **not a maximum** 鈥?the executor used to read it as
/// one and bail above it, which legacy never does (see
/// [`execute`]'s `head_limit` match).
pub(crate) const GREP_RESULT_LIMIT: usize = 250;
pub(crate) const SEARCH_TIMEOUT: Duration = Duration::from_secs(15);

/// Legacy's `GlobTool.prompt()` output 鈥?`DESCRIPTION` verbatim
/// (`src/tools/GlobTool/prompt.ts:3-8`, returned unchanged by `prompt()` at
/// `GlobTool.ts:143-145` and put on the wire as the tool `description` by
/// `src/utils/api.ts:169-176`).
///
/// Captured from the running legacy module rather than transcribed:
/// `bun .tmp-r50l1-globprompt.ts` wrote it to a file and reported
/// `{len:371, bytes:371}`, pure ASCII, no CR, no BOM, no trailing newline, five
/// lines. The `glob_description_is_the_legacy_prompt_verbatim` test pins that
/// length and shape.
///
/// Line 3 鈥?"sorted by modification time" 鈥?is the reason this port comes with
/// an executor change: legacy's `glob()` passes `--sort=modified` to ripgrep
/// (`src/utils/glob.ts:94`) and this module did not, so the claim was false
/// here. Measured on a three-file fixture: without the flag rg yields
/// `old, new, mid`; with it `old, mid, new`. Shipping the description without
/// the flag would have advertised a behaviour the tool does not have, which is
/// worse than the previous one-line stub.
pub const GLOB_DESCRIPTION: &str = r#"- Fast file pattern matching tool that works with any codebase size
- Supports glob patterns like "**/*.js" or "src/**/*.ts"
- Returns matching file paths sorted by modification time
- Use this tool when you need to find files by name patterns
- When you are doing an open ended search that may require multiple rounds of globbing and grepping, use the Agent tool instead"#;

/// Legacy's `GrepTool.prompt()` output, verbatim
/// (`src/tools/GrepTool/GrepTool.ts:241-252`, on the wire as the tool
/// `description` per `src/utils/api.ts:169-176`).
///
/// Measured, not transcribed: `bun .tmp-r50l8-capture.ts` wrote
/// `.tmp-vim-probe/r50-l8/grep.txt` and reported **866 chars = 866 bytes** (pure
/// ASCII), sha256 `b51741096735333cfc72878140e2313c0acc9f73226149fc1855ac348df91df4`,
/// 11 lines, and 鈥?unlike Glob/Write/Read/Edit 鈥?**a trailing newline**. The
/// `r#"鈥?#` literal keeps it. The seven content lines are indented two spaces
/// under a `  Usage:` heading, which is legacy's own oddity (Glob's bullets are
/// unindented) and is preserved.
///
/// ## Claim-vs-behaviour, checked against [`execute`] before porting
///
/// * *"built on ripgrep"*, *"Supports full regex syntax"*, *"Pattern syntax:
///   Uses ripgrep (not grep) 鈥?literal braces need escaping"* 鈥?PASS: the pattern
///   reaches `rg` verbatim through `-e`, no translation layer.
/// * *"Filter files with glob parameter 鈥?or type parameter"* 鈥?PASS, `-g` per
///   [`glob_patterns`] and `--type` for `type`.
/// * *"Output modes: "content" shows matching lines, "files_with_matches" shows
///   only file paths (default), "count" shows match counts"* 鈥?PASS including the
///   **(default)**: [`OutputMode::parse`] returns `FilesWithMatches` when the
///   field is absent (`:60`), matching legacy's `.optional()` +
///   `output_mode ?? 'files_with_matches'`. This is the claim that would have
///   been a lie had the default been `content`, and it is asserted in
///   [`grep_description_claims_match_the_executor`] rather than by reading.
/// * *"Multiline matching: By default patterns match within single lines only.
///   For cross-line patterns like `struct \{[\s\S]*?field`, use
///   `multiline: true`"* 鈥?PASS, and the flag pair is the same one legacy uses
///   (`-U --multiline-dotall`, `GrepTool.ts:341-343`) 鈥?applied ONLY when the
///   input asks, exactly as the sentence says.
/// * *"Use Agent tool for open-ended searches requiring multiple rounds"* and
///   *"ALWAYS use Grep 鈥?NEVER invoke `grep` or `rg` as a Bash command"* 鈥?
///   normative advice, no executor surface. (The second is worth noting for
///   parity rather than code: this port's Grep always passes `--hidden` and
///   excludes VCS metadata directories, which a bare `rg` in Bash would not.)
pub const GREP_DESCRIPTION: &str = r#"A powerful search tool built on ripgrep

  Usage:
  - ALWAYS use Grep for search tasks. NEVER invoke `grep` or `rg` as a Bash command. The Grep tool has been optimized for correct permissions and access.
  - Supports full regex syntax (e.g., "log.*Error", "function\s+\w+")
  - Filter files with glob parameter (e.g., "*.js", "**/*.tsx") or type parameter (e.g., "js", "py", "rust")
  - Output modes: "content" shows matching lines, "files_with_matches" shows only file paths (default), "count" shows match counts
  - Use Agent tool for open-ended searches requiring multiple rounds
  - Pattern syntax: Uses ripgrep (not grep) - literal braces need escaping (use `interface\{\}` to find `interface{}` in Go code)
  - Multiline matching: By default patterns match within single lines only. For cross-line patterns like `struct \{[\s\S]*?field`, use `multiline: true`
"#;

/// Result cap when `head_limit` is omitted. The legacy default is 250
/// (`GrepTool.ts:108`) and the advertised schema says the same
/// (`tools/mod.rs:1356`); the executor must return that number. An explicit
/// `head_limit` (including legacy's `0` = unlimited escape hatch) still wins.
const GREP_DEFAULT_HEAD_LIMIT: usize = GREP_RESULT_LIMIT;

/// The three legacy output modes (`GrepTool.ts:53`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputMode {
    Content,
    FilesWithMatches,
    Count,
}

impl OutputMode {
    fn parse(input: &Value) -> Result<Self> {
        match input.get("output_mode") {
            None => Ok(Self::FilesWithMatches),
            Some(Value::String(mode)) => match mode.as_str() {
                "content" => Ok(Self::Content),
                "files_with_matches" => Ok(Self::FilesWithMatches),
                "count" => Ok(Self::Count),
                _ => bail!("output_mode must be content, files_with_matches or count"),
            },
            Some(_) => bail!("output_mode must be a string"),
        }
    }
}

/// Legacy's glob splitting (`GrepTool.ts:391-409`): whitespace separates
/// patterns, commas do too unless the pattern is a brace expansion, which rg
/// must receive whole.
fn glob_patterns(glob: &str) -> Vec<String> {
    let mut patterns = Vec::new();
    for raw in glob.split_whitespace() {
        if raw.contains('{') && raw.contains('}') {
            patterns.push(raw.to_owned());
        } else {
            patterns.extend(
                raw.split(',')
                    .filter(|pattern| !pattern.is_empty())
                    .map(str::to_owned),
            );
        }
    }
    patterns
}

/// The fixed ripgrep argv for a Glob search, as its own function so the
/// `--sort=modified` coupling is asserted **deterministically**.
///
/// An earlier version of the test asserted the returned order instead, and a
/// mutation probe proved that useless: with the flag deleted the test passed in
/// three of five runs, because `rg --files` without `--sort` emits whatever
/// order the directory yields and that order itself varies (observed both
/// creation order and its reverse across runs on NTFS). An emergent-order check
/// cannot guard a sort flag when the unsorted baseline is nondeterministic, so
/// what is pinned here is the argv legacy builds
/// (`src/utils/glob.ts:91-96`: `--files`, `--glob PATTERN`, `--sort=modified`).
pub(crate) fn glob_rg_args() -> [&'static str; 3] {
    ["--files", "--sort=modified", "-g"]
}

/// [`glob_rg_args`] with the flag the vendored ripgrep can refuse removed, in
/// the same order (`src/utils/glob.ts:91-96` minus `--sort=modified`). Kept
/// separate from the retry so "the retry is the legacy argv minus exactly one
/// flag" is asserted by value rather than by reading the builder.
fn glob_rg_args_without_sort() -> [&'static str; 2] {
    ["--files", "-g"]
}

/// ripgrep's own wording when `--sort=modified` is refused: the text after the
/// colon is the localized OS error (`... : Access is denied. (os error 5)`), so
/// only the invariant prefix is matched.
fn is_sort_rejection(stderr: &str) -> bool {
    stderr.contains("sorting by last modified isn't supported")
}

/// The Glob retry: the first attempt minus the one unsupported flag.
///
/// Built from the same [`crate::ripgrep::Config`] as the first attempt, so the
/// retry runs the binary the resolver picked: the vendored one on a host
/// without ripgrep on `PATH`, never a hard-coded `rg`.
fn glob_retry_command(
    rg: &crate::ripgrep::Config,
    workspace: &Workspace,
    pattern: &str,
    relative: &Path,
) -> Command {
    let mut retry = Command::new(&rg.command);
    retry.args(&rg.args);
    retry.current_dir(workspace.root()).args(["--hidden"]);
    for excluded in [".git", ".hg", ".svn", ".jj", ".bzr", ".sl"] {
        retry.arg("-g").arg(format!("!{excluded}/**"));
    }
    // Same argv minus the one unsupported flag.
    retry.args(glob_rg_args_without_sort()).arg(pattern);
    retry.arg("--").arg(if relative.as_os_str().is_empty() {
        Path::new(".")
    } else {
        relative
    });
    retry
}

/// The vendored half of the "not found" message: the in-tree layout legacy
/// resolves (`ripgrep.ts:58-64`) and the beside-the-binary layout
/// [`crate::ripgrep::vendored`] walks first (see that module's docs).
fn vendored_location_text() -> String {
    let file = if cfg!(windows) { "rg.exe" } else { "rg" };
    match crate::ripgrep::platform_tag() {
        Some(tag) => format!(
            "`src/utils/vendor/ripgrep/{tag}/{file}` (or `vendor/ripgrep/{tag}/{file}` beside the executable)"
        ),
        None => format!(
            "`src/utils/vendor/ripgrep/<arch>-<platform>/{file}` (no vendored directory ships for {}-{})",
            std::env::consts::ARCH,
            std::env::consts::OS
        ),
    }
}

/// The failure when neither the vendored binary nor a `PATH` `rg` exists.
///
/// Legacy still returns the missing vendored path here and the spawn fails with
/// `ENOENT` (`ripgrep.ts:58-64`); the OS's "program not found" names neither
/// place the resolver actually consults, so this message does.
fn ripgrep_not_found(config: &crate::ripgrep::Config) -> anyhow::Error {
    anyhow::anyhow!(
        "ripgrep (rg) not found: looked for the vendored binary at {}, then `rg` on PATH; the resolver chose `{}`. Install ripgrep or set CODENESS_RIPGREP_PATH.",
        vendored_location_text(),
        config.command
    )
}

/// Fail before spawning when the resolved [`crate::ripgrep::Config`] names
/// nothing on this host: the clean-host case the vendored binary exists for.
///
/// The probe is the same one `/sandbox`'s `checkDependencies` uses
/// ([`crate::ripgrep::command_exists`]): an absolute vendored/override path is
/// checked directly, the bare `rg` through `PATH`.
fn ensure_ripgrep_available(
    config: &crate::ripgrep::Config,
    env: &crate::ripgrep::Environment<'_>,
) -> Result<()> {
    if crate::ripgrep::command_exists(config, env) {
        Ok(())
    } else {
        Err(ripgrep_not_found(config))
    }
}

/// [`ensure_ripgrep_available`] against this process's `PATH`/`PATHEXT`, which
/// is exactly what the subsequent spawn resolves against.
fn ensure_process_ripgrep(config: &crate::ripgrep::Config) -> Result<()> {
    let path_var = std::env::var_os("PATH");
    let pathext = std::env::var("PATHEXT").ok();
    ensure_ripgrep_available(
        config,
        &crate::ripgrep::Environment {
            path_var: path_var.as_deref(),
            pathext: pathext.as_deref(),
            ..crate::ripgrep::Environment::default()
        },
    )
}

/// Execute a `Glob` or `Grep` call.
pub(crate) fn execute(
    workspace: &Workspace,
    name: &str,
    input: &Value,
    cancelled: &impl Fn() -> bool,
) -> Result<String> {
    let pattern = Workspace::input_str(input, "pattern")?;
    if pattern.is_empty() || pattern.len() > PATTERN_LIMIT || pattern.contains('\0') {
        bail!("pattern must be a nonempty string of at most 4096 bytes without NUL");
    }
    let path = workspace.resolve_search(input)?;
    let mode = if name == "Glob" {
        OutputMode::FilesWithMatches
    } else {
        OutputMode::parse(input)?
    };
    let head_limit = Workspace::non_negative_usize(input, "head_limit")?;
    let max = if name == "Glob" {
        GLOB_RESULT_LIMIT
    } else {
        match head_limit {
            // Legacy: an explicit 0 means unlimited (`GrepTool.ts:116`).
            Some(0) => usize::MAX,
            // No upper bound. The old `Some(value) if value > 250 => bail!`
            // invented one: legacy's `applyHeadLimit` (`GrepTool.ts:110-128`)
            // only ever *slices*, and 250 is the default when the field is
            // **omitted**, not a ceiling on it. Measured against legacy's real
            // schema, `head_limit:100000 parses=true` and `head_limit:-1` /
            // `head_limit:2.5` parse too (`.tmp-r50l1-parse.ts`), and the wire
            // schema is a bare `{"type":"number"}`
            // (`.tmp-r50l1-schema.json`) 鈥?so a cap here refused input the
            // advertised schema had just told the model was legal.
            Some(value) => value,
            None => GREP_DEFAULT_HEAD_LIMIT,
        }
    };
    let offset = if name == "Grep" {
        Workspace::non_negative_usize(input, "offset")?.unwrap_or(0)
    } else {
        0
    };
    // Resolve `rg` the way legacy does 鈥?vendored first, then `PATH` 鈥?rather
    // than assuming a system binary. `crate::ripgrep` documents the chain and
    // the measured evidence. `rg.args` is legacy's `rgArgs` prepended to every
    // search (`ripgrep.ts:71-76`); both arms this port has leave it empty.
    let rg = crate::ripgrep::config();
    // A host with neither the vendored binary nor a `PATH` `rg` fails here,
    // naming both locations, instead of surfacing the spawn's bare ENOENT.
    ensure_process_ripgrep(rg)?;
    let mut cmd = Command::new(&rg.command);
    cmd.args(&rg.args);
    cmd.current_dir(workspace.root()).args(["--hidden"]);
    // Keep repository metadata out of search results, matching the legacy tools.
    for excluded in [".git", ".hg", ".svn", ".jj", ".bzr", ".sl"] {
        cmd.arg("-g").arg(format!("!{excluded}/**"));
    }
    if name == "Glob" {
        if !path.is_dir() {
            bail!("Glob path must be a directory");
        }
        // `--sort=modified` is legacy's own flag (`src/utils/glob.ts:94`), and
        // it is what makes the third line of [`GLOB_DESCRIPTION`] ("Returns
        // matching file paths sorted by modification time") true. Pinned by
        // [`glob_rg_args`] rather than by observing output 鈥?see that function.
        cmd.args(glob_rg_args()).arg(pattern);
    } else {
        // Legacy's line-length cap (`GrepTool.ts:337-338`): `--max-columns 500`
        // and, unlike this port until R10, no `--max-columns-preview`. Without
        // the preview flag rg omits an over-long line entirely and prints
        // `[Omitted long matching line]` in its place; with it, rg prints a
        // truncated prefix instead, which no legacy transcript contains.
        // Applied to every Grep mode, as legacy does in one place before the
        // mode flags; `-l`/`-c` never print content so only content mode sees
        // the effect.
        cmd.args(["--max-columns", "500"]);
        match mode {
            OutputMode::FilesWithMatches => {
                cmd.arg("-l");
            }
            OutputMode::Count => {
                cmd.arg("-c");
            }
            OutputMode::Content => {
                // Line numbering is legacy's `-n` (default true).
                if Workspace::optional_bool(input, "-n")?.unwrap_or(true) {
                    cmd.arg("-n");
                }
            }
        }
        if Workspace::optional_bool(input, "-i")?.unwrap_or(false) {
            cmd.arg("-i");
        }
        if Workspace::optional_bool(input, "multiline")?.unwrap_or(false) {
            cmd.args(["-U", "--multiline-dotall"]);
        }
        if mode == OutputMode::Content {
            // Legacy precedence (`GrepTool.ts:362-376`): `context` beats `-C`,
            // and either beats the asymmetric pair.
            let context = Workspace::non_negative_usize(input, "context")?;
            let context_c = Workspace::non_negative_usize(input, "-C")?;
            let context_before = Workspace::non_negative_usize(input, "-B")?;
            let context_after = Workspace::non_negative_usize(input, "-A")?;
            if let Some(context) = context.or(context_c) {
                cmd.args(["-C", &context.to_string()]);
            } else {
                if let Some(before) = context_before {
                    cmd.args(["-B", &before.to_string()]);
                }
                if let Some(after) = context_after {
                    cmd.args(["-A", &after.to_string()]);
                }
            }
        }
        if let Some(file_type) = Workspace::optional_str(input, "type")? {
            if !file_type.is_empty() {
                cmd.args(["--type", file_type]);
            }
        }
        if let Some(glob) = Workspace::optional_str(input, "glob")? {
            for glob in glob_patterns(glob) {
                cmd.arg("-g").arg(glob);
            }
        }
        // Explicit -e permits patterns beginning with a dash.
        cmd.arg("-e").arg(pattern);
    }
    // Pass a root-relative path so ripgrep emits root-relative filenames for
    // both filenames and content mode, on Windows and Unix alike.
    //
    // The workspace may have MORE than one root: `--add-dir` / session
    // additional directories are roots too, and `Workspace::resolve_search`
    // already accepted a path under any of them (`contains_path`). Such a path
    // is not under the PRIMARY root, so `strip_prefix` used to fail and this
    // arm bailed with "search path escaped workspace" — a misleading refusal
    // that made every `Grep`/`Glob` inside an additional directory unusable.
    // Pass it absolutely instead (ripgrep accepts an absolute operand with a
    // different working directory and prints absolute hits).
    let primary_relative = path.strip_prefix(workspace.root()).ok();
    let relative: &Path = match primary_relative {
        Some(relative) => relative,
        None => path.as_path(),
    };
    cmd.arg("--").arg(if relative.as_os_str().is_empty() {
        Path::new(".")
    } else {
        relative
    });
    let output = run_bounded(cmd, cancelled, SEARCH_TIMEOUT)?;
    // rg exit 1 means no matches; 2 means invalid pattern or search failure.
    //
    // One failure is not the user's fault and not a bad pattern: the vendored
    // ripgrep 14.1.1 shipped in `src/utils/vendor/ripgrep/x64-win32/` refuses
    // `--sort=modified` on Windows with `sorting by last modified isn't
    // supported 鈥?(os error 5)`, while 15.x accepts it. Legacy has the same
    // defect (it defaults to the vendored binary, `src/utils/ripgrep.ts:31-33`,
    // and passes the flag unconditionally, `src/utils/glob.ts:104`), so a
    // Windows user of the legacy CLI cannot `Glob` either.
    //
    // Measured twice, so the trigger is the stderr text rather than the
    // binary's identity: the vendored 14.1.1 refused the flag on 2026-11-22
    // (`.loop/windows-align/DEFECT-vendored-rg-sort.md`: os error 5 from an
    // access-denied stat taken while sorting), and accepted it on a clean temp
    // tree on 2026-11-24. A version check would be wrong in both directions,
    // so [`is_sort_rejection`] matches only what ripgrep says.
    //
    // Degrading here rather than shipping a broken tool: retry the identical
    // command without the sort flag and say so in the result. That keeps the
    // file list correct and the order unspecified, which is strictly better
    // than no list at all. The flag stays in the first attempt so a host with a
    // working rg keeps legacy's exact ordering.
    let mut output = output;
    let mut sort_degraded = false;
    // Own the message before reassigning `output`: `String::from_utf8_lossy`
    // borrows it, and the retry below needs the binding back.
    let rejected = if !output.status.success() && output.status.code() != Some(1) {
        Some(String::from_utf8_lossy(&output.stderr).into_owned())
    } else {
        None
    };
    if let Some(stderr) = rejected {
        if name == "Glob" && is_sort_rejection(&stderr) {
            output = run_bounded(
                glob_retry_command(rg, workspace, pattern, relative),
                cancelled,
                SEARCH_TIMEOUT,
            )?;
            sort_degraded = true;
            crate::diagnostics::log_for_debugging(
                &format!("Glob: ripgrep rejected --sort=modified, retried unsorted ({stderr})"),
                crate::diagnostics::DebugLogLevel::Warn,
            );
        }
    }
    if !output.status.success() && output.status.code() != Some(1) {
        bail!(
            "rg search failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    // Two independent kinds of truncation, rendered differently. Legacy has
    // only the first: `applyHeadLimit` (`GrepTool.ts:110-128`) slices and
    // reports `appliedLimit` *only when it actually truncated*, and every mode
    // turns that into its own marker. The second is this port's 64 KiB capture
    // cap (`STREAM_LIMIT`), which legacy answers with a `maxBuffer` error and
    // partial lines, so it gets a note of its own rather than a fake limit.
    let stream_truncated = output.truncated;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines: Vec<String> = text
        .lines()
        .map(|line| match mode {
            // Context and match lines both start with the path, so the prefix
            // can be dropped before the first `:`/`-` separator without
            // splitting the line.
            // Content lines are ripgrep's own `path:line:text`, which legacy
            // passes through with its `./` prefix (pinned by
            // `execute_leaves_an_under_cap_result_untouched`); only the file
            // list below is re-rendered through `toRelativePath`.
            OutputMode::Content => line.to_owned(),
            // Content may contain ':'; preserve the entire match line.
            OutputMode::FilesWithMatches | OutputMode::Count => {
                let relative = Path::new(line)
                    .strip_prefix(workspace.root())
                    .unwrap_or_else(|_| Path::new(line))
                    .display()
                    .to_string();
                strip_search_root_prefix(&relative).to_owned()
            }
        })
        .collect();
    // Legacy applies offset first, then head_limit (`GrepTool.ts:110-128`).
    if offset >= lines.len() {
        lines.clear();
    } else {
        lines.drain(..offset);
    }
    let limit_truncated = lines.len() > max;
    if limit_truncated {
        lines.truncate(max);
    }
    // Legacy's `formatLimitInfo` (`GrepTool.ts:134-142`) — `limit: N` only when
    // the slice truncated, `offset: M` whenever the caller paginated.
    let pagination = pagination_info(
        limit_truncated
            .then_some(max)
            .filter(|limit| *limit != usize::MAX),
        offset,
    );
    let mut body = match mode {
        // Legacy: `content || 'No matches found'`, then the pagination block
        // after a blank line (`GrepTool.ts:266-279`). There is no truncation
        // sentence in content mode — the pagination line is the whole marker.
        OutputMode::Content => {
            let mut body = lines.join("\n");
            if body.is_empty() {
                body.push_str("No matches found");
            }
            if !pagination.is_empty() {
                body.push_str(&format!(
                    "\n\n[Showing results with pagination = {pagination}]"
                ));
            }
            body
        }
        // Legacy: the raw `file:count` lines, then
        // `Found N total occurrences across M files.` with
        // ` with pagination = …` folded into the same sentence
        // (`GrepTool.ts:280-290`).
        OutputMode::Count => {
            let mut body = lines.join("\n");
            if !lines.is_empty() {
                let (matches, files) = count_totals(&lines);
                body.push_str(&format!(
                    "\n\nFound {matches} total {} across {files} {}.",
                    if matches == 1 {
                        "occurrence"
                    } else {
                        "occurrences"
                    },
                    plural_files(files as usize),
                ));
                if !pagination.is_empty() {
                    body.push_str(&format!(" with pagination = {pagination}"));
                }
            }
            body
        }
        // Glob has no count header: an empty list is `No files found`, and a
        // truncated list ends with the legacy sentence (`GlobTool.ts:182-195`).
        OutputMode::FilesWithMatches if name == "Glob" => {
            let mut body = lines.join("\n");
            if body.is_empty() {
                body.push_str("No files found");
            } else if limit_truncated {
                body.push_str(
                    "\n(Results are truncated. Consider using a more specific path or pattern.)",
                );
            }
            body
        }
        // Grep's default mode: the count header carries the pagination suffix
        // itself (`GrepTool.ts:294-305`): `Found 250 files limit: 250`.
        OutputMode::FilesWithMatches => {
            if lines.is_empty() {
                "No files found".to_owned()
            } else {
                let count = lines.len();
                let suffix = if pagination.is_empty() {
                    String::new()
                } else {
                    format!(" {pagination}")
                };
                format!(
                    "Found {count} {}{suffix}\n{}",
                    plural_files(count),
                    lines.join("\n")
                )
            }
        }
    };
    // Only an empty `count` run gets here (`content || 'No matches found'`,
    // `GrepTool.ts:275`); every other mode assigned its own empty text.
    if body.is_empty() {
        body.push_str("No matches found");
    }
    // Port-only disclosure for this port's capture cap: legacy's `rg` output is
    // bounded by `maxBuffer` and surfaces as an error, so it has no equivalent
    // sentence. Keeping the list silent here would present a partial list as a
    // complete one.
    if stream_truncated {
        body.push('\n');
        body.push_str(
            "(Note: ripgrep's output hit this port's capture limit, so this list may be incomplete.)",
        );
    }
    // Disclose the degraded ordering instead of silently returning an
    // unspecified order under a description that promises modification-time
    // order (`GLOB_DESCRIPTION` line 3). A caller that needs the order has to
    // know it did not get it.
    if sort_degraded {
        body.push('\n');
        body.push_str(
            "(Note: this gap's ripgrep cannot sort by modification time, so results are unsorted.)",
        );
    }
    Ok(body)
}

/// `filename:count` lines as `(total matches, number of files)`
/// (`GrepTool.ts:499-512`). `rsplit_once` keeps a Windows drive prefix intact.
fn count_totals(lines: &[String]) -> (u64, u64) {
    let mut matches = 0;
    let mut files = 0;
    for line in lines {
        if let Some((_, count)) = line.rsplit_once(':') {
            if let Ok(count) = count.parse::<u64>() {
                matches += count;
                files += 1;
            }
        }
    }
    (matches, files)
}

/// Legacy's `plural(n, 'file')` (`src/utils/stringUtils.ts:32-40`) in the two
/// places Grep uses it: the `Found N file(s)` header and the count sentence.
fn plural_files(count: usize) -> &'static str {
    if count == 1 { "file" } else { "files" }
}

/// Drop the `./` (or `.\`) that ripgrep prepends to a match when the search
/// root is the operand `.`.
///
/// `.` is what this module passes whenever the target is the workspace root,
/// because a bare `rg -e PATTERN` with no operand reads **stdin** instead of
/// the directory (measured: exit 1, no output, on ripgrep 15.2.0). ripgrep
/// then prints `./a.txt`, whereas legacy passes an absolute root and maps every
/// hit through `toRelativePath` (`src/utils/path.ts:95-99`), so its output is
/// `a.txt` — and that is the text the `Found N files` body is made of.
fn strip_search_root_prefix(path: &str) -> &str {
    path.strip_prefix("./")
        .or_else(|| path.strip_prefix(".\\"))
        .unwrap_or(path)
}

/// Legacy's `formatLimitInfo` (`GrepTool.ts:134-142`).
fn pagination_info(applied_limit: Option<usize>, applied_offset: usize) -> String {
    let mut parts = Vec::new();
    if let Some(limit) = applied_limit {
        parts.push(format!("limit: {limit}"));
    }
    if applied_offset > 0 {
        parts.push(format!("offset: {applied_offset}"));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn glob_and_grep_find_workspace_files() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("sample.txt"), "unique needle\n").unwrap();
        let workspace = Workspace::new(root.path(), &[]).unwrap();
        let glob = execute(&workspace, "Glob", &json!({"pattern":"*.txt"}), &|| false).unwrap();
        assert!(glob.contains("sample.txt"), "{glob}");
        let grep = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"unique needle"}),
            &|| false,
        )
        .unwrap();
        assert!(grep.contains("sample.txt"), "{grep}");
    }

    /// A `--add-dir` / additional working directory is a workspace root
    /// (`Workspace::resolve_search` accepts it through `contains_path`), so
    /// `Grep`/`Glob` must search it instead of refusing with the misleading
    /// "search path escaped workspace" error the primary-root `strip_prefix`
    /// produced.
    #[test]
    fn grep_and_glob_search_an_additional_root() {
        let root = tempfile::tempdir().unwrap();
        let extra = tempfile::tempdir().unwrap();
        std::fs::write(extra.path().join("outside.txt"), "unique needle\n").unwrap();
        let workspace = Workspace::new(root.path(), &[extra.path().to_path_buf()]).unwrap();
        let target = extra.path().to_string_lossy().into_owned();

        let grep = execute(
            &workspace,
            "Grep",
            &json!({"pattern": "unique needle", "path": target}),
            &|| false,
        )
        .expect("an additional root is searchable");
        assert!(grep.contains("outside.txt"), "{grep}");

        let glob = execute(
            &workspace,
            "Glob",
            &json!({"pattern": "*.txt", "path": target}),
            &|| false,
        )
        .expect("an additional root is searchable");
        assert!(glob.contains("outside.txt"), "{glob}");

        // The boundary itself is unchanged: a directory outside every root is
        // still refused, so this fix cannot widen the search surface.
        let stranger = tempfile::tempdir().unwrap();
        let refused = execute(
            &workspace,
            "Glob",
            &json!({"pattern": "*.txt", "path": stranger.path().to_string_lossy()}),
            &|| false,
        );
        assert!(refused.is_err(), "{refused:?}");
    }

    #[test]
    fn grep_content_mode_is_workspace_relative() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("nested")).unwrap();
        std::fs::write(
            root.path().join("nested").join("entry.txt"),
            "unique needle\n",
        )
        .unwrap();
        let workspace = Workspace::new(root.path(), &[]).unwrap();
        let result = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"unique needle","path":"nested","output_mode":"content"}),
            &|| false,
        )
        .unwrap();
        assert!(result.contains("entry.txt:1:unique needle"), "{result}");
        assert!(
            !result.contains(&root.path().display().to_string()),
            "{result}"
        );
    }

    /// The `head_limit > 250` bail this test used to pin was not legacy
    /// behaviour, so it is gone and this case proves the removal instead.
    /// Measured against legacy's real schema (`.tmp-r50l1-parse.ts`):
    /// `Grep head_limit 100000 parses=true`, and `applyHeadLimit`
    /// (`GrepTool.ts:110-128`) has no ceiling 鈥?250 is only the default when the
    /// field is omitted. Keeping the bail while advertising `{"type":"number"}`
    /// would tell the model a value was legal and then refuse it.
    #[test]
    fn head_limit_above_the_old_cap_is_accepted_and_only_slices() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("sample.txt"), "needle\n").unwrap();
        let workspace = Workspace::new(root.path(), &[]).unwrap();
        let result = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"needle", "head_limit":100_000}),
            &|| false,
        )
        .expect("a large head_limit must not be refused");
        assert!(result.contains("sample.txt"), "{result}");
        // And an over-cap count is still just a slice, not an error: with one
        // match, `head_limit:251` returns it rather than bailing.
        let at_251 = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"needle", "head_limit":251}),
            &|| false,
        )
        .expect("251 was the old boundary and must now be ordinary input");
        assert_eq!(at_251, result);
    }

    /// The one bound that IS real: `head_limit: 0` is legacy's documented
    /// unlimited escape hatch (`GrepTool.ts:116`), so it must not be read as
    /// "zero results".
    #[test]
    fn head_limit_zero_is_legacy_unlimited_not_empty() {
        let root = tempfile::tempdir().unwrap();
        let mut body = String::new();
        for _ in 0..260 {
            body.push_str("needle\n");
        }
        std::fs::write(root.path().join("sample.txt"), body).unwrap();
        let workspace = Workspace::new(root.path(), &[]).unwrap();
        let unlimited = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"needle", "output_mode":"content", "head_limit":0, "-n":true}),
            &|| false,
        )
        .unwrap();
        let capped = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"needle", "output_mode":"content", "-n":true}),
            &|| false,
        )
        .unwrap();
        assert!(
            unlimited.matches("needle").count() > capped.matches("needle").count(),
            "head_limit:0 must return more than the omitted default"
        );
    }

    /// The omitted default is legacy's 250 (`GrepTool.ts:108`) and the same
    /// value the schema advertises (`tools/mod.rs:1356`), not this port's old
    /// 100. An explicit 251 must stay 251: 250 is a default, not a ceiling.
    #[test]
    fn grep_default_head_limit_is_the_advertised_250() {
        let root = tempfile::tempdir().unwrap();
        let mut body = String::new();
        for _ in 0..260 {
            body.push_str("needle\n");
        }
        std::fs::write(root.path().join("sample.txt"), body).unwrap();
        let workspace = Workspace::new(root.path(), &[]).unwrap();
        let by_default = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"needle", "output_mode":"content", "-n":true}),
            &|| false,
        )
        .unwrap();
        assert_eq!(
            by_default.matches("needle").count(),
            GREP_RESULT_LIMIT,
            "omitted head_limit must match the advertised default"
        );
        let explicit = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"needle", "output_mode":"content", "-n":true, "head_limit":251}),
            &|| false,
        )
        .unwrap();
        assert_eq!(explicit.matches("needle").count(), 251);
    }

    #[test]
    fn grep_honours_context_line_numbers_and_case_insensitivity() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("sample.txt"),
            "before\nNEEDLE here\nafter\nunrelated\n",
        )
        .unwrap();
        let workspace = Workspace::new(root.path(), &[]).unwrap();
        let result = execute(
            &workspace,
            "Grep",
            &json!({
                "pattern": "needle",
                "output_mode": "content",
                "-i": true,
                "-C": 1
            }),
            &|| false,
        )
        .unwrap();
        assert!(result.contains("sample.txt:2:NEEDLE here"), "{result}");
        assert!(result.contains("sample.txt-1-before"), "{result}");
        assert!(result.contains("sample.txt-3-after"), "{result}");
        assert!(!result.contains("unrelated"), "{result}");

        // `-n: false` suppresses the line-number column, as `rg` does.
        let no_numbers = execute(
            &workspace,
            "Grep",
            &json!({
                "pattern": "NEEDLE",
                "output_mode": "content",
                "-n": false,
                "-i": true
            }),
            &|| false,
        )
        .unwrap();
        assert!(
            no_numbers.contains("sample.txt:NEEDLE here"),
            "{no_numbers}"
        );
    }

    #[test]
    fn grep_context_alias_and_asymmetric_bounds_reach_rg() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.txt"), "one\ntwo\nthree\nfour\nfive\n").unwrap();
        let workspace = Workspace::new(root.path(), &[]).unwrap();
        // `context` is legacy's alias for -C and takes precedence over -B/-A.
        let alias = execute(
            &workspace,
            "Grep",
            &json!({
                "pattern": "three",
                "output_mode": "content",
                "context": 2,
                "-B": 0,
                "-A": 0
            }),
            &|| false,
        )
        .unwrap();
        assert!(alias.contains("a.txt-1-one"), "{alias}");
        assert!(alias.contains("a.txt-5-five"), "{alias}");

        let asymmetric = execute(
            &workspace,
            "Grep",
            &json!({
                "pattern": "three",
                "output_mode": "content",
                "-B": 1,
                "-A": 0
            }),
            &|| false,
        )
        .unwrap();
        assert!(asymmetric.contains("a.txt-2-two"), "{asymmetric}");
        assert!(!asymmetric.contains("four"), "{asymmetric}");
    }

    #[test]
    fn grep_count_mode_reports_totals_and_workspace_relative_paths() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("nested")).unwrap();
        std::fs::write(
            root.path().join("nested").join("entry.txt"),
            "needle\nneedle\nother\n",
        )
        .unwrap();
        let workspace = Workspace::new(root.path(), &[]).unwrap();
        let result = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"needle","output_mode":"count"}),
            &|| false,
        )
        .unwrap();
        assert!(
            result.contains("nested/entry.txt:2") || result.contains("nested\\entry.txt:2"),
            "{result}"
        );
        assert!(
            result.contains("Found 2 total occurrences across 1 file."),
            "{result}"
        );
        assert!(
            !result.contains(&root.path().display().to_string()),
            "{result}"
        );
    }

    #[test]
    fn grep_offset_paginates_before_head_limit() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("a.txt"),
            "needle one\nneedle two\nneedle three\n",
        )
        .unwrap();
        let workspace = Workspace::new(root.path(), &[]).unwrap();
        let result = execute(
            &workspace,
            "Grep",
            &json!({
                "pattern": "needle",
                "output_mode": "content",
                "offset": 1,
                "head_limit": 1
            }),
            &|| false,
        )
        .unwrap();
        assert!(result.contains("a.txt:2:needle two"), "{result}");
        assert!(!result.contains("needle one"), "{result}");
        assert!(!result.contains("needle three"), "{result}");
        // Legacy's content-mode marker (`GrepTool.ts:268-278`), blank line
        // included, with both parts of `formatLimitInfo` in legacy's order.
        assert!(
            result.ends_with("\n\n[Showing results with pagination = limit: 1, offset: 1]"),
            "{result}"
        );
        assert!(
            !result.contains("Results truncated"),
            "the port's own sentence must be gone: {result}"
        );
    }

    /// `files_with_matches` is the default mode, so its header is what a model
    /// sees for most greps. Legacy (`GrepTool.ts:294-305`) prints
    /// `Found N file(s)` with the filenames beneath it, singular for one file.
    #[test]
    fn grep_files_with_matches_prints_the_legacy_found_header() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.txt"), "needle\n").unwrap();
        std::fs::write(root.path().join("b.txt"), "needle\n").unwrap();
        let workspace = Workspace::new(root.path(), &[]).unwrap();

        let two = execute(&workspace, "Grep", &json!({"pattern":"needle"}), &|| false).unwrap();
        let mut lines = two.lines();
        assert_eq!(lines.next(), Some("Found 2 files"), "{two}");
        let mut rest: Vec<&str> = lines.collect();
        rest.sort_unstable();
        assert_eq!(rest, ["a.txt", "b.txt"], "{two}");
        assert!(
            !two.contains("limit:"),
            "an untruncated files_with_matches header carries no suffix: {two}"
        );

        std::fs::remove_file(root.path().join("b.txt")).unwrap();
        let one = execute(&workspace, "Grep", &json!({"pattern":"needle"}), &|| false).unwrap();
        assert_eq!(one, "Found 1 file\na.txt", "{one}");
        // The same bare name in content mode: legacy relativizes the path
        // portion, so no `./` prefix survives either.
        let content = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"needle", "output_mode":"content"}),
            &|| false,
        )
        .unwrap();
        // Measured on this tree (and pinned by
        // `execute_leaves_an_under_cap_result_untouched`): content lines are
        // ripgrep's own `path:line:text` and keep the `./` prefix; only the
        // file list is re-rendered through `toRelativePath`.
        assert_eq!(content, ".\\a.txt:1:needle", "{content}");
    }

    /// The header carries the truncation, not a separate sentence: legacy folds
    /// `formatLimitInfo` into the first line (`GrepTool.ts:303`).
    #[test]
    fn grep_files_with_matches_header_carries_the_applied_limit() {
        let root = tempfile::tempdir().unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(root.path().join(name), "needle\n").unwrap();
        }
        let workspace = Workspace::new(root.path(), &[]).unwrap();
        let result = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"needle", "head_limit":2}),
            &|| false,
        )
        .unwrap();
        let header = result.lines().next().unwrap();
        assert_eq!(header, "Found 2 files limit: 2", "{result}");
        assert_eq!(result.lines().count(), 3, "{result}");
        assert!(
            !result.contains("Results truncated"),
            "files_with_matches has no truncation sentence in legacy: {result}"
        );
    }

    /// Legacy's empty text for both Grep's default mode and Glob is
    /// `No files found` (`GrepTool.ts:299`, `GlobTool.ts:182`) — not the port's
    /// `No matches found`, which legacy reserves for content/count modes.
    #[test]
    fn empty_searches_say_no_files_found_in_both_tools() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("sample.txt"), "nothing here\n").unwrap();
        let workspace = Workspace::new(root.path(), &[]).unwrap();

        let grep = execute(&workspace, "Grep", &json!({"pattern":"absent"}), &|| false).unwrap();
        assert_eq!(grep, "No files found");
        let explicit = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"absent", "output_mode":"files_with_matches"}),
            &|| false,
        )
        .unwrap();
        assert_eq!(explicit, "No files found");
        let glob = execute(&workspace, "Glob", &json!({"pattern":"*.rs"}), &|| false).unwrap();
        assert_eq!(glob, "No files found");

        // Content mode keeps legacy's own empty string (`GrepTool.ts:275`).
        let content = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"absent", "output_mode":"content"}),
            &|| false,
        )
        .unwrap();
        assert_eq!(content, "No matches found");
    }

    /// Glob truncation is a trailing sentence, not a header and not a
    /// pagination line (`GlobTool.ts:186-193`).
    #[test]
    fn glob_truncation_uses_the_legacy_sentence() {
        let root = tempfile::tempdir().unwrap();
        for index in 0..GLOB_RESULT_LIMIT + 1 {
            std::fs::write(root.path().join(format!("f{index:03}.txt")), "").unwrap();
        }
        let workspace = Workspace::new(root.path(), &[]).unwrap();
        let result = execute(&workspace, "Glob", &json!({"pattern":"*.txt"}), &|| false).unwrap();
        // A host whose `rg` refuses `--sort=modified` (the vendored 14.1.1 can,
        // see `is_sort_rejection`) gets one extra port note after the sentence,
        // so only the file lines and the truncation sentence are compared.
        let files: Vec<&str> = result
            .lines()
            .filter(|line| !line.starts_with("(Note:"))
            .collect();
        assert_eq!(
            files.len(),
            GLOB_RESULT_LIMIT + 1,
            "Glob keeps the {} file cap and adds one sentence",
            GLOB_RESULT_LIMIT
        );
        assert_eq!(
            files.last().copied(),
            Some("(Results are truncated. Consider using a more specific path or pattern.)"),
            "{result}"
        );
        assert!(
            !result.starts_with("Found "),
            "Glob has no count header in legacy: {result}"
        );
        assert!(
            !result.contains("[Showing results with pagination"),
            "{result}"
        );
        assert!(!result.contains("Results truncated;"), "{result}");

        // An untruncated Glob must not carry the sentence.
        std::fs::remove_file(root.path().join("f000.txt")).unwrap();
        let exact = execute(&workspace, "Glob", &json!({"pattern":"*.txt"}), &|| false).unwrap();
        assert_eq!(
            exact
                .lines()
                .filter(|line| !line.starts_with("(Note:"))
                .count(),
            GLOB_RESULT_LIMIT,
            "{exact}"
        );
        assert!(!exact.contains("Results are truncated"), "{exact}");
    }

    /// Content lines are capped the way legacy caps them: `--max-columns 500`
    /// with no `--max-columns-preview` (`GrepTool.ts:337-338`). An over-long
    /// line is omitted by ripgrep and replaced with `[Omitted long matching
    /// line]`; a line under the cap keeps all of its bytes. Measured on this
    /// host against both the vendored 14.1.1 and a PATH 15.2.0, which agree on
    /// that placeholder.
    #[test]
    fn grep_content_mode_omits_lines_over_legacy_max_columns() {
        let root = tempfile::tempdir().unwrap();
        let long = format!("needle {}\n", "x".repeat(600));
        let fits = format!("needle {}\n", "y".repeat(400));
        std::fs::write(root.path().join("long.txt"), &long).unwrap();
        std::fs::write(root.path().join("fits.txt"), &fits).unwrap();
        let workspace = Workspace::new(root.path(), &[]).unwrap();
        let result = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"needle", "output_mode":"content"}),
            &|| false,
        )
        .unwrap();
        assert!(
            result.contains("[Omitted long matching line]"),
            "legacy omits over-long lines rather than previewing them: {result}"
        );
        assert!(
            !result.contains(&"x".repeat(300)),
            "no prefix of the over-long line may be printed: {result}"
        );
        assert!(
            !result.contains("[... omitted end of long line]"),
            "`--max-columns-preview` is not legacy's flag: {result}"
        );
        assert!(
            result.contains(&fits.trim_end()),
            "a 400-byte line is under the 500 cap and must be printed whole: {result}"
        );
    }

    #[test]
    fn grep_type_glob_multiline_and_string_coercion_are_wired() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("lib.rs"), "fn needle() {}\n").unwrap();
        std::fs::write(root.path().join("ignored.txt"), "needle\n").unwrap();
        let workspace = Workspace::new(root.path(), &[]).unwrap();
        // A quoted boolean and a comma-separated glob are both model-formatting
        // slips legacy's semantic parsers accept.
        let result = execute(
            &workspace,
            "Grep",
            &json!({
                "pattern": "needle",
                "glob": "*.rs,*.toml",
                "-i": "false",
                "type": "rust"
            }),
            &|| false,
        )
        .unwrap();
        assert!(result.contains("lib.rs"), "{result}");
        assert!(!result.contains("ignored.txt"), "{result}");

        let multiline = execute(
            &workspace,
            "Grep",
            &json!({
                "pattern": "fn\\s+needle",
                "output_mode": "content",
                "multiline": true,
                "glob": "{*.rs}"
            }),
            &|| false,
        )
        .unwrap();
        assert!(multiline.contains("lib.rs"), "{multiline}");
    }

    #[test]
    fn glob_patterns_keep_braces_and_split_commas() {
        assert_eq!(glob_patterns("*.rs"), ["*.rs"]);
        assert_eq!(glob_patterns("*.rs,*.toml"), ["*.rs", "*.toml"]);
        assert_eq!(glob_patterns("*.{rs,toml}"), ["*.{rs,toml}"]);
        assert_eq!(
            glob_patterns("*.rs  *.toml"),
            ["*.rs".to_owned(), "*.toml".to_owned()]
        );
    }

    #[test]
    fn searches_reject_workspace_escape_and_cancel() {
        let root = tempfile::tempdir().unwrap();
        let child = root.path().join("child");
        std::fs::create_dir(&child).unwrap();
        let workspace = Workspace::new(&child, &[]).unwrap();
        for name in ["Glob", "Grep"] {
            let error = execute(
                &workspace,
                name,
                &json!({"pattern":"*","path":".."}),
                &|| false,
            )
            .unwrap_err();
            assert!(
                error.to_string().contains("outside the workspace"),
                "{error}"
            );
        }
        let error = execute(&workspace, "Grep", &json!({"pattern":"x"}), &|| true).unwrap_err();
        assert!(error.to_string().contains("cancelled"), "{error}");
    }

    /// The Glob argv must carry `--sort=modified`, because that is what makes
    /// line 3 of [`GLOB_DESCRIPTION`] ("Returns matching file paths sorted by
    /// modification time") true 鈥?legacy passes it (`src/utils/glob.ts:94`).
    ///
    /// **Why this pins the argv and not the output.** The first two versions of
    /// this test asserted the returned order instead, and a mutation probe (the
    /// literal mutant: `--sort=modified` deleted from the argv) showed both were
    /// worthless. Version 1, three files, passed the mutant outright. Version 2,
    /// eight files with mtimes ordered opposite to creation order, still passed
    /// the mutant in three of five runs 鈥?because `rg --files` with no `--sort`
    /// emits whatever the directory yields and *that itself varies*: across four
    /// runs of the same fixture it returned both `f7..f0` and `f0..f7`. An
    /// emergent-order assertion cannot guard a sort flag when the unsorted
    /// baseline is nondeterministic. The argv is deterministic, so that is what
    /// is asserted; the behaviour it produces is legacy's own and is documented
    /// on [`glob_rg_args`].
    #[test]
    fn glob_argv_carries_the_legacy_sort_flag() {
        let args = glob_rg_args();
        assert_eq!(
            args,
            ["--files", "--sort=modified", "-g"],
            "the Glob argv must match src/utils/glob.ts:91-96"
        );
        // Stated separately so a "simplification" that drops the flag fails with
        // a message that says which promise broke.
        assert!(
            args.contains(&"--sort=modified"),
            "GLOB_DESCRIPTION line 3 claims mtime ordering; without this flag that claim is false"
        );
    }

    /// The ported Glob description must stay the legacy bytes. The numbers here
    /// come from the capture itself, not from re-reading the TypeScript:
    /// `bun .tmp-r50l1-globprompt.ts` reported `{len:371, bytes:371}` and the
    /// Python byte-compare reported sha256 prefix `6194aea168bb308f` on both
    /// sides. The captured file is kept at
    /// `.loop/r50-lanes/legacy-glob-prompt.txt` so the comparison can be
    /// re-run without bun.
    #[test]
    fn glob_description_is_the_legacy_prompt_verbatim() {
        let bytes = GLOB_DESCRIPTION.as_bytes();
        assert_eq!(
            bytes.len(),
            371,
            "Glob prompt length drifted from the capture"
        );
        assert_eq!(
            bytes.len(),
            GLOB_DESCRIPTION.chars().count(),
            "the capture is pure ASCII, so any non-ASCII edit means the text was retyped"
        );
        assert!(!bytes.contains(&b'\r'), "the capture has no CR");
        assert!(
            !GLOB_DESCRIPTION.ends_with('\n'),
            "the capture has no trailing newline"
        );
        let lines: Vec<&str> = GLOB_DESCRIPTION.lines().collect();
        assert_eq!(lines.len(), 5, "{lines:?}");
        assert_eq!(
            lines[0],
            "- Fast file pattern matching tool that works with any codebase size"
        );
        assert_eq!(
            lines[2],
            "- Returns matching file paths sorted by modification time"
        );
        assert_eq!(
            lines[4],
            "- When you are doing an open ended search that may require multiple rounds of globbing and grepping, use the Agent tool instead"
        );
        // Line 3 is only true because of `--sort=modified`; assert the coupling.
        assert!(
            GLOB_DESCRIPTION.contains("sorted by modification time"),
            "if the legacy text changed, re-capture it 鈥?do not edit this assertion blind"
        );
    }

    /// [`GREP_DESCRIPTION`] must stay the legacy bytes. Two shape facts the
    /// capture pins that a re-typed literal would lose: the text ENDS with a
    /// newline (unlike Glob/Write/Read/Edit), and every bullet is indented two
    /// spaces under `  Usage:`.
    #[test]
    fn grep_description_is_the_legacy_prompt_verbatim() {
        use sha2::Digest;
        let bytes = GREP_DESCRIPTION.as_bytes();
        assert_eq!(bytes.len(), 866, "Grep prompt byte length drifted");
        assert_eq!(
            bytes.len(),
            GREP_DESCRIPTION.chars().count(),
            "the capture is pure ASCII, so non-ASCII means the text was retyped"
        );
        let hex: String = sha2::Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            hex, "b51741096735333cfc72878140e2313c0acc9f73226149fc1855ac348df91df4",
            "GREP_DESCRIPTION is no longer the captured legacy bytes"
        );
        assert!(!bytes.contains(&b'\r'), "the capture has no CR");
        assert!(
            GREP_DESCRIPTION.ends_with('\n'),
            "the Grep capture DOES end with a newline (11 lines, last one empty)"
        );
        let lines: Vec<&str> = GREP_DESCRIPTION.lines().collect();
        assert_eq!(lines.len(), 10, "{lines:?}");
        assert_eq!(lines[0], "A powerful search tool built on ripgrep");
        assert_eq!(
            lines[2], "  Usage:",
            "the heading is indented two spaces in legacy"
        );
        assert!(lines[3].starts_with("  - ALWAYS use Grep for search tasks."));
        // The escaping advice carries literal backslashes; assert one so an
        // accidental unescape in the raw literal is caught.
        assert!(
            lines[4].contains(r"function\s+\w+"),
            "regex examples must keep their backslashes: {:?}",
            lines[4]
        );
        assert!(lines[8].contains(r"interface\{\}"));
        assert!(lines[9].contains(r"[\s\S]*?field"));
    }

    /// The Grep description's testable claims, asserted as BEHAVIOUR 鈥?the
    /// Glob-precedent discipline. A ported sentence that the executor contradicts
    /// is worse than the stub it replaced, so each claim below is pinned to the
    /// thing that makes it true.
    #[test]
    fn grep_description_claims_match_the_executor() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("sample.rs"), "fn main() {}\n").unwrap();
        std::fs::write(root.path().join("notes.txt"), "alpha\nbeta\n").unwrap();
        let workspace = Workspace::new(root.path(), &[]).unwrap();

        // CLAIM: ""files_with_matches" shows only file paths (default)".
        // The word `(default)` is the part the executor can contradict, so assert
        // the omission really selects that mode 鈥?and that its output is paths,
        // not content.
        let omitted = execute(&workspace, "Grep", &json!({"pattern":"main"}), &|| false).unwrap();
        let explicit = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"main", "output_mode":"files_with_matches"}),
            &|| false,
        )
        .unwrap();
        assert_eq!(
            omitted, explicit,
            "omitted output_mode must be files_with_matches"
        );
        assert!(omitted.contains("sample.rs"), "{omitted}");
        assert!(
            !omitted.contains("fn main"),
            "files_with_matches must not leak matching lines: {omitted}"
        );

        // CLAIM: ""content" shows matching lines".
        let content = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"main", "output_mode":"content"}),
            &|| false,
        )
        .unwrap();
        assert!(content.contains("fn main() {}"), "{content}");

        // CLAIM: ""count" shows match counts".
        let count = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"alpha|beta", "output_mode":"count"}),
            &|| false,
        )
        .unwrap();
        assert!(count.contains("notes.txt:2"), "{count}");

        // CLAIM: "Filter files with 鈥?type parameter (e.g. "js", "py", "rust")".
        // `type` must actually restrict, and `rust` must be a working rg type name.
        let typed = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"alpha|beta|main", "type":"rust"}),
            &|| false,
        )
        .unwrap();
        assert!(typed.contains("sample.rs"), "{typed}");
        assert!(
            !typed.contains("notes.txt"),
            "type:rust must exclude .txt: {typed}"
        );

        // CLAIM: "Multiline matching: By default patterns match within single
        // lines only. For cross-line patterns 鈥?use `multiline: true`". Both
        // halves, from one pattern that spans a newline.
        std::fs::write(root.path().join("pair.txt"), "start\nend\n").unwrap();
        let workspace = Workspace::new(root.path(), &[]).unwrap();
        let single_line = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"start.*end", "output_mode":"files_with_matches"}),
            &|| false,
        )
        .unwrap();
        assert!(
            !single_line.contains("pair.txt"),
            "the default must NOT match across lines: {single_line}"
        );
        let crossed = execute(
            &workspace,
            "Grep",
            &json!({"pattern":"start.*end", "output_mode":"files_with_matches", "multiline": true}),
            &|| false,
        )
        .unwrap();
        assert!(
            crossed.contains("pair.txt"),
            "multiline:true must match across lines: {crossed}"
        );
    }

    /// A checkout-shaped tree: `<root>/target/debug/codeness[.exe]` beside
    /// `<root>/src/utils/vendor/ripgrep/<tag>/rg[.exe]`. Built under
    /// `crate::test_support`'s non-repository scratch root so the resolver's
    /// ancestor walk cannot reach THIS checkout's vendored tree and answer for
    /// the fixture.
    fn fake_checkout(root: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let tag = crate::ripgrep::platform_tag().expect("this test host has a vendored directory");
        let vendor = root
            .join("src")
            .join("utils")
            .join("vendor")
            .join("ripgrep")
            .join(tag);
        std::fs::create_dir_all(&vendor).unwrap();
        let binary = vendor.join(if cfg!(windows) { "rg.exe" } else { "rg" });
        std::fs::write(&binary, b"stub").unwrap();
        let bin_dir = root.join("target").join("debug");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let exe = bin_dir.join(if cfg!(windows) {
            "codeness.exe"
        } else {
            "codeness"
        });
        std::fs::write(&exe, b"stub").unwrap();
        (exe, binary)
    }

    /// Legacy's order pinned where Grep/Glob consume it: the vendored binary
    /// wins when it exists, even with a working `rg` on `PATH`, and the same
    /// resolver answers `rg` from `PATH` once the vendored file is gone.
    ///
    /// `execute` reads [`crate::ripgrep::config`] (a process-wide `OnceLock`),
    /// so the order itself is asserted through the resolver it calls rather
    /// than by mutating this process's `PATH`.
    #[test]
    fn vendored_binary_outranks_path_rg_and_path_is_the_fallback() {
        let root = crate::test_support::tempdir();
        let (exe, vendored) = fake_checkout(root.path());
        // A real `rg`-named file on PATH too, so preference decides - not
        // absence.
        let path_dir = root.path().join("path-bin");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::write(
            path_dir.join(if cfg!(windows) { "rg.exe" } else { "rg" }),
            b"stub",
        )
        .unwrap();
        let path_var = path_dir.into_os_string();
        let env = crate::ripgrep::Environment {
            exe: Some(&exe),
            path_var: Some(&path_var),
            ..crate::ripgrep::Environment::default()
        };

        let chosen = crate::ripgrep::resolve(&env);
        assert_eq!(chosen.mode, crate::ripgrep::Mode::Builtin, "{chosen:?}");
        assert_eq!(chosen.command, vendored.display().to_string());
        assert_eq!(crate::ripgrep::doctor_label(&chosen), "vendor");

        std::fs::remove_file(&vendored).unwrap();
        let fallback = crate::ripgrep::resolve(&env);
        assert_eq!(fallback.mode, crate::ripgrep::Mode::System, "{fallback:?}");
        assert_eq!(fallback.command, "rg");
        assert_eq!(crate::ripgrep::doctor_label(&fallback), "rg");
    }

    /// The clean-host failure: with neither the vendored binary nor `rg` on
    /// `PATH`, the message names BOTH locations and the current choice, rather
    /// than relaying the spawn's bare "program not found". A host that has
    /// only the vendored binary passes the probe, which is the whole point of
    /// preferring it.
    #[test]
    fn missing_ripgrep_error_names_both_looked_for_locations() {
        let root = crate::test_support::tempdir();
        let empty = root.path().join("empty-bin");
        std::fs::create_dir_all(&empty).unwrap();
        let path_var = empty.into_os_string();
        let env = crate::ripgrep::Environment {
            path_var: Some(&path_var),
            ..crate::ripgrep::Environment::default()
        };

        let bare = crate::ripgrep::Config {
            mode: crate::ripgrep::Mode::System,
            command: "rg".to_owned(),
            args: Vec::new(),
        };
        assert!(!crate::ripgrep::command_exists(&bare, &env));
        let message = ensure_ripgrep_available(&bare, &env)
            .expect_err("an empty PATH has no rg")
            .to_string();
        assert!(message.contains("not found"), "{message}");
        // Location 1: the vendored tree, spelled out with this host's tag.
        assert!(
            message.contains("src/utils/vendor/ripgrep"),
            "the message must name the vendored location: {message}"
        );
        if let Some(tag) = crate::ripgrep::platform_tag() {
            assert!(
                message.contains(tag),
                "the vendored location must carry the {tag} directory: {message}"
            );
        }
        // Location 2: the PATH arm.
        assert!(
            message.contains("PATH"),
            "the message must name the PATH fallback: {message}"
        );
        // And the override, which is the one fix a user can apply directly.
        assert!(message.contains("CODENESS_RIPGREP_PATH"), "{message}");

        // The clean-host case the vendored binary exists for: nothing on PATH,
        // but the static binary passes the same probe.
        let (_, vendored) = fake_checkout(root.path());
        let builtin = crate::ripgrep::Config {
            mode: crate::ripgrep::Mode::Builtin,
            command: vendored.display().to_string(),
            args: Vec::new(),
        };
        assert!(
            ensure_ripgrep_available(&builtin, &env).is_ok(),
            "a vendored binary alone must satisfy the availability check"
        );
    }

    /// The retry stays keyed on ripgrep's wording, and that wording is the one
    /// the vendored 14.1.1 emits - so the vendored identity is exactly what
    /// keeps this path reachable. Only the invariant prefix is matched because
    /// the tail after the colon is the localized OS message.
    #[test]
    fn the_vendored_sort_rejection_is_what_selects_the_retry() {
        // Measured shape (`.loop/windows-align/DEFECT-vendored-rg-sort.md`);
        // the tail is "Access is denied. (os error 5)" on an English host and
        // the same os error localized on this one.
        let measured =
            "rg: sorting by last modified isn't supported: Access is denied. (os error 5)";
        assert!(is_sort_rejection(measured));
        assert!(is_sort_rejection(
            "rg: sorting by last modified isn't supported: (os error 5)"
        ));
        // A host whose rg accepts the flag emits no such line, and an ordinary
        // search failure must not be mistaken for the sort rejection.
        assert!(!is_sort_rejection(""));
        assert!(!is_sort_rejection("regex parse error:\n    a(b"));
        assert!(!is_sort_rejection(
            "rg: error parsing glob 'x': unclosed alternate group"
        ));
    }

    /// The retry is the first attempt minus exactly `--sort=modified`, and it
    /// runs the binary the resolver picked - the vendored absolute path on a
    /// host without ripgrep on `PATH`, never a hard-coded `rg`.
    #[test]
    fn the_retry_runs_the_resolved_binary_without_the_sort_flag() {
        use std::ffi::OsStr;
        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(root.path(), &[]).unwrap();
        let vendored = "C:/fake/src/utils/vendor/ripgrep/x64-win32/rg.exe";
        let rg = crate::ripgrep::Config {
            mode: crate::ripgrep::Mode::Builtin,
            command: vendored.to_owned(),
            args: Vec::new(),
        };
        let retry = glob_retry_command(&rg, &workspace, "*.txt", Path::new("."));
        assert_eq!(retry.get_program(), OsStr::new(vendored));
        let args: Vec<String> = retry
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        assert!(
            !args.iter().any(|argument| argument == "--sort=modified"),
            "the retry must drop the flag the vendored binary rejected: {args:?}"
        );
        assert!(args.contains(&"--files".to_owned()), "{args:?}");
        assert_eq!(args.last().map(String::as_str), Some("."), "{args:?}");
        // The flag list itself: the legacy argv with the one flag removed.
        assert_eq!(glob_rg_args_without_sort(), ["--files", "-g"]);
        let without_flag: Vec<&str> = glob_rg_args()
            .into_iter()
            .filter(|argument| *argument != "--sort=modified")
            .collect();
        assert_eq!(without_flag, glob_rg_args_without_sort());
    }
}
