//! Port of `src/utils/sandbox/sandbox-adapter.ts` (890 non-empty legacy lines)
//! and `src/utils/sandbox/sandbox-ui-utils.ts` (11) -- the offline-testable
//! core of the `sandbox` subsystem.
//!
//! What is ported (all offline-testable, differentially verified against the
//! live TypeScript):
//!
//! - `permissionRuleValueFromString` / `permissionRuleExtractPrefix` (the two
//!   local permission-rule parsers).
//! - `resolvePathPatternForSandbox` (CC `//path` and settings-relative `/path`
//!   conventions) and `resolveSandboxFilesystemPath` (standard path semantics,
//!   fix for #30067) on top of a faithful port of Node's `path` module
//!   (`win32` and `posix` `normalize`/`resolve`/`join`/`isAbsolute`,
//!   transcribed from node v24.19.0 `lib/path.js`) and `expandPath` from
//!   `src/utils/path.ts` (including `posixPathToWindowsPath` from
//!   `src/utils/windowsPaths.ts`).
//! - Every settings-derived predicate: `getSandboxEnabledSetting`,
//!   `isAutoAllowBashIfSandboxedEnabled`, `areUnsandboxedCommandsAllowed`,
//!   `isSandboxRequired`, `isPlatformInEnabledList`, `isSandboxingEnabled`,
//!   `getSandboxUnavailableReason` (verbatim texts),
//!   `getLinuxGlobPatternWarnings`, `areSandboxSettingsLockedByPolicy`
//!   (`!== undefined` semantics -- JSON `null` counts as set),
//!   `shouldAllowManagedSandboxDomainsOnly`, `shouldAllowManagedReadPathsOnly`.
//! - `convertToSandboxRuntimeConfig` -- the whole settings -> runtime-config
//!   transform, including the bare-git-repo stat probe, the worktree
//!   allowWrite entry, additional-directory Set semantics, per-source path
//!   resolution, WebFetch `domain:` extraction, and the exact array orders.
//! - `setSandboxSettings` merge, `getExcludedCommands`,
//!   `addToExcludedCommands`, `detectWorktreeMainRepoPath`,
//!   `scrubBareGitRepoFiles`, and `removeSandboxViolationTags`.
//!
//! Seams (peer-owned machinery the adapter reads ambiently in legacy):
//!
//! - `SandboxEnv` replaces `getSettingsForSource`/`getSettingsFilePathForSource`
//!   /`getSettingsRootPathForSource`/`getManagedSettingsDropInDir`/
//!   `getClaudeTempDir`/`getCwdState`/`getOriginalCwd`/
//!   `getAdditionalDirectoriesForClaudeMd`/`ripgrepCommand`/`statSync`. The
//!   peer computes those exact values (they are all one-liners in the legacy
//!   tree) and passes them in.
//! - `SandboxState` replaces the two module-level mutable globals
//!   (`worktreeMainRepoPath`, `bareGitRepoScrubPaths`), which the legacy
//!   adapter mutates inside `convertToSandboxRuntimeConfig`.
//! - `detect_worktree_main_repo_path_with_reader` and the `paths_exist` hook
//!   make the `statSync`/`readFile` probes injectable for tests and the
//!   differential probe.
//! - NOT ported (runtime calls into `@anthropic-ai/sandbox-runtime`, the
//!   peer's async wiring territory): `initialize`, `wrapWithSandbox`,
//!   `refreshConfig`, `reset`, `checkDependencies`, `isSupportedPlatform`,
//!   the violation store and every direct `BaseSandboxManager.*` forward.
//!   `is_sandboxing_enabled` / `get_sandbox_unavailable_reason` take the
//!   platform-support and dependency-check results as parameters, which is
//!   exactly how the legacy adapter consumes them.
//!
//! Documented fidelity limits (see also the differential probe
//! `.loop/handoff/sandbox-diff/`):
//!
//! - `String.prototype.normalize('NFC')` calls in `expandPath` are skipped
//!   (no unicode-normalization dependency; same decision as the round-13
//!   teleport port). Behaviour is identical for already-NFC inputs.
//! - Node path functions index by UTF-16 code units; this port indexes by
//!   `char`. Identical for BMP input; astral characters in paths can shift
//!   index arithmetic (never seen in real path input).
//! - Everything here is string/`char`-based, like the legacy code; Windows
//!   vs POSIX semantics are selected by `host_windows` rather than by the
//!   host the binary runs on.
//! - Merged-settings objects returned as `serde_json::Value` keep exact
//!   values but their object key order is serde_json's map order, not JS
//!   insertion order (workspace has no `preserve_order`); the legacy write
//!   path's serialization order for settings files is the peer's call.
//! - `SandboxSettingsOptions` values are `Option<bool>`; a JSON `null`
//!   option value (invalid input per the legacy TypeScript types) is treated
//!   as absent rather than written through as `null`.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

// ============================================================================
// Platform + setting sources
// ============================================================================

/// `Platform` from `src/utils/platform.ts`, reduced to the Windows-only
/// build: only `Windows` exists; every other platform's code path was
/// deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Windows,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        "windows"
    }
}

/// `SETTING_SOURCES` from `src/utils/settings/constants.ts`, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum SettingSource {
    User,
    Project,
    Local,
    Flag,
    Policy,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SETTING_SOURCES: [SettingSource; 5] = [
    SettingSource::User,
    SettingSource::Project,
    SettingSource::Local,
    SettingSource::Flag,
    SettingSource::Policy,
];

impl SettingSource {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> &'static str {
        match self {
            SettingSource::User => "userSettings",
            SettingSource::Project => "projectSettings",
            SettingSource::Local => "localSettings",
            SettingSource::Flag => "flagSettings",
            SettingSource::Policy => "policySettings",
        }
    }

    pub const fn index(self) -> usize {
        match self {
            SettingSource::User => 0,
            SettingSource::Project => 1,
            SettingSource::Local => 2,
            SettingSource::Flag => 3,
            SettingSource::Policy => 4,
        }
    }
}

/// Tool-name constants the adapter imports.
pub const BASH_TOOL_NAME: &str = "Bash";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const FILE_EDIT_TOOL_NAME: &str = "Edit";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const FILE_READ_TOOL_NAME: &str = "Read";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const WEB_FETCH_TOOL_NAME: &str = "WebFetch";

// ============================================================================
// JS string semantics
// ============================================================================

/// The exact 25 BMP code points `String.prototype.trim` strips (ECMA-262).
/// Differs from Rust's `char::is_whitespace` at U+0085 (Rust strips, JS
/// keeps) and U+FEFF (JS strips, Rust keeps).
pub fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'
            | ' '
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

/// The four JS line terminators (what `.` in a regex without `/s` refuses to
/// match, and what `/m` treats as line boundaries).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_js_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// JS `String.prototype.trim`.
pub fn js_trim(s: &str) -> &str {
    let start = s.find(|c| !is_js_whitespace(c)).unwrap_or(s.len());
    if start == s.len() {
        return "";
    }
    let end = s
        .rfind(|c| !is_js_whitespace(c))
        .map(|i| i + s[i..].chars().next().map(char::len_utf8).unwrap_or(1))
        .unwrap_or(start);
    &s[start..end]
}

fn chars_of(s: &str) -> Vec<char> {
    s.chars().collect()
}

/// JS truthiness (ECMAScript ToBoolean).
pub fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

// ============================================================================
// Node `path` module -- win32 and posix (lib/path.js v24.19.0)
// ============================================================================

fn is_path_separator(c: char) -> bool {
    c == '/' || c == '\\'
}

fn is_posix_path_separator(c: char) -> bool {
    c == '/'
}

fn is_windows_device_root(c: char) -> bool {
    c.is_ascii_alphabetic()
}

const WINDOWS_RESERVED_NAMES: [&str; 28] = [
    "CON",
    "PRN",
    "AUX",
    "NUL",
    "COM1",
    "COM2",
    "COM3",
    "COM4",
    "COM5",
    "COM6",
    "COM7",
    "COM8",
    "COM9",
    "LPT1",
    "LPT2",
    "LPT3",
    "LPT4",
    "LPT5",
    "LPT6",
    "LPT7",
    "LPT8",
    "LPT9",
    "COM\u{b9}",
    "COM\u{b2}",
    "COM\u{b3}",
    "LPT\u{b9}",
    "LPT\u{b2}",
    "LPT\u{b3}",
];

/// `isWindowsReservedName(path, colonIndex)` -- `slice(path, 0, colonIndex)`
/// with JS slice semantics (a negative `colonIndex`, i.e. "no colon", means
/// "all but the last char").
fn is_windows_reserved_name(s: &str, colon_index: isize) -> bool {
    let count = s.chars().count() as isize;
    let end = if colon_index < 0 {
        (count + colon_index).max(0) as usize
    } else {
        colon_index as usize
    };
    let device_part: String = s.chars().take(end).collect::<String>().to_uppercase();
    WINDOWS_RESERVED_NAMES.contains(&device_part.as_str())
}

/// JS `str.slice(start)` / `str.slice(start, end)` with negative-is-from-end.
fn js_slice_chars(s: &[char], start: isize, end: Option<isize>) -> String {
    let len = s.len() as isize;
    let norm = |i: isize| -> isize { if i < 0 { (len + i).max(0) } else { i.min(len) } };
    let a = norm(start);
    let b = end.map(norm).unwrap_or(len);
    if a >= b {
        return String::new();
    }
    s[a as usize..b as usize].iter().collect()
}

/// `normalizeString` from lib/path.js -- resolves `.`/`..` segments.
fn normalize_string(
    path: &[char],
    allow_above_root: bool,
    separator: char,
    is_sep: fn(char) -> bool,
) -> String {
    let mut res: Vec<char> = Vec::new();
    let mut last_segment_length: isize = 0;
    let mut last_slash: isize = -1;
    let mut dots: isize = 0;
    let mut code: char = '\0';
    let len = path.len();
    for i in 0..=len {
        if i < len {
            code = path[i];
        } else if is_sep(code) {
            break;
        } else {
            code = '/';
        }

        if is_sep(code) {
            if last_slash == i as isize - 1 || dots == 1 {
                // NOOP
            } else if dots == 2 {
                let res_len = res.len() as isize;
                if res_len < 2
                    || last_segment_length != 2
                    || res[res.len() - 1] != '.'
                    || res[res.len() - 2] != '.'
                {
                    if res_len > 2 {
                        let last_slash_index = res_len - last_segment_length - 1;
                        if last_slash_index == -1 {
                            res.clear();
                            last_segment_length = 0;
                        } else {
                            res.truncate(last_slash_index as usize);
                            let last_sep_index = res.iter().rposition(|&c| c == separator);
                            last_segment_length = match last_sep_index {
                                Some(idx) => res.len() as isize - 1 - idx as isize,
                                None => res.len() as isize,
                            };
                        }
                        last_slash = i as isize;
                        dots = 0;
                        continue;
                    } else if !res.is_empty() {
                        res.clear();
                        last_segment_length = 0;
                        last_slash = i as isize;
                        dots = 0;
                        continue;
                    }
                }
                if allow_above_root {
                    if !res.is_empty() {
                        res.push(separator);
                    }
                    res.push('.');
                    res.push('.');
                    last_segment_length = 2;
                }
            } else {
                if !res.is_empty() {
                    res.push(separator);
                }
                let slice_start = (last_slash + 1).max(0) as usize;
                res.extend_from_slice(&path[slice_start.min(i as usize)..i]);
                last_segment_length = i as isize - last_slash - 1;
            }
            last_slash = i as isize;
            dots = 0;
        } else if code == '.' && dots != -1 {
            dots += 1;
        } else {
            dots = -1;
        }
    }
    res.into_iter().collect()
}

/// `path.posix` (the subset the adapter uses).
pub mod path_posix {
    use super::*;

    pub fn normalize(path: &str) -> String {
        if path.is_empty() {
            return ".".to_string();
        }
        let p = chars_of(path);
        let is_absolute = p.first() == Some(&'/');
        let trailing_separator = p.last() == Some(&'/');
        let mut normalized = normalize_string(&p, !is_absolute, '/', is_posix_path_separator);
        if normalized.is_empty() {
            if is_absolute {
                return "/".to_string();
            }
            return if trailing_separator { "./" } else { "." }.to_string();
        }
        if trailing_separator {
            normalized.push('/');
        }
        if is_absolute {
            format!("/{normalized}")
        } else {
            normalized
        }
    }

    /// `posix.resolve(...args)`. `cwd_posix` is the already-posix-converted
    /// cwd the legacy code obtains from `process.cwd()` (via the module's
    /// `posixCwd` helper, which truncates a Windows drive prefix).
    pub fn resolve(args: &[&str], cwd_posix: &str) -> String {
        if args.is_empty() || (args.len() == 1 && (args[0].is_empty() || args[0] == ".")) {
            if cwd_posix.starts_with('/') {
                return cwd_posix.to_string();
            }
        }
        let mut resolved_path = String::new();
        let mut resolved_absolute = false;
        for path in args.iter().rev() {
            if resolved_absolute {
                break;
            }
            if path.is_empty() {
                continue;
            }
            resolved_path = format!("{path}/{resolved_path}");
            resolved_absolute = path.starts_with('/');
        }
        if !resolved_absolute {
            resolved_path = format!("{cwd_posix}/{resolved_path}");
            resolved_absolute = cwd_posix.starts_with('/');
        }
        let resolved = normalize_string(
            &chars_of(&resolved_path),
            !resolved_absolute,
            '/',
            is_posix_path_separator,
        );
        if resolved_absolute {
            format!("/{resolved}")
        } else if !resolved.is_empty() {
            resolved
        } else {
            ".".to_string()
        }
    }

    pub fn is_absolute(path: &str) -> bool {
        path.starts_with('/')
    }

    pub fn join(args: &[&str]) -> String {
        let parts: Vec<&str> = args.iter().copied().filter(|a| !a.is_empty()).collect();
        if parts.is_empty() {
            return ".".to_string();
        }
        normalize(&parts.join("/"))
    }
}

/// `path.win32` (the subset the adapter uses).
pub mod path_win32 {
    use super::*;

    pub fn is_absolute(path: &str) -> bool {
        let p = chars_of(path);
        let len = p.len();
        if len == 0 {
            return false;
        }
        is_path_separator(p[0])
            || (len > 2 && is_windows_device_root(p[0]) && p[1] == ':' && is_path_separator(p[2]))
    }

    pub fn normalize(path: &str) -> String {
        let p = chars_of(path);
        let len = p.len();
        if len == 0 {
            return ".".to_string();
        }
        let mut root_end: usize = 0;
        let mut device: Option<String> = None;
        let mut is_absolute = false;
        let code = p[0];

        if len == 1 {
            return if is_posix_path_separator(code) {
                "\\".to_string()
            } else {
                path.to_string()
            };
        }
        if is_path_separator(code) {
            is_absolute = true;
            if is_path_separator(p[1]) {
                let mut j = 2;
                let mut last = j;
                while j < len && !is_path_separator(p[j]) {
                    j += 1;
                }
                if j < len && j != last {
                    let first_part: String = p[last..j].iter().collect();
                    last = j;
                    while j < len && is_path_separator(p[j]) {
                        j += 1;
                    }
                    if j < len && j != last {
                        last = j;
                        while j < len && !is_path_separator(p[j]) {
                            j += 1;
                        }
                        if j == len || j != last {
                            if first_part == "." || first_part == "?" {
                                device = Some(format!("\\\\{first_part}"));
                                root_end = 4;
                                let colon_index = p.iter().position(|&c| c == ':');
                                if let Some(ci) = colon_index {
                                    // JS: slice(path, 4, colonIndex + 1)
                                    if ci + 1 > 4 {
                                        let possible_device: String = p[4..=ci].iter().collect();
                                        if is_windows_reserved_name(
                                            &possible_device,
                                            possible_device.chars().count() as isize - 1,
                                        ) {
                                            device = Some(format!("\\\\?\\{possible_device}"));
                                            root_end = 4 + possible_device.chars().count();
                                        }
                                    }
                                }
                            } else if j == len {
                                let tail: String = p[last..].iter().collect();
                                return format!("\\\\{first_part}\\{tail}\\");
                            } else {
                                let share: String = p[last..j].iter().collect();
                                device = Some(format!("\\\\{first_part}\\{share}"));
                                root_end = j;
                            }
                        }
                    }
                }
            } else {
                root_end = 1;
            }
        } else {
            let colon_index = p.iter().position(|&c| c == ':');
            if let Some(ci) = colon_index {
                if ci > 0 {
                    if is_windows_device_root(code) && ci == 1 {
                        device = Some(p[0..2].iter().collect());
                        root_end = 2;
                        if len > 2 && is_path_separator(p[2]) {
                            is_absolute = true;
                            root_end = 3;
                        }
                    } else if is_windows_reserved_name(path, ci as isize) {
                        device = Some(p[0..=ci].iter().collect());
                        root_end = ci + 1;
                    }
                }
            }
        }

        let mut tail = if root_end < len {
            normalize_string(&p[root_end..], !is_absolute, '\\', is_path_separator)
        } else {
            String::new()
        };
        if tail.is_empty() && !is_absolute {
            tail = ".".to_string();
        }
        if !tail.is_empty() && is_path_separator(p[len - 1]) {
            tail.push('\\');
        }
        if !is_absolute && device.is_none() && path.contains(':') {
            let tail_chars = chars_of(&tail);
            if tail_chars.len() >= 2
                && is_windows_device_root(tail_chars[0])
                && tail_chars[1] == ':'
            {
                return format!(".\\{tail}");
            }
            let mut index = p.iter().position(|&c| c == ':');
            while let Some(idx) = index {
                if idx == len - 1 || is_path_separator(p[idx + 1]) {
                    return format!(".\\{tail}");
                }
                index = p[idx + 1..]
                    .iter()
                    .position(|&c| c == ':')
                    .map(|i| i + idx + 1);
            }
        }
        let colon_index = p.iter().position(|&c| c == ':');
        if is_windows_reserved_name(path, colon_index.map(|c| c as isize).unwrap_or(-1)) {
            let device_str = device.clone().unwrap_or_default();
            return format!(".\\{device_str}{tail}");
        }
        match device {
            None => {
                if is_absolute {
                    format!("\\{tail}")
                } else {
                    tail
                }
            }
            Some(d) => {
                if is_absolute {
                    format!("{d}\\{tail}")
                } else {
                    format!("{d}{tail}")
                }
            }
        }
    }

    /// `win32.resolve(...args)`. `cwd` is `process.cwd()`;
    /// `drive_cwd_lookup` is `process.env['=' + device]`.
    pub fn resolve(
        args: &[&str],
        cwd: &str,
        host_is_windows: bool,
        drive_cwd_lookup: Option<&dyn Fn(&str) -> Option<String>>,
    ) -> String {
        if args.is_empty()
            || (args.len() == 1
                && (args[0].is_empty() || args[0] == ".")
                && cwd.starts_with(is_path_separator))
        {
            if !host_is_windows {
                return cwd.replace('/', "\\");
            }
            return cwd.to_string();
        }

        let mut resolved_device = String::new();
        let mut resolved_tail = String::new();
        let mut resolved_absolute = false;

        let mut index: isize = args.len() as isize - 1;
        while index >= -1 {
            let path: String = if index >= 0 {
                let arg = args[index as usize];
                if arg.is_empty() {
                    index -= 1;
                    continue;
                }
                arg.to_string()
            } else if resolved_device.is_empty() {
                cwd.to_string()
            } else {
                // Drive-specific cwd: process.env['=' + device] || cwd, with
                // the legacy sanity check falling back to the drive root.
                let env_path = drive_cwd_lookup
                    .and_then(|f| f(&resolved_device))
                    .filter(|s| !s.is_empty());
                let candidate = env_path.unwrap_or_else(|| cwd.to_string());
                let head: String = candidate.chars().take(2).collect();
                if head.to_lowercase() != resolved_device.to_lowercase()
                    && candidate.chars().nth(2) == Some('\\')
                {
                    format!("{resolved_device}\\")
                } else {
                    candidate
                }
            };
            let path = path.as_str();

            let p = chars_of(path);
            let len = p.len();
            let mut root_end: usize = 0;
            let mut device = String::new();
            let mut is_absolute = false;
            let code = p.first().copied().unwrap_or('\0');

            if len == 1 {
                if is_path_separator(code) {
                    root_end = 1;
                    is_absolute = true;
                }
            } else if len > 1 && is_path_separator(code) {
                is_absolute = true;
                if is_path_separator(p[1]) {
                    let mut j = 2;
                    let mut last = j;
                    while j < len && !is_path_separator(p[j]) {
                        j += 1;
                    }
                    if j < len && j != last {
                        let first_part: String = p[last..j].iter().collect();
                        last = j;
                        while j < len && is_path_separator(p[j]) {
                            j += 1;
                        }
                        if j < len && j != last {
                            last = j;
                            while j < len && !is_path_separator(p[j]) {
                                j += 1;
                            }
                            if j == len || j != last {
                                if first_part != "." && first_part != "?" {
                                    let share: String = p[last..j].iter().collect();
                                    device = format!("\\\\{first_part}\\{share}");
                                    root_end = j;
                                } else {
                                    device = format!("\\\\{first_part}");
                                    root_end = 4;
                                }
                            }
                        }
                    }
                } else {
                    root_end = 1;
                }
            } else if len > 1 && is_windows_device_root(code) && p[1] == ':' {
                device = p[0..2].iter().collect();
                root_end = 2;
                if len > 2 && is_path_separator(p[2]) {
                    is_absolute = true;
                    root_end = 3;
                }
            }

            if !device.is_empty() {
                if !resolved_device.is_empty() {
                    if device.to_lowercase() != resolved_device.to_lowercase() {
                        // This path points to another device so it is not applicable
                        index -= 1;
                        continue;
                    }
                } else {
                    resolved_device = device.clone();
                }
            }

            if resolved_absolute {
                if !resolved_device.is_empty() {
                    break;
                }
            } else {
                let rest: String = p[root_end.min(len)..].iter().collect();
                resolved_tail = format!("{rest}\\{resolved_tail}");
                resolved_absolute = is_absolute;
                if is_absolute && !resolved_device.is_empty() {
                    break;
                }
            }
            index -= 1;
        }

        resolved_tail = normalize_string(
            &chars_of(&resolved_tail),
            !resolved_absolute,
            '\\',
            is_path_separator,
        );

        if resolved_absolute {
            format!("{resolved_device}\\{resolved_tail}")
        } else {
            let out = format!("{resolved_device}{resolved_tail}");
            if out.is_empty() { ".".to_string() } else { out }
        }
    }

    pub fn join(args: &[&str]) -> String {
        let parts: Vec<&str> = args.iter().copied().filter(|a| !a.is_empty()).collect();
        if parts.is_empty() {
            return ".".to_string();
        }
        let first_part = parts[0];
        let mut joined = parts.join("\\");

        let mut needs_replace = true;
        let mut slash_count = 0usize;
        let first_chars = chars_of(first_part);
        if first_chars.first().copied().is_some_and(is_path_separator) {
            slash_count += 1;
            let first_len = first_chars.len();
            if first_len > 1 && is_path_separator(first_chars[1]) {
                slash_count += 1;
                if first_len > 2 {
                    if is_path_separator(first_chars[2]) {
                        slash_count += 1;
                    } else {
                        needs_replace = false;
                    }
                }
            }
        }
        if needs_replace {
            let joined_chars = chars_of(&joined);
            while slash_count < joined_chars.len() && is_path_separator(joined_chars[slash_count]) {
                slash_count += 1;
            }
            if slash_count >= 2 {
                let rest: String = joined_chars[slash_count..].iter().collect();
                joined = format!("\\{rest}");
            }
        }

        // Skip normalization when reserved device names are present.
        let mut parts_vec: Vec<String> = Vec::new();
        let mut part = String::new();
        for ch in chars_of(&joined) {
            if ch == '\\' {
                if !part.is_empty() {
                    parts_vec.push(part.clone());
                }
                part.clear();
            } else {
                part.push(ch);
            }
        }
        if !part.is_empty() {
            parts_vec.push(part);
        }
        let has_reserved = parts_vec.iter().any(|p| {
            p.chars()
                .position(|c| c == ':')
                .is_some_and(|ci| is_windows_reserved_name(p, ci as isize))
        });
        if has_reserved {
            return joined.replace('/', "\\");
        }
        normalize(&joined)
    }
}

/// Helpers selecting host path semantics (Node on the host the binary runs
/// on). All the adapter's `resolve`/`join`/`normalize`/`isAbsolute` calls go
/// through these.
pub fn host_normalize(path: &str, host_windows: bool) -> String {
    if host_windows {
        path_win32::normalize(path)
    } else {
        path_posix::normalize(path)
    }
}

pub fn host_is_absolute(path: &str, host_windows: bool) -> bool {
    if host_windows {
        path_win32::is_absolute(path)
    } else {
        path_posix::is_absolute(path)
    }
}

/// `resolve(...)` with the host's semantics. `cwd` is `process.cwd()`; for
/// the win32 variant `cwd` must be a Windows path, for posix a posix path
/// (the legacy `posixCwd()` conversion is the caller's, one line upstream).
pub fn host_resolve(args: &[&str], cwd: &str, host_windows: bool) -> String {
    if host_windows {
        path_win32::resolve(args, cwd, true, None)
    } else {
        path_posix::resolve(args, cwd)
    }
}

pub fn host_join(args: &[&str], host_windows: bool) -> String {
    if host_windows {
        path_win32::join(args)
    } else {
        path_posix::join(args)
    }
}

/// `posixPathToWindowsPath` from `src/utils/windowsPaths.ts` (pure inner fn;
/// the legacy memoizeWithLRU wrapper is behaviour-neutral).
pub fn posix_path_to_windows_path(posix_path: &str) -> String {
    if posix_path.starts_with("//") {
        return posix_path.replace('/', "\\");
    }
    let p = chars_of(posix_path);
    // /^\/cygdrive\/([A-Za-z])(\/|$)/
    if p.len() >= 11
        && p[0] == '/'
        && posix_path[1..].starts_with("cygdrive/")
        && p[10].is_ascii_alphabetic()
        && (p.len() == 11 || p[11] == '/')
    {
        let letter = p[10].to_ascii_uppercase();
        let rest = js_slice_chars(&p, 11, None);
        let rest = if rest.is_empty() {
            "\\".to_string()
        } else {
            rest.replace('/', "\\")
        };
        return format!("{letter}:{rest}");
    }
    // /^\/([A-Za-z])(\/|$)/
    if p.len() >= 2 && p[0] == '/' && p[1].is_ascii_alphabetic() && (p.len() == 2 || p[2] == '/') {
        let letter = p[1].to_ascii_uppercase();
        let rest = js_slice_chars(&p, 2, None);
        let rest = if rest.is_empty() {
            "\\".to_string()
        } else {
            rest.replace('/', "\\")
        };
        return format!("{letter}:{rest}");
    }
    posix_path.replace('/', "\\")
}

/// `expandPath` from `src/utils/path.ts`. Errors carry the legacy texts
/// (`'Path contains null bytes'`). NFC normalization is skipped (module docs).
/// `base_dir` corresponds to `baseDir` (the adapter always passes one);
/// `cwd` is `process.cwd()`, used only if `base_dir` itself is relative.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn expand_path(
    path: &str,
    base_dir: &str,
    cwd: &str,
    homedir: &str,
    host_windows: bool,
) -> Result<String, String> {
    if path.contains('\0') || base_dir.contains('\0') {
        return Err("Path contains null bytes".to_string());
    }
    let trimmed_path = js_trim(path);
    if trimmed_path.is_empty() {
        return Ok(host_normalize(base_dir, host_windows));
    }
    if trimmed_path == "~" {
        return Ok(homedir.to_string());
    }
    if trimmed_path.starts_with("~/") {
        return Ok(host_join(&[homedir, &trimmed_path[2..]], host_windows));
    }
    let mut processed_path = trimmed_path.to_string();
    let pc = chars_of(trimmed_path);
    if host_windows && pc.len() >= 3 && pc[0] == '/' && pc[1].is_ascii_alphabetic() && pc[2] == '/'
    {
        processed_path = posix_path_to_windows_path(trimmed_path);
    }
    if host_is_absolute(&processed_path, host_windows) {
        return Ok(host_normalize(&processed_path, host_windows));
    }
    Ok(host_resolve(
        &[base_dir, &processed_path],
        cwd,
        host_windows,
    ))
}

// ============================================================================
// Settings view (JS property-access semantics over serde_json::Value)
// ============================================================================

/// Read-only view over a settings JSON value with the exact short-circuit
/// semantics of the legacy `settings?.x?.y` chains: an absent key or a JSON
/// `null` anywhere along the path yields "undefined" (None); a JSON `null` at
/// the final key yields `Some(Value::Null)`.
#[derive(Clone, Debug)]
pub struct SettingsView {
    value: Value,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl SettingsView {
    pub fn new(value: Value) -> Self {
        Self { value }
    }

    /// Parses a settings JSON document. Invalid JSON yields an empty view
    /// (the peer's settings loader guarantees parsed JSON before this point).
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn from_json_str(text: &str) -> Self {
        Self::new(serde_json::from_str(text).unwrap_or(Value::Null))
    }

    pub fn as_value(&self) -> &Value {
        &self.value
    }

    pub fn get(&self, path: &[&str]) -> Option<&Value> {
        let mut current = &self.value;
        for key in path {
            match current {
                Value::Object(map) => current = map.get(*key)?,
                _ => return None,
            }
        }
        Some(current)
    }

    /// `X || []` over a string array. Non-array values (invalid per the zod
    /// settings schema) yield `[]`; non-string elements are skipped.
    pub fn string_array(&self, path: &[&str]) -> Vec<String> {
        match self.get(path) {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// `X ?? default` with the raw value passed through when present and
    /// non-null (JS `??` does not coerce; typed callers use `js_truthy`).
    pub fn js_or(&self, path: &[&str], default: Value) -> Value {
        match self.get(path) {
            None | Some(Value::Null) => default,
            Some(v) => v.clone(),
        }
    }

    /// `X ?? default`, then JS truthiness.
    pub fn nullable_bool(&self, path: &[&str], default: bool) -> bool {
        match self.get(path) {
            None | Some(Value::Null) => default,
            Some(v) => js_truthy(v),
        }
    }

    /// `X === true`.
    pub fn strict_true(&self, path: &[&str]) -> bool {
        matches!(self.get(path), Some(Value::Bool(true)))
    }

    /// `X` narrowed to `Option<bool>` (for typed outputs).
    pub fn opt_bool(&self, path: &[&str]) -> Option<bool> {
        match self.get(path) {
            Some(Value::Bool(b)) => Some(*b),
            _ => None,
        }
    }

    /// Raw clone of a value, `null`-at-final-key preserved as `Some(Null)`,
    /// absent/undefined path as `None`.
    pub fn value_clone(&self, path: &[&str]) -> Option<Value> {
        self.get(path).cloned()
    }

    pub fn permissions_allow(&self) -> Vec<String> {
        self.string_array(&["permissions", "allow"])
    }

    pub fn permissions_deny(&self) -> Vec<String> {
        self.string_array(&["permissions", "deny"])
    }

    pub fn permissions_additional_directories(&self) -> Vec<String> {
        self.string_array(&["permissions", "additionalDirectories"])
    }
}

// ============================================================================
// Permission-rule parsing
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct PermissionRuleValue {
    pub tool_name: String,
    pub rule_content: Option<String>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
static RULE_VALUE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([^(]+)\(([^)]+)\)$").expect("rule regex"));
static RULE_PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    // JS `/^(.+):\*$/` -- `.` excludes line terminators, so the class spells
    // them out (Rust `.` would also exclude `\r`/U+2028/U+2029 only with
    // this same treatment).
    Regex::new("^([^\n\r\u{2028}\u{2029}]+):\\*$").expect("prefix regex")
});
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
static VIOLATION_TAGS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)<sandbox_violations>.*?</sandbox_violations>").expect("tags regex")
});

/// `permissionRuleValueFromString` (local copy in sandbox-adapter.ts).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn permission_rule_value_from_string(rule_string: &str) -> PermissionRuleValue {
    let Some(caps) = RULE_VALUE_RE.captures(rule_string) else {
        return PermissionRuleValue {
            tool_name: rule_string.to_string(),
            rule_content: None,
        };
    };
    let tool_name = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
    let rule_content = caps.get(2).map(|m| m.as_str()).unwrap_or_default();
    if tool_name.is_empty() || rule_content.is_empty() {
        return PermissionRuleValue {
            tool_name: rule_string.to_string(),
            rule_content: None,
        };
    }
    PermissionRuleValue {
        tool_name: tool_name.to_string(),
        rule_content: Some(rule_content.to_string()),
    }
}

/// `permissionRuleExtractPrefix` (local copy in sandbox-adapter.ts).
pub fn permission_rule_extract_prefix(permission_rule: &str) -> Option<String> {
    RULE_PREFIX_RE
        .captures(permission_rule)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
}

// ============================================================================
// Path-pattern resolution
// ============================================================================

/// `resolvePathPatternForSandbox`: `//path` -> `/path` (filesystem root);
/// `/path` -> settings-source-relative (`${root}/path`); `~/`, `./` and bare
/// relative paths pass through for sandbox-runtime's normalizer. `cwd` is
/// `process.cwd()` (only consulted if `settings_root` is relative).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn resolve_path_pattern_for_sandbox(
    pattern: &str,
    settings_root: &str,
    cwd: &str,
    host_windows: bool,
) -> String {
    if pattern.starts_with("//") {
        return pattern[1..].to_string();
    }
    if pattern.starts_with('/') && !pattern.starts_with("//") {
        return host_resolve(&[settings_root, &pattern[1..]], cwd, host_windows);
    }
    pattern.to_string()
}

/// `resolveSandboxFilesystemPath` (fix for #30067): `sandbox.filesystem.*`
/// paths use standard path semantics -- `//path` is the legacy compat escape,
/// everything else goes through `expandPath` with the settings root as base.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn resolve_sandbox_filesystem_path(
    pattern: &str,
    settings_root: &str,
    cwd: &str,
    homedir: &str,
    host_windows: bool,
) -> Result<String, String> {
    if pattern.starts_with("//") {
        return Ok(pattern[1..].to_string());
    }
    expand_path(pattern, settings_root, cwd, homedir, host_windows)
}

/// `removeSandboxViolationTags` from `sandbox-ui-utils.ts`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn remove_sandbox_violation_tags(text: &str) -> String {
    VIOLATION_TAGS_RE.replace_all(text, "").into_owned()
}

// ============================================================================
// Settings-derived predicates
// ============================================================================

/// `shouldAllowManagedSandboxDomainsOnly` (reads policySettings).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn should_allow_managed_sandbox_domains_only(policy_settings: Option<&SettingsView>) -> bool {
    policy_settings
        .map(|s| s.strict_true(&["sandbox", "network", "allowManagedDomainsOnly"]))
        .unwrap_or(false)
}

/// `shouldAllowManagedReadPathsOnly` (reads policySettings).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn should_allow_managed_read_paths_only(policy_settings: Option<&SettingsView>) -> bool {
    policy_settings
        .map(|s| s.strict_true(&["sandbox", "filesystem", "allowManagedReadPathsOnly"]))
        .unwrap_or(false)
}

/// `getSandboxEnabledSetting` -- `settings?.sandbox?.enabled ?? false`. Like
/// the legacy function (typed `boolean` but returning the raw value), this
/// passes the value through; callers use `js_truthy`.
pub fn get_sandbox_enabled_setting(settings: &SettingsView) -> Value {
    settings.js_or(&["sandbox", "enabled"], Value::Bool(false))
}

/// `isAutoAllowBashIfSandboxedEnabled` -- `?? true`, raw passthrough.
pub fn is_auto_allow_bash_if_sandboxed_enabled(settings: &SettingsView) -> Value {
    settings.js_or(&["sandbox", "autoAllowBashIfSandboxed"], Value::Bool(true))
}

/// `areUnsandboxedCommandsAllowed` -- `?? true`, raw passthrough.
pub fn are_unsandboxed_commands_allowed(settings: &SettingsView) -> Value {
    settings.js_or(&["sandbox", "allowUnsandboxedCommands"], Value::Bool(true))
}

/// `isSandboxRequired` -- JS `A && B` semantics: returns the (raw) enabled
/// value when it is falsy, else the (raw) `failIfUnavailable ?? false`.
pub fn is_sandbox_required(settings: &SettingsView) -> Value {
    let enabled = get_sandbox_enabled_setting(settings);
    if !js_truthy(&enabled) {
        return enabled;
    }
    settings.js_or(&["sandbox", "failIfUnavailable"], Value::Bool(false))
}

/// `isPlatformInEnabledList`: undocumented `sandbox.enabledPlatforms`
/// (NVIDIA rollout flag). Undefined list -> true; empty list -> false;
/// a settings read error (unrepresentable here; `None` stands in for it)
/// defaults to true, matching the legacy try/catch.
pub fn is_platform_in_enabled_list(
    initial_settings: Option<&SettingsView>,
    current_platform: Platform,
) -> bool {
    let Some(settings) = initial_settings else {
        return true;
    };
    match settings.get(&["sandbox", "enabledPlatforms"]) {
        None | Some(Value::Null) => true,
        Some(Value::Array(items)) => {
            if items.is_empty() {
                return false;
            }
            items
                .iter()
                .any(|v| v.as_str() == Some(current_platform.as_str()))
        }
        // A string has `.length` and `.includes` too: legacy behavior is
        // substring matching (an empty string is length 0 -> false).
        Some(Value::String(s)) => !s.is_empty() && s.contains(current_platform.as_str()),
        // Numbers/booleans/objects hit the legacy `.length`/`.includes`
        // TypeError and are swallowed by the try/catch -> true.
        Some(_) => true,
    }
}

/// `isSandboxingEnabled` with the base-manager inputs (`isSupportedPlatform`,
/// `checkDependencies`) injected. Returns `false` (literal) when any gate
/// fails, else the raw enabled value (legacy `return getSandboxEnabledSetting()`).
///
/// The input list is exactly the input list, and it has no runtime parameter:
/// this answers *"is a sandbox configured and could this host run one"*, never
/// *"is this session wrapping commands"*. Faithful to legacy, because legacy
/// cannot separate the two — `wrapWithSandbox` throws when
/// `isSandboxingEnabled()` is true without a completed `initialize()`
/// (`sandbox-adapter.ts:711-717`), so a `true` here always implies a wrapper.
/// The Rust build is not legacy: `install_sandbox_session` receives
/// `runtime: None` until `initialize()` is ported (`main.rs:300-308`), so its
/// gate answers `false` while this predicate answers `true`.
///
/// Nothing that *reports* the sandbox to a user may call this on its own: it
/// answers "configured", never "running". [`sandbox_status`] is the reporter --
/// it takes the runtime as its last input and renders legacy's two status arms,
/// so the `NoRuntime` gap cannot surface as `sandbox enabled`.
pub fn is_sandboxing_enabled(
    settings: &SettingsView,
    supported_platform: bool,
    dependency_check: &SandboxDependencyCheck,
    initial_settings: Option<&SettingsView>,
    current_platform: Platform,
) -> Value {
    if !supported_platform {
        return Value::Bool(false);
    }
    if !dependency_check.errors.is_empty() {
        return Value::Bool(false);
    }
    if !is_platform_in_enabled_list(initial_settings, current_platform) {
        return Value::Bool(false);
    }
    get_sandbox_enabled_setting(settings)
}

/// `SandboxDependencyCheck` from sandbox-runtime.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxDependencyCheck {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

/// `getSandboxUnavailableReason` -- verbatim legacy texts; `None` when there
/// is nothing to warn about (sandbox disabled, or it can run).
pub fn get_sandbox_unavailable_reason(
    settings: &SettingsView,
    supported_platform: bool,
    dependency_check: &SandboxDependencyCheck,
    initial_settings: Option<&SettingsView>,
    current_platform: Platform,
) -> Option<String> {
    if !js_truthy(&get_sandbox_enabled_setting(settings)) {
        return None;
    }
    if !supported_platform {
        return Some("sandbox.enabled is set but windows is not supported".into());
    }
    if !is_platform_in_enabled_list(initial_settings, current_platform) {
        return Some(format!(
            "sandbox.enabled is set but {} is not in sandbox.enabledPlatforms",
            current_platform.as_str()
        ));
    }
    if !dependency_check.errors.is_empty() {
        return Some(format!(
            "sandbox.enabled is set but dependencies are missing: {}",
            dependency_check.errors.join(", "),
        ));
    }
    None
}

// ============================================================================
// `/sandbox` status text
// ============================================================================

/// `sandbox-toggle.tsx:16`, the non-WSL1 arm. This build's [`Platform`] has
/// only `Windows`, so the `'wsl'` arm of the same ternary
/// (`'Error: Sandboxing requires WSL2. WSL1 is not supported.'`) is
/// unreachable and deliberately not represented.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SANDBOX_UNSUPPORTED_PLATFORM_MESSAGE: &str =
    "Error: Sandboxing is currently only supported on macOS, Linux, and WSL2.";

/// The three `figures` glyphs the legacy description getter picks between
/// (`src/commands/sandbox-toggle/index.ts:14-20`).
///
/// These are the portable `figures` values (`node_modules/figures/index.js:201-207`).
/// `figures` substitutes a win32 table on `process.platform === 'win32'`
/// (`:238-244`: `tick '√'`, `warning '‼'`, `circle '( )'`), and the live
/// legacy build on this machine does print the substituted glyph
/// (`bun` oracle, `NODE_ENV=test`: `"‼ sandbox disabled (⏎ to configure)"`).
/// The port standardises on the portable triple instead, which is the choice
/// `commands.rs` already made for the same three icons
/// (`SANDBOX_ICON_TICK`/`WARNING`/`CIRCLE`, `rust/commands.rs:9689-9691`) --
/// a rendering decision that belongs to whoever wires this function up, not to
/// the state machine below. Nothing in this module branches on the glyph.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const SANDBOX_STATUS_TICK: &str = "\u{2714}";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const SANDBOX_STATUS_WARNING: &str = "\u{26A0}";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const SANDBOX_STATUS_CIRCLE: &str = "\u{25EF}";

/// Which state the `/sandbox` status text reports.
///
/// Three of these are legacy states, and legacy renders all three with exactly
/// **two** status arms (`index.ts:22-30`):
///
/// - [`Enabled`](Self::Enabled) -> legacy's enabled arm.
/// - [`NotConfigured`](Self::NotConfigured) -> legacy's only other arm,
///   `sandbox disabled`.
/// - [`PlatformUnsupported`](Self::PlatformUnsupported) -> not a status arm at
///   all: `isSupportedPlatform()` false hides the command (`index.ts:39-44`)
///   and answers with the error text instead (`sandbox-toggle.tsx:14-20`).
///
/// [`RuntimeMissing`](Self::RuntimeMissing) is the one state this build adds
/// and legacy cannot be in: legacy's `initialize()` always produces a
/// `wrapWithSandbox` before `isSandboxingEnabled()` can answer `true`, and
/// `wrapWithSandbox` *throws* when it did not complete
/// (`sandbox-adapter.ts:711-717`). This build installs `runtime: None`
/// (`main.rs:300-308`), so the configured answer and the effective answer can
/// differ. It is rendered with legacy's **disabled** arm -- the arm legacy
/// itself uses for every host that cannot sandbox (`isSandboxingEnabled()`
/// fails closed on an unsupported platform and on a failed dependency check,
/// `sandbox-adapter.ts:598-610`) -- so no third status text is invented for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum SandboxStatusState {
    /// Configured, on a supported platform, dependencies present, and a runtime
    /// that can wrap. Legacy's enabled arm.
    Enabled,
    /// Configured, but this process has no sandbox runtime to wrap with.
    RuntimeMissing,
    /// `isSupportedPlatform()` false: `sandbox-toggle.tsx:14-20`.
    PlatformUnsupported,
    /// Nothing asked for a sandbox, or the dependency check / `enabledPlatforms`
    /// gate said no: legacy's `sandbox disabled` arm.
    NotConfigured,
}

/// The rendered `/sandbox` status line plus the state it came from, so a caller
/// can branch on the state without re-parsing the text.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SandboxStatus {
    pub state: SandboxStatusState,
    /// `{icon} {status} (⏎ to configure)` -- `index.ts:36`, verbatim.
    pub text: String,
}

/// The `/sandbox` status line, decided in the order legacy decides it, plus the
/// one input legacy does not have.
///
/// - `merged`: the merged settings (`getSettings_DEPRECATED()`).
/// - `supported_platform`: `isSupportedPlatform()`.
/// - `dependency_check`: `checkDependencies()`.
/// - `initial_settings`: the same merged object, read by
///   `isPlatformInEnabledList` exactly as legacy's `isSandboxingEnabled()` does
///   (`sandbox-adapter.ts:490-505`).
/// - `locked_by_policy`: `areSandboxSettingsLockedByPolicy()`
///   ([`are_sandbox_settings_locked_by_policy`]); legacy appends ` (managed)`
///   to *either* arm (`index.ts:32-34`).
/// - `runtime_present`: whether this process installed a runtime that can wrap
///   a command (the port's extra input, see [`SandboxStatusState`]).
///
/// Only `runtime_present` distinguishes this from legacy, and it can only ever
/// *downgrade* the enabled arm to the disabled one: there is no input that
/// makes this report `sandbox enabled` while nothing can wrap.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn sandbox_status(
    merged: &SettingsView,
    supported_platform: bool,
    dependency_check: &SandboxDependencyCheck,
    initial_settings: Option<&SettingsView>,
    current_platform: Platform,
    locked_by_policy: bool,
    runtime_present: bool,
) -> SandboxStatus {
    // `sandbox-toggle.tsx:14-20`: the platform question is answered first, and
    // the answer is an error rather than a status line.
    if !supported_platform {
        return SandboxStatus {
            state: SandboxStatusState::PlatformUnsupported,
            text: SANDBOX_UNSUPPORTED_PLATFORM_MESSAGE.to_owned(),
        };
    }
    let configured = js_truthy(&is_sandboxing_enabled(
        merged,
        supported_platform,
        dependency_check,
        initial_settings,
        current_platform,
    ));
    let state = if !configured {
        SandboxStatusState::NotConfigured
    } else if runtime_present {
        SandboxStatusState::Enabled
    } else {
        SandboxStatusState::RuntimeMissing
    };
    let mut status = match state {
        SandboxStatusState::Enabled => {
            if js_truthy(&is_auto_allow_bash_if_sandboxed_enabled(merged)) {
                "sandbox enabled (auto-allow)"
            } else {
                "sandbox enabled"
            }
        }
        _ => "sandbox disabled",
    }
    .to_owned();
    if state == SandboxStatusState::Enabled && js_truthy(&are_unsandboxed_commands_allowed(merged))
    {
        status.push_str(", fallback allowed");
    }
    if locked_by_policy {
        status.push_str(" (managed)");
    }
    // Legacy: `!hasDeps ? warning : (currentlyEnabled ? tick : circle)`
    // (`index.ts:14-20`). The single extension is the warning glyph on
    // `RuntimeMissing`: it is the glyph legacy already uses for a host that
    // cannot sandbox, and the alternative -- a bare `sandbox disabled` while
    // `sandbox.enabled` is true -- would hide the disabled setting from the
    // reader who needs it. Either way the *text* stays inside legacy's two
    // arms.
    let icon = if !dependency_check.errors.is_empty() || state == SandboxStatusState::RuntimeMissing
    {
        SANDBOX_STATUS_WARNING
    } else if state == SandboxStatusState::Enabled {
        SANDBOX_STATUS_TICK
    } else {
        SANDBOX_STATUS_CIRCLE
    };
    SandboxStatus {
        state,
        text: format!("{icon} {status} (\u{23CE} to configure)"),
    }
}

/// The host facts the startup gate needs, resolved from the real machine.
///
/// `get_sandbox_unavailable_reason` and `is_sandbox_required` take their inputs
/// injected; this bundles the three host reads so the gate has exactly one
/// impure boundary. Filled from `crate::commands::SandboxHost::detect()`
/// (`rust/commands.rs:5329`), which is the same source `/sandbox` reports.
#[derive(Clone, Debug)]
pub struct SandboxStartupHost {
    /// Legacy `getPlatform()`.
    pub platform: Platform,
    /// Legacy `isSupportedPlatform()`.
    pub supported_platform: bool,
    /// Legacy `checkDependencies()`.
    pub dependency_check: SandboxDependencyCheck,
}

/// The startup gate: legacy's `#34044` strictness, ported.
///
/// `src/cli/print.ts:601-609` (headless `-p`) and `src/screens/REPL.tsx:2350-2355`
/// (interactive) both ask the same two questions in the same order, and both
/// exit 1 on the same text:
///
/// ```ts
/// const sandboxUnavailableReason = SandboxManager.getSandboxUnavailableReason()
/// if (sandboxUnavailableReason) {
///   if (SandboxManager.isSandboxRequired()) { /* stderr + gracefulShutdownSync(1) */ }
///   /* else: stderr warn (headless) / notification (interactive) */
/// }
/// ```
///
/// Both predicates read the *same merged settings object* — `getSettings_DEPRECATED`
/// is a literal alias of `getInitialSettings` (`src/utils/settings/settings.ts:820`),
/// so `settings` and `initial_settings` below are one read passed twice, never two
/// different sources.
///
/// Note what `isSandboxRequired()` does **not** consult (`sandbox-adapter.ts:479-485`):
///
/// ```ts
/// return getSandboxEnabledSetting() && (settings?.sandbox?.failIfUnavailable ?? false)
/// ```
///
/// It is platform-free. The platform gate lives one layer up, inside
/// `getSandboxUnavailableReason()` (`:565-575`), which on Windows native returns
/// `Some("sandbox.enabled is set but windows is not supported …")` whenever
/// `sandbox.enabled` is truthy. So a Windows deployment that sets
/// `enabled: true` + `failIfUnavailable: true` **does** reach `Refuse` — in legacy
/// too, at both sites. The platform-free `required` predicate is what makes that
/// happen, and `windows_is_not_supported_still_refuses_when_required` pins it.
/// (`shouldUseSandbox`'s platform check at `src/tools/BashTool/shouldUseSandbox.ts:130-133`
/// is the *per-command* gate, reached via `isSandboxingEnabled()`; it is a
/// different question with a different answer and is not this function's input.)
///
/// The third legacy arm — `else if (isSandboxingEnabled()) await initialize()`
/// (`print.ts:615-625`, `REPL.tsx:2369-2376`) — is the sandbox *initialisation*,
/// i.e. wrapper territory, deliberately not here: per
/// `docs/rust-rewrite/DEFECT-sandbox-startup-gate.md` the gate must land first,
/// and installing any subset of `set_sandbox_gate`/`set_wrap_config`/
/// `set_sandbox_wrapper` is how a working tool starts erroring.
/// What a session must do at startup when the sandbox is configured but
/// cannot run. Decided by `src/cli/print.ts:598-614` (SDK/headless) and
/// `src/screens/REPL.tsx:2349-2368` (interactive). Moved out of the deleted
/// mac/linux-only `sandbox_wrap` module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SandboxStartup {
    Silent,
    Refuse { stderr: String },
    Warn { stderr: String },
}

impl SandboxStartup {
    pub fn exit_code(&self) -> Option<i32> {
        match self {
            Self::Refuse { .. } => Some(1),
            _ => None,
        }
    }
}

/// The `failIfUnavailable` decision. `reason` is
/// [`get_sandbox_unavailable_reason`], `required` is
/// `js_truthy(is_sandbox_required(merged))`.
pub fn startup_decision(reason: Option<&str>, required: bool) -> SandboxStartup {
    let Some(reason) = reason else {
        return SandboxStartup::Silent;
    };
    if required {
        return SandboxStartup::Refuse {
            stderr: format!(
                "\nError: sandbox required but unavailable: {reason}\n  sandbox.failIfUnavailable is set \u{2014} refusing to start without a working sandbox.\n\n"
            ),
        };
    }
    SandboxStartup::Warn {
        stderr: format!(
            "\n\u{26a0} Sandbox disabled: {reason}\n  Commands will run WITHOUT sandboxing. Network and filesystem restrictions will NOT be enforced.\n\n"
        ),
    }
}

pub fn sandbox_startup_decision(
    settings: &SettingsView,
    host: &SandboxStartupHost,
) -> SandboxStartup {
    let reason = get_sandbox_unavailable_reason(
        settings,
        host.supported_platform,
        &host.dependency_check,
        // Legacy passes the same merged object to `getInitialSettings()` here as
        // well (`:507`), so this is `Some(settings)`, not a second read.
        Some(settings),
        host.platform,
    );
    // JS `A && B`: `is_sandbox_required` returns the raw enabled value when it is
    // falsy, else the raw `failIfUnavailable ?? false`. Truthiness of that value is
    // exactly legacy's `boolean` return, including the `enabled: "yes"` string case.
    let required = js_truthy(&is_sandbox_required(settings));
    startup_decision(reason.as_deref(), required)
}

/// Host gate with its one impure boundary: policy-aware merged settings + real
/// host.
///
/// `explicit_settings` is `options.settings.as_deref()` (the `--settings` flag), so
/// the merge resolves the same paths the rest of the run uses.
///
/// Two deliberate choices, both from `docs/rust-rewrite/SANDBOX_GATE_PLACEMENT.md` §4:
/// - `config::enabled_setting_sources()` rather than `SettingSource::ALL`, so
///   `--setting-sources` is honoured (it must already have been applied — the gate
///   belongs after `main.rs`'s `set_allowed_setting_sources`).
/// - `config::local_policy_sources(&paths)` rather than `PolicySources::default()`
///   (what the private `SandboxSettingsViews::read` in `commands.rs:5499` uses):
///   a `failIfUnavailable` set by *policy* is precisely the enterprise case this
///   gate exists for, and `doctor_details` ignoring policy is not a template to copy.
///
/// A failed settings/path read propagates rather than yielding `Silent`. Legacy's
/// `getSandboxEnabledSetting` does swallow its read error into `false`
/// (`sandbox-adapter.ts:463-466`), but that catch wraps an in-memory memoized
/// object, not path resolution; here, returning `Silent` on a read failure would
/// re-open exactly the "silently skipping the gate is the bug class" hole the
/// placement memo names (`SANDBOX_GATE_PLACEMENT.md` §4). The same
/// `resolve_with_settings(options.settings)` already propagates via `?` at
/// `main.rs:2091` and `main.rs:2209`, so this is not a new failure class for a
/// normal run — only an earlier one.
pub fn sandbox_startup_decision_for_host(
    explicit_settings: Option<&str>,
) -> anyhow::Result<SandboxStartup> {
    let paths = crate::config::SettingsPaths::resolve_with_settings(explicit_settings)?;
    let policy = crate::config::local_policy_sources(&paths);
    let enabled = crate::config::enabled_setting_sources();
    let merged = crate::config::load_settings_with_errors(&paths, &enabled, &policy, None).settings;
    let host = crate::commands::SandboxHost::detect();
    Ok(sandbox_startup_decision(
        &SettingsView::new(merged),
        &SandboxStartupHost {
            platform: host.platform,
            supported_platform: host.supported_platform,
            dependency_check: host.dependency_check,
        },
    ))
}

/// Act on a startup decision: emit the message, and for `Refuse` terminate.
///
/// Kept here rather than inlined at the call site so `main.rs` holds one line of
/// policy and this stays the single source of the bytes and the code. The exit is
/// `std::process::exit(code)` on purpose, three alternatives rejected:
/// - `return Err(..)` → `main.rs:92` prefixes it `codeness: {error:#}`, so the
///   bytes no longer match legacy, and `main.rs:94` derives the code from
///   `requested_reason()`, making it hostage to whether a signal arrived.
/// - `lifecycle` → `ShutdownReason` (`rust/lifecycle.rs:23-48`) is signal-only
///   (130/143/129), has no variant that yields 1 and no setter.
/// - a literal `1` → the enum's `exit_code()` is the source of truth; the
///   `unwrap_or(1)` below is unreachable belt-and-braces, not a second decision.
///
/// Both message arms go to **stderr** in every mode, matching legacy's
/// `process.stderr.write` at `print.ts:604`/`611` and `REPL.tsx:2353`. That also
/// keeps it correct under `--output-format stream-json`, where stdout is reserved
/// for NDJSON (`print.ts:589-596` installs a stdout guard for exactly this).
///
/// This function is deliberately not unit-tested: its `Refuse` arm ends the test
/// process. The arm *selection* is pinned by `startup_gate_*` below, and the exact
/// bytes by the `Refuse`/`Warn` assertions there.
pub fn apply_sandbox_startup_decision(decision: &SandboxStartup) {
    match decision {
        SandboxStartup::Silent => {}
        SandboxStartup::Warn { stderr } => eprint!("{stderr}"),
        SandboxStartup::Refuse { stderr } => {
            eprint!("{stderr}");
            std::process::exit(decision.exit_code().unwrap_or(1));
        }
    }
}

/// `areSandboxSettingsLockedByPolicy` -- `!== undefined` semantics: a JSON
/// `null` in flagSettings/policySettings counts as *set*.
pub fn are_sandbox_settings_locked_by_policy(
    flag_settings: Option<&SettingsView>,
    policy_settings: Option<&SettingsView>,
) -> bool {
    for settings in [flag_settings, policy_settings].into_iter().flatten() {
        for key in [
            "enabled",
            "autoAllowBashIfSandboxed",
            "allowUnsandboxedCommands",
        ] {
            if settings.get(&["sandbox", key]).is_some() {
                return true;
            }
        }
    }
    false
}

/// `getExcludedCommands` -- `settings?.sandbox?.excludedCommands ?? []`.
pub fn get_excluded_commands(settings: &SettingsView) -> Vec<String> {
    settings.string_array(&["sandbox", "excludedCommands"])
}

// ============================================================================
// Settings mutation helpers
// ============================================================================

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SandboxSettingsOptions {
    pub enabled: Option<bool>,
    pub auto_allow_bash_if_sandboxed: Option<bool>,
    pub allow_unsandboxed_commands: Option<bool>,
}

/// `setSandboxSettings` merge: existing sandbox keys preserved, the three
/// options applied only when defined. Returns the new `sandbox` object (the
/// peer writes it into localSettings via `updateSettingsForSource`). Key
/// order is serde_json's; values are exact.
pub fn merge_sandbox_settings(
    existing_sandbox: Option<&Value>,
    options: &SandboxSettingsOptions,
) -> Value {
    let mut merged: Map<String, Value> = match existing_sandbox {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    if let Some(v) = options.enabled {
        merged.insert("enabled".into(), Value::Bool(v));
    }
    if let Some(v) = options.auto_allow_bash_if_sandboxed {
        merged.insert("autoAllowBashIfSandboxed".into(), Value::Bool(v));
    }
    if let Some(v) = options.allow_unsandboxed_commands {
        merged.insert("allowUnsandboxedCommands".into(), Value::Bool(v));
    }
    Value::Object(merged)
}

/// One entry of the `permissionUpdates` array the adapter receives.
#[derive(Clone, Debug, Deserialize)]
pub struct PermissionUpdate {
    #[serde(rename = "type")]
    pub update_type: String,
    pub rules: Vec<PermissionUpdateRule>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct PermissionUpdateRule {
    #[serde(rename = "toolName")]
    pub tool_name: String,
    #[serde(rename = "ruleContent")]
    pub rule_content: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddToExcludedCommandsResult {
    /// The pattern the legacy function returns (`commandPattern`).
    pub command_pattern: String,
    /// The new `excludedCommands` list when it changed (i.e. the entry was
    /// not already present and the legacy code would write settings), else
    /// `None`.
    pub updated_excluded_commands: Option<Vec<String>>,
    /// The merged `sandbox` object for `updateSettingsForSource`, when the
    /// write happens.
    pub updated_sandbox_settings: Option<Value>,
}

/// `addToExcludedCommands`.
pub fn add_to_excluded_commands(
    command: &str,
    permission_updates: Option<&[PermissionUpdate]>,
    existing_settings: Option<&Value>,
) -> AddToExcludedCommandsResult {
    let existing_sandbox = existing_settings
        .and_then(|v| v.get("sandbox"))
        .filter(|v| !v.is_null())
        .cloned();
    let existing_excluded: Vec<String> = existing_sandbox
        .as_ref()
        .and_then(|s| s.get("excludedCommands"))
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    let mut command_pattern = command.to_string();
    if let Some(updates) = permission_updates {
        let bash_suggestions: Vec<&PermissionUpdate> = updates
            .iter()
            .filter(|u| {
                u.update_type == "addRules" && u.rules.iter().any(|r| r.tool_name == BASH_TOOL_NAME)
            })
            .collect();
        if !bash_suggestions.is_empty() {
            if let Some(first_rule) = bash_suggestions[0]
                .rules
                .iter()
                .find(|r| r.tool_name == BASH_TOOL_NAME)
            {
                if let Some(content) = first_rule.rule_content.as_deref().filter(|s| !s.is_empty())
                {
                    command_pattern = permission_rule_extract_prefix(content)
                        .unwrap_or_else(|| content.to_string());
                }
            }
        }
    }

    if existing_excluded.contains(&command_pattern) {
        return AddToExcludedCommandsResult {
            command_pattern,
            updated_excluded_commands: None,
            updated_sandbox_settings: None,
        };
    }

    let mut new_list = existing_excluded;
    new_list.push(command_pattern.clone());
    let mut sandbox_map = match &existing_sandbox {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    sandbox_map.insert(
        "excludedCommands".into(),
        Value::Array(new_list.iter().map(|s| Value::String(s.clone())).collect()),
    );
    AddToExcludedCommandsResult {
        command_pattern,
        updated_excluded_commands: Some(new_list),
        updated_sandbox_settings: Some(Value::Object(sandbox_map)),
    }
}

// ============================================================================
// Worktree detection + bare-repo scrubbing
// ============================================================================

/// `detectWorktreeMainRepoPath` with the `readFile` call injected (probe /
/// tests); `reader` returns the lossy-UTF-8 file content or `None` on any
/// IO error (EISDIR, ENOENT, ...).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn detect_worktree_main_repo_path_with_reader(
    cwd: &str,
    host_windows: bool,
    reader: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let git_path = host_join(&[cwd, ".git"], host_windows);
    let content = reader(&git_path)?;
    let gitdir_raw = match_gitdir(&content)?;
    if gitdir_raw.is_empty() {
        return None;
    }
    let gitdir = host_resolve(&[cwd, js_trim(gitdir_raw)], cwd, host_windows);
    let sep = if host_windows { '\\' } else { '/' };
    let marker = format!("{sep}.git{sep}worktrees{sep}");
    let marker_index = gitdir.rfind(&marker)?;
    if marker_index > 0 {
        Some(gitdir[..marker_index].to_string())
    } else {
        None
    }
}

/// The `/^gitdir:\s*(.+)$/m` match, hand-rolled to JS semantics: `^` at the
/// start and after each of `\n \r \u{2028} \u{2029}`; `\s*` uses the JS
/// whitespace set (which includes the terminators); `(.+)` stops at a JS
/// line terminator. The capture is checked for truthiness *before* `trim()`
/// in legacy; a capture whose trimmed form is empty is also falsy downstream
/// and treated as no match here (the only difference would be which branch
/// returns `None`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn match_gitdir(content: &str) -> Option<&str> {
    let chars = chars_of(content);
    let len = chars.len();
    let mut start = 0usize;
    loop {
        if chars[start..].starts_with(&['g', 'i', 't', 'd', 'i', 'r', ':']) {
            let mut i = start + 7;
            while i < len && is_js_whitespace(chars[i]) {
                i += 1;
            }
            if i < len && !is_js_line_terminator(chars[i]) {
                let mut j = i;
                while j < len && !is_js_line_terminator(chars[j]) {
                    j += 1;
                }
                let capture: String = chars[i..j].iter().collect();
                // The legacy `if (!gitdirMatch?.[1])` truthiness check runs
                // on the raw capture; a capture that trims to empty yields
                // the same `None` downstream.
                if !capture.is_empty() && !js_trim(&capture).is_empty() {
                    let byte_end: usize = chars[..j].iter().map(|c| c.len_utf8()).sum();
                    let byte_start: usize = chars[..i].iter().map(|c| c.len_utf8()).sum();
                    return Some(&content[byte_start..byte_end]);
                }
            }
        }
        // Advance to the next `^` position: after the next line terminator.
        let mut k = start;
        loop {
            if k >= len {
                return None;
            }
            k += 1;
            if is_js_line_terminator(chars[k - 1]) {
                break;
            }
        }
        start = k;
    }
}

/// `detectWorktreeMainRepoPath` with the real filesystem.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn detect_worktree_main_repo_path(cwd: &str, host_windows: bool) -> Option<String> {
    let reader = |p: &str| {
        std::fs::read(p)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    };
    detect_worktree_main_repo_path_with_reader(cwd, host_windows, &reader)
}

/// `scrubBareGitRepoFiles` -- deletes planted bare-repo files; ENOENT and
/// every other error are silently ignored (legacy behaviour).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn scrub_bare_git_repo_files(paths: &[String]) {
    for p in paths {
        let path = Path::new(p);
        let is_dir = std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false);
        let result = if is_dir {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
        let _ = result;
    }
}

// ============================================================================
// convertToSandboxRuntimeConfig
// ============================================================================

/// Environment seam for `convertToSandboxRuntimeConfig` (see module docs).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SandboxEnv<'a> {
    /// `getSettingsForSource(source)` per `SETTING_SOURCES` order.
    pub settings_by_source: &'a [Option<SettingsView>; 5],
    /// `getSettingsRootPathForSource(source)` per `SETTING_SOURCES` order.
    pub settings_roots: &'a [String; 5],
    pub cwd: String,
    pub original_cwd: String,
    pub claude_temp_dir: String,
    /// `SETTING_SOURCES.map(getSettingsFilePathForSource).filter(defined)`.
    pub settings_file_paths: Vec<String>,
    pub managed_settings_drop_in_dir: String,
    pub additional_directories_for_claude_md: Vec<String>,
    pub ripgrep_default: RipgrepConfig,
    pub homedir: String,
    pub host_windows: bool,
    /// `statSync(p)` success probe (bare-git-repo classification).
    pub paths_exist: &'a dyn Fn(&str) -> bool,
}

impl SandboxEnv<'_> {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn source(&self, source: SettingSource) -> Option<&SettingsView> {
        self.settings_by_source[source.index()].as_ref()
    }

    fn root(&self, source: SettingSource) -> &str {
        &self.settings_roots[source.index()]
    }

    fn policy(&self) -> Option<&SettingsView> {
        self.source(SettingSource::Policy)
    }
}

/// Mutable adapter state replacing the legacy module-level globals.
#[derive(Clone, Debug, Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SandboxState {
    pub worktree_main_repo_path: Option<String>,
    pub bare_git_repo_scrub_paths: Vec<String>,
}

/// `{ command, args?, argv0? }` from `ripgrepCommand()`.
#[derive(Clone, Debug, Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct RipgrepConfig {
    pub command: String,
    pub args: Option<Vec<String>>,
    pub argv0: Option<String>,
}

impl RipgrepConfig {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("command".into(), Value::String(self.command.clone()));
        if let Some(args) = &self.args {
            map.insert(
                "args".into(),
                Value::Array(args.iter().map(|a| Value::String(a.clone())).collect()),
            );
        }
        if let Some(argv0) = &self.argv0 {
            map.insert("argv0".into(), Value::String(argv0.clone()));
        }
        Value::Object(map)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SandboxNetworkConfig {
    #[serde(rename = "allowedDomains")]
    pub allowed_domains: Vec<String>,
    #[serde(rename = "deniedDomains")]
    pub denied_domains: Vec<String>,
    #[serde(rename = "allowUnixSockets", skip_serializing_if = "Option::is_none")]
    pub allow_unix_sockets: Option<Value>,
    #[serde(
        rename = "allowAllUnixSockets",
        skip_serializing_if = "Option::is_none"
    )]
    pub allow_all_unix_sockets: Option<Value>,
    #[serde(rename = "allowLocalBinding", skip_serializing_if = "Option::is_none")]
    pub allow_local_binding: Option<Value>,
    #[serde(rename = "httpProxyPort", skip_serializing_if = "Option::is_none")]
    pub http_proxy_port: Option<Value>,
    #[serde(rename = "socksProxyPort", skip_serializing_if = "Option::is_none")]
    pub socks_proxy_port: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SandboxFilesystemConfig {
    #[serde(rename = "denyRead")]
    pub deny_read: Vec<String>,
    #[serde(rename = "allowRead")]
    pub allow_read: Vec<String>,
    #[serde(rename = "allowWrite")]
    pub allow_write: Vec<String>,
    #[serde(rename = "denyWrite")]
    pub deny_write: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SandboxRuntimeConfig {
    pub network: SandboxNetworkConfig,
    pub filesystem: SandboxFilesystemConfig,
    #[serde(rename = "ignoreViolations", skip_serializing_if = "Option::is_none")]
    pub ignore_violations: Option<Value>,
    #[serde(
        rename = "enableWeakerNestedSandbox",
        skip_serializing_if = "Option::is_none"
    )]
    pub enable_weaker_nested_sandbox: Option<Value>,
    #[serde(
        rename = "enableWeakerNetworkIsolation",
        skip_serializing_if = "Option::is_none"
    )]
    pub enable_weaker_network_isolation: Option<Value>,
    pub ripgrep: Value,
}

/// `convertToSandboxRuntimeConfig(settings)`. `merged` is the merged settings
/// (`settings` in legacy); per-source settings and every ambient value come
/// from `env`; the two legacy module globals live in `state`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn convert_to_sandbox_runtime_config(
    merged: &SettingsView,
    env: &SandboxEnv,
    state: &mut SandboxState,
) -> SandboxRuntimeConfig {
    let permissions_allow = merged.permissions_allow();
    let permissions_deny = merged.permissions_deny();

    // Extract network domains from WebFetch rules.
    let mut allowed_domains: Vec<String> = Vec::new();
    let mut denied_domains: Vec<String> = Vec::new();

    let managed_only = should_allow_managed_sandbox_domains_only(env.policy());
    if managed_only {
        let policy = env.policy();
        if let Some(policy) = policy {
            for domain in policy.string_array(&["sandbox", "network", "allowedDomains"]) {
                allowed_domains.push(domain);
            }
        }
        let policy_allow = match policy {
            Some(policy) => policy.permissions_allow(),
            None => Vec::new(),
        };
        for rule_string in policy_allow {
            let rule = permission_rule_value_from_string(&rule_string);
            if rule.tool_name == WEB_FETCH_TOOL_NAME {
                if let Some(content) = rule.rule_content {
                    if content.starts_with("domain:") {
                        allowed_domains.push(content["domain:".len()..].to_string());
                    }
                }
            }
        }
    } else {
        for domain in merged.string_array(&["sandbox", "network", "allowedDomains"]) {
            allowed_domains.push(domain);
        }
        for rule_string in &permissions_allow {
            let rule = permission_rule_value_from_string(rule_string);
            if rule.tool_name == WEB_FETCH_TOOL_NAME {
                if let Some(content) = rule.rule_content {
                    if content.starts_with("domain:") {
                        allowed_domains.push(content["domain:".len()..].to_string());
                    }
                }
            }
        }
    }
    for rule_string in &permissions_deny {
        let rule = permission_rule_value_from_string(rule_string);
        if rule.tool_name == WEB_FETCH_TOOL_NAME {
            if let Some(content) = rule.rule_content {
                if content.starts_with("domain:") {
                    denied_domains.push(content["domain:".len()..].to_string());
                }
            }
        }
    }

    // Filesystem paths from Edit/Read rules; cwd + temp dir are always
    // writable (temp dir for Shell.ts cwd tracking files).
    let mut allow_write: Vec<String> = vec![".".to_string(), env.claude_temp_dir.clone()];
    let mut deny_write: Vec<String> = Vec::new();
    let mut deny_read: Vec<String> = Vec::new();
    let mut allow_read: Vec<String> = Vec::new();

    // Always deny writes to settings.json files to prevent sandbox escape.
    deny_write.extend(env.settings_file_paths.iter().cloned());
    deny_write.push(env.managed_settings_drop_in_dir.clone());

    let cwd = env.cwd.as_str();
    let original_cwd = env.original_cwd.as_str();
    if cwd != original_cwd {
        deny_write.push(host_resolve(
            &[cwd, ".claude", "settings.json"],
            cwd,
            env.host_windows,
        ));
        deny_write.push(host_resolve(
            &[cwd, ".claude", "settings.local.json"],
            cwd,
            env.host_windows,
        ));
    }

    // Block writes to .doge/skills (legacy dir name: .claude/skills).
    deny_write.push(host_resolve(
        &[original_cwd, ".claude", "skills"],
        original_cwd,
        env.host_windows,
    ));
    if cwd != original_cwd {
        deny_write.push(host_resolve(
            &[cwd, ".claude", "skills"],
            cwd,
            env.host_windows,
        ));
    }

    // Bare-repo escape guard (anthropics/claude-code#29316).
    state.bare_git_repo_scrub_paths.clear();
    const BARE_GIT_REPO_FILES: [&str; 5] = ["HEAD", "objects", "refs", "hooks", "config"];
    let dirs: Vec<&str> = if cwd == original_cwd {
        vec![original_cwd]
    } else {
        vec![original_cwd, cwd]
    };
    for dir in dirs {
        for git_file in BARE_GIT_REPO_FILES {
            let p = host_resolve(&[dir, git_file], dir, env.host_windows);
            if (env.paths_exist)(&p) {
                deny_write.push(p);
            } else {
                state.bare_git_repo_scrub_paths.push(p);
            }
        }
    }

    // Worktree main repo (resolved once at init) needs write access.
    if let Some(worktree) = &state.worktree_main_repo_path {
        if worktree != cwd {
            allow_write.push(worktree.clone());
        }
    }

    // Additional directories (--add-dir / /add-dir), Set-deduplicated in
    // insertion order: persisted settings first, then bootstrap state.
    let mut additional: Vec<String> = Vec::new();
    for dir in merged.permissions_additional_directories() {
        if !additional.contains(&dir) {
            additional.push(dir);
        }
    }
    for dir in &env.additional_directories_for_claude_md {
        if !additional.contains(dir) {
            additional.push(dir.clone());
        }
    }
    allow_write.extend(additional);

    // Per-source path resolution (path patterns like `/foo` are relative to
    // the settings file directory, so each rule needs its source).
    for source in SETTING_SOURCES {
        let Some(source_settings) = env.source(source) else {
            continue;
        };
        let root = env.root(source);
        let has_permissions = source_settings.get(&["permissions"]).is_some_and(js_truthy);
        if has_permissions {
            for rule_string in source_settings.permissions_allow() {
                let rule = permission_rule_value_from_string(&rule_string);
                if rule.tool_name == FILE_EDIT_TOOL_NAME {
                    if let Some(content) = rule.rule_content.filter(|s| !s.is_empty()) {
                        allow_write.push(resolve_path_pattern_for_sandbox(
                            &content,
                            root,
                            cwd,
                            env.host_windows,
                        ));
                    }
                }
            }
            for rule_string in source_settings.permissions_deny() {
                let rule = permission_rule_value_from_string(&rule_string);
                let content = rule.rule_content.filter(|s| !s.is_empty());
                if rule.tool_name == FILE_EDIT_TOOL_NAME {
                    if let Some(content) = &content {
                        deny_write.push(resolve_path_pattern_for_sandbox(
                            content,
                            root,
                            cwd,
                            env.host_windows,
                        ));
                    }
                }
                if rule.tool_name == FILE_READ_TOOL_NAME {
                    if let Some(content) = &content {
                        deny_read.push(resolve_path_pattern_for_sandbox(
                            content,
                            root,
                            cwd,
                            env.host_windows,
                        ));
                    }
                }
            }
        }

        // sandbox.filesystem.* uses standard path semantics (#30067).
        let has_fs_config = source_settings
            .get(&["sandbox", "filesystem"])
            .is_some_and(js_truthy);
        if has_fs_config {
            for p in source_settings.string_array(&["sandbox", "filesystem", "allowWrite"]) {
                if let Ok(resolved) =
                    resolve_sandbox_filesystem_path(&p, root, cwd, &env.homedir, env.host_windows)
                {
                    allow_write.push(resolved);
                }
            }
            for p in source_settings.string_array(&["sandbox", "filesystem", "denyWrite"]) {
                if let Ok(resolved) =
                    resolve_sandbox_filesystem_path(&p, root, cwd, &env.homedir, env.host_windows)
                {
                    deny_write.push(resolved);
                }
            }
            for p in source_settings.string_array(&["sandbox", "filesystem", "denyRead"]) {
                if let Ok(resolved) =
                    resolve_sandbox_filesystem_path(&p, root, cwd, &env.homedir, env.host_windows)
                {
                    deny_read.push(resolved);
                }
            }
            if !should_allow_managed_read_paths_only(env.policy())
                || source == SettingSource::Policy
            {
                for p in source_settings.string_array(&["sandbox", "filesystem", "allowRead"]) {
                    if let Ok(resolved) = resolve_sandbox_filesystem_path(
                        &p,
                        root,
                        cwd,
                        &env.homedir,
                        env.host_windows,
                    ) {
                        allow_read.push(resolved);
                    }
                }
            }
        }
    }

    // Ripgrep config: user settings take priority, else the bundled rg.
    let ripgrep = match merged.get(&["sandbox", "ripgrep"]) {
        Some(v) if !v.is_null() => v.clone(),
        _ => env.ripgrep_default.to_value(),
    };

    SandboxRuntimeConfig {
        network: SandboxNetworkConfig {
            allowed_domains,
            denied_domains,
            allow_unix_sockets: merged.value_clone(&["sandbox", "network", "allowUnixSockets"]),
            allow_all_unix_sockets: merged.value_clone(&[
                "sandbox",
                "network",
                "allowAllUnixSockets",
            ]),
            allow_local_binding: merged.value_clone(&["sandbox", "network", "allowLocalBinding"]),
            http_proxy_port: merged.value_clone(&["sandbox", "network", "httpProxyPort"]),
            socks_proxy_port: merged.value_clone(&["sandbox", "network", "socksProxyPort"]),
        },
        filesystem: SandboxFilesystemConfig {
            deny_read,
            allow_read,
            allow_write,
            deny_write,
        },
        ignore_violations: merged.value_clone(&["sandbox", "ignoreViolations"]),
        enable_weaker_nested_sandbox: merged.value_clone(&["sandbox", "enableWeakerNestedSandbox"]),
        enable_weaker_network_isolation: merged
            .value_clone(&["sandbox", "enableWeakerNetworkIsolation"]),
        ripgrep,
    }
}

/// Convenience: the whole config as a `serde_json::Value` (probe/tests).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn sandbox_runtime_config_to_value(config: &SandboxRuntimeConfig) -> Value {
    serde_json::to_value(config).expect("SandboxRuntimeConfig serializes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Every expected value in this module was pinned by the differential
    // probe (`.loop/handoff/sandbox-diff/`, 882 cases, SHA-256 identical
    // between the live TypeScript and this port) before being written here.

    fn view(v: Value) -> SettingsView {
        SettingsView::new(v)
    }

    #[test]
    fn js_trim_matches_the_js_whitespace_set() {
        assert_eq!(js_trim("\u{feff}~"), "~"); // JS strips BOM
        assert_eq!(js_trim(" \t\r\nx\u{00a0}"), "x"); // NBSP strips
        assert_eq!(js_trim("\u{0085}"), "\u{0085}"); // NEL is NOT JS whitespace
        assert_eq!(js_trim("   "), "");
    }

    #[test]
    fn permission_rule_value_from_string_table() {
        let parse = permission_rule_value_from_string;
        assert_eq!(parse("Bash").tool_name, "Bash");
        assert_eq!(parse("Bash").rule_content, None);
        let r = parse("Bash(npm run:*)");
        assert_eq!(
            (r.tool_name.as_str(), r.rule_content.as_deref()),
            ("Bash", Some("npm run:*"))
        );
        let r = parse("WebFetch(domain:)");
        assert_eq!(
            (r.tool_name.as_str(), r.rule_content.as_deref()),
            ("WebFetch", Some("domain:"))
        );
        // Adversarial: no whole-string match -> the raw string is the tool name.
        for s in [
            "WebFetch()",
            "a(b)c(d)",
            "f(x)y",
            "f((x))",
            "(x)",
            "f(x",
            "f)x(",
            "a(b(c)d)",
            "x()",
            "(y)(z)",
            "Bash(x)\nBash(y)",
        ] {
            let r = parse(s);
            assert_eq!(r.tool_name, s);
            assert_eq!(r.rule_content, None);
        }
        // No trimming of the captured parts.
        let r = parse("  Bash(x)");
        assert_eq!(
            (r.tool_name.as_str(), r.rule_content.as_deref()),
            ("  Bash", Some("x"))
        );
        let r = parse("Bash(\n)");
        assert_eq!(r.rule_content.as_deref(), Some("\n"));
        let r = parse("Édit(/é)");
        assert_eq!(
            (r.tool_name.as_str(), r.rule_content.as_deref()),
            ("Édit", Some("/é"))
        );
    }

    #[test]
    fn permission_rule_extract_prefix_table() {
        let p = permission_rule_extract_prefix;
        assert_eq!(p("npm:*").as_deref(), Some("npm"));
        assert_eq!(p("a:b:*").as_deref(), Some("a:b"));
        assert_eq!(p("cmd with space:*").as_deref(), Some("cmd with space"));
        assert_eq!(p("a::*").as_deref(), Some("a:"));
        assert_eq!(p("a(b):*").as_deref(), Some("a(b)"));
        assert_eq!(p("é:*").as_deref(), Some("é"));
        for s in [
            "npm:",
            "*",
            ":*",
            "a:*b",
            "x\r:*",
            "x\n:*",
            ":*x",
            ":",
            ":x*",
            "a:\u{2028}:*",
        ] {
            assert_eq!(p(s), None, "expected no match for {s:?}");
        }
    }

    #[test]
    fn remove_sandbox_violation_tags_table() {
        let f = remove_sandbox_violation_tags;
        assert_eq!(f("<sandbox_violations>x</sandbox_violations>"), "");
        assert_eq!(
            f(
                "a<sandbox_violations>1</sandbox_violations>b<sandbox_violations>2</sandbox_violations>"
            ),
            "ab"
        );
        // Lazy matching: the first closing tag ends the match.
        assert_eq!(
            f("<sandbox_violations>outer<sandbox_violations>inner</sandbox_violations>tail"),
            "tail"
        );
        assert_eq!(
            f("<sandbox_violations>line1\nline2</sandbox_violations>"),
            ""
        );
        assert_eq!(
            f("unclosed <sandbox_violations>x"),
            "unclosed <sandbox_violations>x"
        );
        assert_eq!(
            f("<SANDBOX_VIOLATIONS>x</SANDBOX_VIOLATIONS>"),
            "<SANDBOX_VIOLATIONS>x</SANDBOX_VIOLATIONS>"
        );
        assert_eq!(f("<sandbox_violations>é🔧</sandbox_violations>"), "");
    }

    #[test]
    fn win32_normalize_table() {
        let f = path_win32::normalize;
        for (input, expected) in [
            ("", "."),
            (".", "."),
            ("..", ".."),
            ("/", "\\"),
            ("//", "\\"),
            ("C:", "C:."),
            ("C:\\", "C:\\"),
            ("c:/foo/../bar", "c:\\bar"),
            ("C:\\foo\\..", "C:\\"),
            ("\\\\server\\share\\x\\..", "\\\\server\\share\\"),
            ("\\\\server", "\\server"),
            ("\\\\server\\share", "\\\\server\\share\\"),
            ("\\\\.\\PHYSICALDRIVE0\\x", "\\\\.\\PHYSICALDRIVE0\\x"),
            ("\\\\?\\C:\\x\\..\\y", "\\\\?\\C:\\y"),
            ("\\\\?\\COM1:", "\\\\?\\COM1:\\"),
            ("CON", "CON"),
            ("con:", ".\\con:."),
            ("CON.txt", "CON.txt"),
            ("a\\CON:b\\c", "a\\CON:b\\c"),
            ("C:foo\\bar", "C:foo\\bar"),
            ("foo:bar", "foo:bar"),
            ("a:b\\..\\c", "a:c"),
            ("C:/foo/..", "C:\\"),
            ("C:\\foo\\", "C:\\foo\\"),
            ("a\\..\\..\\b", "..\\b"),
            ("file:C:/x", ".\\file:C:\\x"),
            ("//?/C:/x", "\\\\?\\C:\\x"),
            ("a\\.\\b", "a\\b"),
            ("a\\...\\b", "a\\...\\b"),
            ("  ", "  "),
            ("C:/a//b///c", "C:\\a\\b\\c"),
            ("a//b", "a\\b"),
            ("C:\\a\\..\\..\\..", "C:\\"),
            ("\\\\server\\share\\..\\x", "\\\\server\\share\\x"),
        ] {
            assert_eq!(f(input), expected, "normalize({input:?})");
        }
    }

    #[test]
    fn win32_join_table() {
        let f = |args: &[&str]| path_win32::join(args);
        assert_eq!(f(&["a", "b"]), "a\\b");
        assert_eq!(f(&["//server", "share"]), "\\\\server\\share\\");
        assert_eq!(f(&["\\\\server", "x"]), "\\\\server\\x\\");
        assert_eq!(f(&["///server", "share"]), "\\server\\share");
        assert_eq!(f(&["C:", "x"]), "C:\\x");
        assert_eq!(f(&["C:\\", "x"]), "C:\\x");
        assert_eq!(f(&["\\\\.\\C:", "x"]), "\\\\.\\C:\\x");
        assert_eq!(f(&["a/", "/b"]), "a\\b");
        assert_eq!(f(&["/", "x"]), "\\x");
        assert_eq!(f(&["", "x"]), "x");
        assert_eq!(f(&[]), ".");
        assert_eq!(f(&["CON", "x"]), "CON\\x");
        assert_eq!(f(&["a\\CON:b", "x"]), "a\\CON:b\\x");
        assert_eq!(f(&["x", "COM1:", "y"]), "x\\COM1:\\y");
        assert_eq!(f(&["C:foo", "bar"]), "C:foo\\bar");
        assert_eq!(f(&["a", "..", "b"]), "b");
        assert_eq!(f(&["a", "..\\..\\b"]), "..\\b");
    }

    #[test]
    fn win32_resolve_table() {
        let cwd = "E:\\agent\\codeness-loop";
        let f = |args: &[&str]| path_win32::resolve(args, cwd, true, None);
        assert_eq!(f(&["a"]), "E:\\agent\\codeness-loop\\a");
        assert_eq!(f(&["a", "b"]), "E:\\agent\\codeness-loop\\a\\b");
        assert_eq!(f(&["/x", "y"]), "E:\\x\\y");
        assert_eq!(f(&["C:\\", "a", ".."]), "C:\\");
        assert_eq!(f(&["D:\\x", "a"]), "D:\\x\\a");
        assert_eq!(f(&["D:\\x", "C:\\y"]), "C:\\y");
        assert_eq!(f(&["C:", "x"]), "C:\\x");
        // Drive-relative with a cwd on another drive falls back to the drive
        // root (legacy `process.env['=C:'] || cwd` verification branch).
        assert_eq!(f(&["C:foo"]), "C:\\foo");
        assert_eq!(f(&["C:foo", "bar"]), "C:\\foo\\bar");
        assert_eq!(
            f(&["\\\\server\\share", "x\\..\\y"]),
            "\\\\server\\share\\y"
        );
        assert_eq!(f(&[]), "E:\\agent\\codeness-loop");
        assert_eq!(f(&["."]), "E:\\agent\\codeness-loop");
        assert_eq!(f(&["", "x"]), "E:\\agent\\codeness-loop\\x");
        assert_eq!(f(&["..", "a"]), "E:\\agent\\a");
        assert_eq!(f(&["C:/x", "y"]), "C:\\x\\y");
        assert_eq!(f(&["/x"]), "E:\\x");
        assert_eq!(f(&["D:rel", "C:\\abs"]), "C:\\abs");
        assert_eq!(f(&["C:\\a", "", "..\\b"]), "C:\\b");
        assert_eq!(f(&["\\\\?\\C:\\a", "b"]), "\\\\?\\C:\\a\\b");
    }

    #[test]
    fn posix_path_table() {
        assert_eq!(path_posix::normalize(""), ".");
        assert_eq!(path_posix::normalize("/foo/../bar"), "/bar");
        assert_eq!(path_posix::normalize("foo/../bar"), "bar");
        assert_eq!(path_posix::normalize("../x"), "../x");
        assert_eq!(path_posix::normalize("/.."), "/");
        assert_eq!(path_posix::normalize("/a/../../b"), "/b");
        assert_eq!(path_posix::normalize("a/"), "a/");
        assert_eq!(path_posix::normalize("/a/b/"), "/a/b/");
        assert_eq!(path_posix::normalize("..."), "...");
        assert!(path_posix::is_absolute("/a"));
        assert!(!path_posix::is_absolute("a"));
        assert_eq!(path_posix::join(&["a", "b"]), "a/b");
        assert_eq!(path_posix::join(&["/a", "b"]), "/a/b");
        assert_eq!(path_posix::join(&[]), ".");
        assert_eq!(path_posix::join(&["..", "a"]), "../a");
        assert_eq!(path_posix::join(&["a", "..", "b"]), "b");
        assert_eq!(path_posix::join(&["//server", "share"]), "/server/share");
        let cwd = "/agent/codeness-loop";
        assert_eq!(path_posix::resolve(&["/a", "b"], cwd), "/a/b");
        assert_eq!(path_posix::resolve(&["/a", "/b"], cwd), "/b");
        assert_eq!(path_posix::resolve(&["a"], cwd), "/agent/codeness-loop/a");
        assert_eq!(path_posix::resolve(&[""], cwd), "/agent/codeness-loop");
        assert_eq!(path_posix::resolve(&["../x"], cwd), "/agent/x");
    }

    #[test]
    fn posix_path_to_windows_path_table() {
        let f = posix_path_to_windows_path;
        assert_eq!(f("//server/share"), "\\\\server\\share");
        assert_eq!(f("/c/Users/x"), "C:\\Users\\x");
        assert_eq!(f("/c"), "C:\\");
        assert_eq!(f("/c/"), "C:\\");
        assert_eq!(f("/cygdrive/c/foo"), "C:\\foo");
        assert_eq!(f("/cygdrive/c"), "C:\\");
        assert_eq!(f("relative/path"), "relative\\path");
    }

    #[test]
    fn expand_path_windows_table() {
        let f = |s: &str| {
            expand_path(
                s,
                "C:\\Users\\test\\.claude",
                "C:\\Users\\test\\proj",
                "C:\\Users\\test",
                true,
            )
        };
        assert_eq!(f("~/x").unwrap(), "C:\\Users\\test\\x");
        assert_eq!(f("~").unwrap(), "C:\\Users\\test");
        assert_eq!(f(" ~/x ").unwrap(), "C:\\Users\\test\\x");
        assert_eq!(f("/abs/x").unwrap(), "\\abs\\x");
        assert_eq!(f("./rel").unwrap(), "C:\\Users\\test\\.claude\\rel");
        assert_eq!(f("a/../b").unwrap(), "C:\\Users\\test\\.claude\\b");
        assert_eq!(f("/c/Users/x").unwrap(), "C:\\Users\\x");
        // Not `/x/`-shaped: the POSIX-style rewrite does not fire.
        assert_eq!(f("/cygdrive/c/foo").unwrap(), "\\cygdrive\\c\\foo");
        assert_eq!(f("//x").unwrap(), "\\x");
        assert_eq!(f("/c").unwrap(), "\\c");
        assert_eq!(f("/c/").unwrap(), "C:\\");
        assert_eq!(f("").unwrap(), "C:\\Users\\test\\.claude");
        assert_eq!(f("   ").unwrap(), "C:\\Users\\test\\.claude");
        assert_eq!(f("~user").unwrap(), "C:\\Users\\test\\.claude\\~user");
        assert_eq!(f("~/").unwrap(), "C:\\Users\\test");
        assert_eq!(f("..").unwrap(), "C:\\Users\\test");
        assert_eq!(f("\u{feff}").unwrap(), "C:\\Users\\test\\.claude"); // BOM trims to empty
        assert_eq!(f("\u{0085}").unwrap(), "C:\\Users\\test\\.claude\\\u{0085}");
        assert_eq!(
            f("Ünïcode/päth").unwrap(),
            "C:\\Users\\test\\.claude\\Ünïcode\\päth"
        );
        assert_eq!(f("C:\\Users\\test\\").unwrap(), "C:\\Users\\test\\");
        assert_eq!(f("x\u{0}y").unwrap_err(), "Path contains null bytes");
    }

    #[test]
    fn expand_path_linux_table() {
        let f = |s: &str| expand_path(s, "/home/u/.claude", "/home/u/proj", "/home/u", false);
        assert_eq!(f("~/x").unwrap(), "/home/u/x");
        assert_eq!(f("~").unwrap(), "/home/u");
        assert_eq!(f("/abs").unwrap(), "/abs");
        assert_eq!(f("rel").unwrap(), "/home/u/.claude/rel");
        assert_eq!(f("//x").unwrap(), "/x");
        assert_eq!(f("").unwrap(), "/home/u/.claude");
        assert_eq!(f("C:\\x").unwrap(), "/home/u/.claude/C:\\x"); // '\' is not a POSIX separator
        assert_eq!(f("/c/x").unwrap(), "/c/x"); // no Windows rewrite on POSIX hosts
    }

    #[test]
    fn resolve_path_pattern_for_sandbox_table() {
        let root = "C:\\Users\\test\\.claude";
        let cwd = "C:\\Users\\test\\proj";
        let f = |p: &str| resolve_path_pattern_for_sandbox(p, root, cwd, true);
        assert_eq!(f("//.aws/**"), "/.aws/**");
        assert_eq!(f("/foo/**"), "C:\\Users\\test\\.claude\\foo\\**");
        assert_eq!(f("/"), "C:\\Users\\test\\.claude");
        assert_eq!(f("//"), "/");
        assert_eq!(f("~/x"), "~/x");
        assert_eq!(f("./y"), "./y");
        assert_eq!(f("y"), "y");
        assert_eq!(f("  /x "), "  /x "); // leading space defeats the '/' checks
        assert_eq!(f("//foo//bar"), "/foo//bar");
    }

    #[test]
    fn resolve_sandbox_filesystem_path_table() {
        let root = "C:\\Users\\test\\.claude";
        let cwd = "C:\\Users\\test\\proj";
        let home = "C:\\Users\\test";
        let f = |p: &str| resolve_sandbox_filesystem_path(p, root, cwd, home, true).unwrap();
        assert_eq!(f("//.aws/**"), "/.aws/**");
        assert_eq!(f("/foo/**"), "\\foo\\**"); // standard semantics: stays rooted
        assert_eq!(f("/"), "\\");
        assert_eq!(f("~/x"), "C:\\Users\\test\\x");
        assert_eq!(f("./y"), "C:\\Users\\test\\.claude\\y");
        assert_eq!(f("y"), "C:\\Users\\test\\.claude\\y");
        assert_eq!(f("/c/x"), "C:\\x");
        assert_eq!(f("C:\\abs"), "C:\\abs");
        // '/a/../b' hits the POSIX-style rewrite: 'A:\..\b' -> normalize -> 'A:\b'.
        assert_eq!(f("/a/../b"), "A:\\b");
    }

    #[test]
    fn settings_getters_raw_passthrough_and_defaults() {
        assert_eq!(get_sandbox_enabled_setting(&view(json!({}))), json!(false));
        assert_eq!(
            get_sandbox_enabled_setting(&view(json!({"sandbox": null}))),
            json!(false)
        );
        assert_eq!(
            get_sandbox_enabled_setting(&view(json!({"sandbox": {"enabled": null}}))),
            json!(false)
        );
        assert_eq!(
            get_sandbox_enabled_setting(&view(json!({"sandbox": {"enabled": "yes"}}))),
            json!("yes")
        );
        assert_eq!(
            is_auto_allow_bash_if_sandboxed_enabled(&view(json!({}))),
            json!(true)
        );
        assert_eq!(
            is_auto_allow_bash_if_sandboxed_enabled(&view(
                json!({"sandbox": {"autoAllowBashIfSandboxed": 0}})
            )),
            json!(0)
        );
        assert_eq!(
            are_unsandboxed_commands_allowed(&view(json!({}))),
            json!(true)
        );
        assert_eq!(
            are_unsandboxed_commands_allowed(&view(
                json!({"sandbox": {"allowUnsandboxedCommands": false}})
            )),
            json!(false)
        );
        assert_eq!(
            is_sandbox_required(&view(json!({"sandbox": {"enabled": true}}))),
            json!(false)
        );
        assert_eq!(
            is_sandbox_required(&view(
                json!({"sandbox": {"enabled": true, "failIfUnavailable": true}})
            )),
            json!(true)
        );
        assert_eq!(
            get_excluded_commands(&view(json!({"sandbox": {"excludedCommands": ["a", "b"]}}))),
            vec!["a", "b"]
        );
        assert_eq!(
            get_excluded_commands(&view(json!({"sandbox": null}))),
            Vec::<String>::new()
        );
    }

    #[test]
    fn platform_in_enabled_list_table() {
        let p = is_platform_in_enabled_list;
        assert!(p(None, Platform::Windows));
        assert!(p(Some(&view(json!({}))), Platform::Windows));
        assert!(!p(
            Some(&view(json!({"sandbox": {"enabledPlatforms": []}}))),
            Platform::Windows
        ));
        let mac = view(json!({"sandbox": {"enabledPlatforms": ["macos"]}}));
        assert!(!p(Some(&mac), Platform::Windows));
        let win = view(json!({"sandbox": {"enabledPlatforms": ["windows"]}}));
        assert!(p(Some(&win), Platform::Windows));
        // A string lives through `.length`/`.includes` as substring matching.
        let s = view(json!({"sandbox": {"enabledPlatforms": "windows"}}));
        assert!(p(Some(&s), Platform::Windows));
        // null -> TypeError -> catch -> true; non-array objects likewise.
        assert!(p(
            Some(&view(json!({"sandbox": {"enabledPlatforms": null}}))),
            Platform::Windows
        ));
        assert!(p(
            Some(&view(json!({"sandbox": {"enabledPlatforms": 5}}))),
            Platform::Windows
        ));
    }

    #[test]
    fn is_sandboxing_enabled_gates() {
        let enabled = view(json!({"sandbox": {"enabled": true}}));
        let deps_ok = SandboxDependencyCheck::default();
        let deps_bad = SandboxDependencyCheck {
            errors: vec!["bwrap missing".into()],
            warnings: vec![],
        };
        assert_eq!(
            is_sandboxing_enabled(&enabled, true, &deps_ok, None, Platform::Windows),
            json!(true)
        );
        assert_eq!(
            is_sandboxing_enabled(&enabled, false, &deps_ok, None, Platform::Windows),
            json!(false)
        );
        assert_eq!(
            is_sandboxing_enabled(&enabled, true, &deps_bad, None, Platform::Windows),
            json!(false)
        );
        let empty_list = view(json!({"sandbox": {"enabledPlatforms": []}}));
        assert_eq!(
            is_sandboxing_enabled(
                &enabled,
                true,
                &deps_ok,
                Some(&empty_list),
                Platform::Windows
            ),
            json!(false)
        );
        assert_eq!(
            is_sandboxing_enabled(&view(json!({})), true, &deps_ok, None, Platform::Windows),
            json!(false)
        );
    }

    #[test]
    fn sandbox_unavailable_reason_verbatim_texts() {
        let enabled = view(json!({"sandbox": {"enabled": true}}));
        let deps_ok = SandboxDependencyCheck::default();
        let deps = |errs: &[&str]| SandboxDependencyCheck {
            errors: errs.iter().map(|s| s.to_string()).collect(),
            warnings: vec![],
        };
        assert_eq!(
            get_sandbox_unavailable_reason(
                &view(json!({})),
                false,
                &deps_ok,
                None,
                Platform::Windows
            ),
            None
        );
        assert_eq!(
            get_sandbox_unavailable_reason(&enabled, false, &deps_ok, None, Platform::Windows)
                .unwrap(),
            "sandbox.enabled is set but windows is not supported"
        );
        let empty_list = view(json!({"sandbox": {"enabledPlatforms": []}}));
        assert_eq!(
            get_sandbox_unavailable_reason(
                &enabled,
                true,
                &deps_ok,
                Some(&empty_list),
                Platform::Windows
            )
            .unwrap(),
            "sandbox.enabled is set but windows is not in sandbox.enabledPlatforms"
        );
        assert_eq!(
            get_sandbox_unavailable_reason(
                &enabled,
                true,
                &deps(&["bwrap missing"]),
                None,
                Platform::Windows
            )
            .unwrap(),
            "sandbox.enabled is set but dependencies are missing: bwrap missing"
        );
    }

    #[test]
    fn locked_by_policy_counts_null_as_set() {
        let f = are_sandbox_settings_locked_by_policy;
        assert!(!f(None, None));
        let empty = view(json!({}));
        let empty_sandbox = view(json!({"sandbox": {}}));
        assert!(!f(Some(&empty), Some(&empty_sandbox)));
        let null_enabled = view(json!({"sandbox": {"enabled": null}}));
        assert!(f(Some(&null_enabled), None));
        let false_unsandboxed = view(json!({"sandbox": {"allowUnsandboxedCommands": false}}));
        assert!(f(None, Some(&false_unsandboxed)));
        let null_auto = view(json!({"sandbox": {"autoAllowBashIfSandboxed": null}}));
        assert!(f(Some(&null_auto), None));
        let false_enabled = view(json!({"sandbox": {"enabled": false}}));
        assert!(f(Some(&false_enabled), None));
    }

    // ---- startup gate (`sandbox_startup_decision`) -------------------------
    //
    // These pin the *gate*, not the predicates: the two predicate functions
    // already have their own verbatim-text tests above. What is new here is the
    // composition order (reason before required, both from ONE merged read) and
    // which arm a given (settings, host) pair lands in.

    fn host(platform: Platform, supported: bool, errors: &[&str]) -> SandboxStartupHost {
        SandboxStartupHost {
            platform,
            supported_platform: supported,
            dependency_check: SandboxDependencyCheck {
                errors: errors.iter().map(|s| (*s).to_string()).collect(),
                warnings: vec![],
            },
        }
    }

    const DEPS_MISSING: &[&str] = &["bubblewrap (bwrap) not installed"];

    #[test]
    fn startup_gate_refuses_when_required_and_unavailable() {
        // print.ts:603-609 / REPL.tsx:2352-2355: required + a reason -> exit 1.
        let settings = view(json!({"sandbox": {"enabled": true, "failIfUnavailable": true}}));
        let decision =
            sandbox_startup_decision(&settings, &host(Platform::Windows, true, DEPS_MISSING));
        let SandboxStartup::Refuse { stderr } = &decision else {
            panic!("expected Refuse, got {decision:?}");
        };
        assert_eq!(
            stderr,
            "\nError: sandbox required but unavailable: \
             sandbox.enabled is set but dependencies are missing: \
             bubblewrap (bwrap) not installed\n  \
             sandbox.failIfUnavailable is set \u{2014} refusing to start without a working \
             sandbox.\n\n"
        );
        // The code comes from the enum, not a call-site literal.
        assert_eq!(decision.exit_code(), Some(1));
    }

    #[test]
    fn startup_gate_warns_when_unavailable_but_not_required() {
        // The `failIfUnavailable: false` / unset arm. Legacy's two sites do NOT
        // agree here: headless writes the stderr line (print.ts:611-614),
        // interactive writes NO stderr (REPL.tsx:2357-2367 -> debug log + Ink
        // notification). This port takes the headless text for both modes,
        // because the Rust CLI has no notification queue; that is a deliberate,
        // one-directional widening (a security warning becomes visible in
        // interactive where legacy was silent), recorded in
        // SANDBOX_GATE_PLACEMENT.md section 5.
        let settings = view(json!({"sandbox": {"enabled": true}}));
        let decision =
            sandbox_startup_decision(&settings, &host(Platform::Windows, true, DEPS_MISSING));
        let SandboxStartup::Warn { stderr } = &decision else {
            panic!("expected Warn, got {decision:?}");
        };
        assert_eq!(
            stderr,
            "\n\u{26a0} Sandbox disabled: sandbox.enabled is set but dependencies are \
             missing: bubblewrap (bwrap) not installed\n  \
             Commands will run WITHOUT sandboxing. Network and filesystem \
             restrictions will NOT be enforced.\n\n"
        );
        assert_eq!(decision.exit_code(), None, "a warn must never exit");
    }

    #[test]
    fn startup_gate_silent_when_required_and_available() {
        // Sandbox works: reason is None, so even `failIfUnavailable: true` stays
        // quiet and the session proceeds. print.ts:615 takes the initialize()
        // arm here, which is wrapper territory, not this gate's.
        let settings = view(json!({"sandbox": {"enabled": true, "failIfUnavailable": true}}));
        let decision = sandbox_startup_decision(&settings, &host(Platform::Windows, true, &[]));
        assert_eq!(decision, SandboxStartup::Silent);
        assert_eq!(decision.exit_code(), None);
    }

    #[test]
    fn startup_gate_silent_when_never_configured() {
        // The behaviour-preserving claim: no `sandbox.enabled` anywhere -> zero
        // output on every platform, which is today's Rust behaviour unchanged.
        for (label, settings) in [
            ("empty", json!({})),
            ("enabled false", json!({"sandbox": {"enabled": false}})),
            (
                "required without enabled",
                json!({"sandbox": {"failIfUnavailable": true}}),
            ),
        ] {
            let decision = sandbox_startup_decision(
                &view(settings.clone()),
                &host(Platform::Windows, false, DEPS_MISSING),
            );
            assert_eq!(decision, SandboxStartup::Silent, "{label}: {decision:?}");
        }
    }

    #[test]
    fn windows_native_unsupported_without_enabled_never_refuses() {
        // The Windows case the brief asks about, in the shape that actually
        // matters: nobody sets `sandbox.enabled` on Windows, so the gate is
        // Silent and Rust behaves exactly as it does today. This is the
        // no-regression guarantee for a Windows deployment that never asked
        // for a sandbox.
        let decision = sandbox_startup_decision(
            &view(json!({"sandbox": {"failIfUnavailable": true}})),
            &host(Platform::Windows, false, &["Unsupported platform"]),
        );
        assert_eq!(decision, SandboxStartup::Silent);
        assert_eq!(decision.exit_code(), None);
    }

    #[test]
    fn windows_is_not_supported_still_refuses_when_required() {
        // CORRECTION to the brief's premise, pinned rather than argued.
        // `isSandboxRequired()` is platform-free —
        // `getSandboxEnabledSetting() && (failIfUnavailable ?? false)`
        // (src/utils/sandbox/sandbox-adapter.ts:479-485) — while the platform
        // check sits inside `getSandboxUnavailableReason()` (`:569-575`), which
        // on Windows native returns Some("... windows is not supported ...").
        // So legacy DOES exit 1 here, at both sites, and a gate that stayed
        // quiet would be the deviation.
        let settings = view(json!({"sandbox": {"enabled": true, "failIfUnavailable": true}}));
        let decision = sandbox_startup_decision(
            &settings,
            &host(Platform::Windows, false, &["Unsupported platform"]),
        );
        let SandboxStartup::Refuse { stderr } = &decision else {
            panic!("legacy refuses on Windows when required; got {decision:?}");
        };
        assert!(
            stderr.contains("sandbox.enabled is set but windows is not supported"),
            "{stderr}"
        );
        assert_eq!(decision.exit_code(), Some(1));

        // Same host, same settings, but `failIfUnavailable` not required -> the
        // warn arm, matching print.ts:611-614.
        let not_required = view(json!({"sandbox": {"enabled": true}}));
        assert!(matches!(
            sandbox_startup_decision(
                &not_required,
                &host(Platform::Windows, false, &["Unsupported platform"])
            ),
            SandboxStartup::Warn { .. }
        ));
    }

    #[test]
    fn startup_gate_reads_required_from_the_same_merged_object_as_the_reason() {
        // Legacy calls the same `getSettings_DEPRECATED()` (an alias of
        // `getInitialSettings`, settings.ts:820) from both predicates, so a
        // merged settings object carrying both keys cannot disagree with
        // itself. Also pins JS `A && B`: enabled-truthy wins by
        // `failIfUnavailable`, enabled-falsy short-circuits to the raw enabled
        // value however `failIfUnavailable` is set.
        let truthy_string_enabled =
            view(json!({"sandbox": {"enabled": "yes", "failIfUnavailable": true}}));
        assert!(matches!(
            sandbox_startup_decision(
                &truthy_string_enabled,
                &host(Platform::Windows, true, DEPS_MISSING)
            ),
            SandboxStartup::Refuse { .. }
        ));
        // `enabled: "no"` is a non-empty string, hence truthy, so required holds.
        let no_string = view(json!({"sandbox": {"enabled": "no", "failIfUnavailable": true}}));
        assert!(matches!(
            sandbox_startup_decision(&no_string, &host(Platform::Windows, true, DEPS_MISSING)),
            SandboxStartup::Refuse { .. }
        ));
        // Falsy enabled short-circuits `A && B` AND the reason's first guard, so
        // a bare `failIfUnavailable: true` can never refuse on its own.
        let only_required = view(json!({"sandbox": {"enabled": false, "failIfUnavailable": true}}));
        assert_eq!(
            sandbox_startup_decision(&only_required, &host(Platform::Windows, true, DEPS_MISSING)),
            SandboxStartup::Silent
        );
        // failIfUnavailable truthy-but-not-true still refuses (JS truthiness).
        let weird_required = view(json!({"sandbox": {"enabled": true, "failIfUnavailable": 1}}));
        assert!(matches!(
            sandbox_startup_decision(
                &weird_required,
                &host(Platform::Windows, true, DEPS_MISSING)
            ),
            SandboxStartup::Refuse { .. }
        ));
    }

    #[test]
    fn enabled_platforms_narrows_the_gate_without_inverting_required() {
        // The undocumented NVIDIA flag (`sandbox.enabledPlatforms`,
        // sandbox-adapter.ts:505-526) is the other route to a reason on a
        // supported platform, so it can arm a refusal for a platform that is in
        // the list-vs-not sense merely excluded.
        let settings = view(json!({
            "sandbox": {"enabled": true, "enabledPlatforms": ["macos"], "failIfUnavailable": true}
        }));
        let decision = sandbox_startup_decision(&settings, &host(Platform::Windows, true, &[]));
        let SandboxStartup::Refuse { stderr } = &decision else {
            panic!("expected Refuse, got {decision:?}");
        };
        assert!(
            stderr.contains("windows is not in sandbox.enabledPlatforms"),
            "{stderr}"
        );
        // A list containing windows is fine: no reason, so Silent.
        let settings = view(json!({
            "sandbox": {"enabled": true, "enabledPlatforms": ["windows"], "failIfUnavailable": true}
        }));
        assert_eq!(
            sandbox_startup_decision(&settings, &host(Platform::Windows, true, &[])),
            SandboxStartup::Silent
        );
    }

    #[test]
    fn host_gate_returns_a_decision_on_the_real_machine() {
        // Reachability probe for the impure wrapper: it must run without
        // panicking on whatever host the tests run on, and must never hand back
        // a decision whose exit code contradicts its arm.
        let decision = sandbox_startup_decision_for_host(None)
            .expect("the gate settings read must not fail the run");
        assert_eq!(
            decision.exit_code().is_some(),
            matches!(decision, SandboxStartup::Refuse { .. }),
            "{decision:?}"
        );
    }

    #[test]
    fn add_to_excluded_commands_table() {
        let settings = view(json!({}));
        let _ = &settings;
        let r = add_to_excluded_commands("npm run test", None, None);
        assert_eq!(r.command_pattern, "npm run test");
        assert_eq!(
            r.updated_excluded_commands,
            Some(vec!["npm run test".to_string()])
        );

        let updates = vec![PermissionUpdate {
            update_type: "addRules".into(),
            rules: vec![PermissionUpdateRule {
                tool_name: "Bash".into(),
                rule_content: Some("npm run test:*".into()),
            }],
        }];
        let r = add_to_excluded_commands("npm run test", Some(&updates), None);
        assert_eq!(r.command_pattern, "npm run test");

        // Already present -> no write.
        let existing =
            json!({"sandbox": {"excludedCommands": ["docker ps"], "other": 1}, "model": "x"});
        let updates = vec![PermissionUpdate {
            update_type: "addRules".into(),
            rules: vec![PermissionUpdateRule {
                tool_name: "Bash".into(),
                rule_content: Some("docker ps:*".into()),
            }],
        }];
        let r = add_to_excluded_commands("docker ps", Some(&updates), Some(&existing));
        assert_eq!(r.updated_excluded_commands, None);
        assert_eq!(r.updated_sandbox_settings, None);

        // First Bash rule without ruleContent wins the `.find`, so the plain
        // command string survives even with a later usable rule.
        let updates = vec![PermissionUpdate {
            update_type: "addRules".into(),
            rules: vec![
                PermissionUpdateRule {
                    tool_name: "Bash".into(),
                    rule_content: None,
                },
                PermissionUpdateRule {
                    tool_name: "Bash".into(),
                    rule_content: Some("a:*".into()),
                },
            ],
        }];
        let r = add_to_excluded_commands("x", Some(&updates), None);
        assert_eq!(r.command_pattern, "x");

        // Non-addRules / non-Bash updates are ignored.
        let updates = vec![PermissionUpdate {
            update_type: "setMode".into(),
            rules: vec![PermissionUpdateRule {
                tool_name: "Bash".into(),
                rule_content: Some("n:*".into()),
            }],
        }];
        let r = add_to_excluded_commands("cmd", Some(&updates), None);
        assert_eq!(r.command_pattern, "cmd");
        // Empty ruleContent is falsy in legacy.
        let updates = vec![PermissionUpdate {
            update_type: "addRules".into(),
            rules: vec![PermissionUpdateRule {
                tool_name: "Bash".into(),
                rule_content: Some(String::new()),
            }],
        }];
        let r = add_to_excluded_commands("cmd", Some(&updates), None);
        assert_eq!(r.command_pattern, "cmd");
    }

    #[test]
    fn merge_sandbox_settings_table() {
        let opts = |e: Option<bool>, a: Option<bool>, u: Option<bool>| SandboxSettingsOptions {
            enabled: e,
            auto_allow_bash_if_sandboxed: a,
            allow_unsandboxed_commands: u,
        };
        assert_eq!(
            merge_sandbox_settings(None, &opts(None, None, None)),
            json!({})
        );
        assert_eq!(
            merge_sandbox_settings(None, &opts(Some(true), None, None)),
            json!({"enabled": true})
        );
        let existing = json!({"enabled": false, "excludedCommands": ["x"], "other": 1});
        assert_eq!(
            merge_sandbox_settings(Some(&existing), &opts(Some(true), None, None)),
            json!({"enabled": true, "excludedCommands": ["x"], "other": 1})
        );
        assert_eq!(
            merge_sandbox_settings(Some(&existing), &opts(None, Some(false), Some(false))),
            json!({"enabled": false, "excludedCommands": ["x"], "other": 1, "autoAllowBashIfSandboxed": false, "allowUnsandboxedCommands": false})
        );
        assert_eq!(
            merge_sandbox_settings(Some(&json!(null)), &opts(Some(true), None, None)),
            json!({"enabled": true})
        );
    }

    struct EnvParts {
        sources: [Option<SettingsView>; 5],
        roots: [String; 5],
        cwd: String,
        original_cwd: String,
        claude_temp_dir: String,
        settings_file_paths: Vec<String>,
        managed_drop_in_dir: String,
        additional_dirs: Vec<String>,
        homedir: String,
    }

    fn base_parts() -> EnvParts {
        EnvParts {
            sources: [None, None, None, None, None],
            roots: [
                "C:\\Users\\test\\.claude".into(),
                "C:\\Users\\test\\project".into(),
                "C:\\Users\\test\\project".into(),
                "C:\\flagdir".into(),
                "C:\\Program Files\\ClaudeCode".into(),
            ],
            cwd: "C:\\Users\\test\\project".into(),
            original_cwd: "C:\\Users\\test\\project".into(),
            claude_temp_dir: "C:\\Users\\test\\AppData\\Local\\Temp\\claude".into(),
            settings_file_paths: vec![
                "C:\\Users\\test\\.claude\\settings.json".into(),
                "C:\\Users\\test\\project\\.claude\\settings.json".into(),
                "C:\\Users\\test\\project\\.claude\\settings.local.json".into(),
                "C:\\Program Files\\ClaudeCode\\managed-settings.json".into(),
            ],
            managed_drop_in_dir: "C:\\Program Files\\ClaudeCode\\managed-settings.d".into(),
            additional_dirs: vec![],
            homedir: "C:\\Users\\test".into(),
        }
    }

    fn run_convert(
        merged: Value,
        parts: EnvParts,
        existing: &[&str],
        worktree: Option<&str>,
    ) -> (SandboxRuntimeConfig, SandboxState) {
        let paths_exist = |p: &str| existing.iter().any(|e| *e == p);
        let ripgrep_default = RipgrepConfig {
            command: "rg.exe".into(),
            args: Some(vec!["--no-config".into()]),
            argv0: Some("rg".into()),
        };
        let env = SandboxEnv {
            settings_by_source: &parts.sources,
            settings_roots: &parts.roots,
            cwd: parts.cwd.clone(),
            original_cwd: parts.original_cwd.clone(),
            claude_temp_dir: parts.claude_temp_dir.clone(),
            settings_file_paths: parts.settings_file_paths.clone(),
            managed_settings_drop_in_dir: parts.managed_drop_in_dir.clone(),
            additional_directories_for_claude_md: parts.additional_dirs.clone(),
            ripgrep_default,
            homedir: parts.homedir.clone(),
            host_windows: true,
            paths_exist: &paths_exist,
        };
        let mut state = SandboxState {
            worktree_main_repo_path: worktree.map(str::to_string),
            bare_git_repo_scrub_paths: vec![],
        };
        let config =
            convert_to_sandbox_runtime_config(&SettingsView::new(merged), &env, &mut state);
        (config, state)
    }

    fn expected_base_deny_write() -> Vec<String> {
        let parts = base_parts();
        let mut dw: Vec<String> = parts.settings_file_paths.clone();
        dw.push(parts.managed_drop_in_dir.clone());
        dw.push("C:\\Users\\test\\project\\.claude\\skills".into());
        dw
    }

    #[test]
    fn convert_empty_settings_windows() {
        let (config, state) = run_convert(json!({}), base_parts(), &[], None);
        assert_eq!(
            config.filesystem.allow_write,
            vec![".", "C:\\Users\\test\\AppData\\Local\\Temp\\claude"]
        );
        assert_eq!(config.filesystem.deny_write, expected_base_deny_write());
        assert!(config.filesystem.deny_read.is_empty());
        assert!(config.filesystem.allow_read.is_empty());
        assert!(config.network.allowed_domains.is_empty());
        assert!(config.network.denied_domains.is_empty());
        assert_eq!(
            state.bare_git_repo_scrub_paths,
            vec![
                "C:\\Users\\test\\project\\HEAD",
                "C:\\Users\\test\\project\\objects",
                "C:\\Users\\test\\project\\refs",
                "C:\\Users\\test\\project\\hooks",
                "C:\\Users\\test\\project\\config"
            ]
        );
        assert_eq!(
            config.ripgrep,
            json!({"command": "rg.exe", "args": ["--no-config"], "argv0": "rg"})
        );
        assert_eq!(config.ignore_violations, None);
        assert_eq!(config.enable_weaker_nested_sandbox, None);
        assert_eq!(config.enable_weaker_network_isolation, None);
    }

    #[test]
    fn convert_additional_dirs_set_dedup_in_order() {
        let mut parts = base_parts();
        parts.additional_dirs = vec!["y".into(), "z".into(), "x".into()];
        let merged = json!({"permissions": {"additionalDirectories": ["x", "y", "x"]}});
        let (config, _) = run_convert(merged, parts, &[], None);
        assert_eq!(
            config.filesystem.allow_write,
            vec![
                ".",
                "C:\\Users\\test\\AppData\\Local\\Temp\\claude",
                "x",
                "y",
                "z"
            ]
        );
    }

    #[test]
    fn convert_cwd_differs_and_bare_repo_probes() {
        let mut parts = base_parts();
        parts.cwd = "C:\\Users\\test\\other".into();
        let existing = [
            "C:\\Users\\test\\project\\HEAD",
            "C:\\Users\\test\\project\\refs",
            "C:\\Users\\test\\other\\HEAD",
            "C:\\Users\\test\\other\\config",
        ];
        let (config, state) = run_convert(json!({}), parts, &existing, None);
        let dw = &config.filesystem.deny_write;
        assert!(dw.contains(&"C:\\Users\\test\\other\\.claude\\settings.json".to_string()));
        assert!(dw.contains(&"C:\\Users\\test\\other\\.claude\\settings.local.json".to_string()));
        assert!(dw.contains(&"C:\\Users\\test\\project\\.claude\\skills".to_string()));
        assert!(dw.contains(&"C:\\Users\\test\\other\\.claude\\skills".to_string()));
        // Existing bare-repo files move to denyWrite; missing ones to scrub.
        assert!(dw.contains(&"C:\\Users\\test\\project\\HEAD".to_string()));
        assert!(dw.contains(&"C:\\Users\\test\\project\\refs".to_string()));
        assert!(dw.contains(&"C:\\Users\\test\\other\\HEAD".to_string()));
        assert!(dw.contains(&"C:\\Users\\test\\other\\config".to_string()));
        assert_eq!(
            state.bare_git_repo_scrub_paths,
            vec![
                "C:\\Users\\test\\project\\objects",
                "C:\\Users\\test\\project\\hooks",
                "C:\\Users\\test\\project\\config",
                "C:\\Users\\test\\other\\objects",
                "C:\\Users\\test\\other\\refs",
                "C:\\Users\\test\\other\\hooks"
            ]
        );
    }

    #[test]
    fn convert_worktree_main_repo_gets_write_access() {
        let (config, _) = run_convert(json!({}), base_parts(), &[], Some("C:\\repo"));
        assert_eq!(
            config.filesystem.allow_write,
            vec![
                ".",
                "C:\\Users\\test\\AppData\\Local\\Temp\\claude",
                "C:\\repo"
            ]
        );
        // Equal to cwd -> not added.
        let (config, _) = run_convert(
            json!({}),
            base_parts(),
            &[],
            Some("C:\\Users\\test\\project"),
        );
        assert_eq!(
            config.filesystem.allow_write,
            vec![".", "C:\\Users\\test\\AppData\\Local\\Temp\\claude"]
        );
    }

    #[test]
    fn convert_managed_domains_only_uses_policy_only() {
        let mut parts = base_parts();
        parts.sources[4] = Some(view(json!({
            "sandbox": {"network": {"allowManagedDomainsOnly": true, "allowedDomains": ["p.com"]}},
            "permissions": {"allow": ["WebFetch(domain:pd.com)", "Edit(/policy-edit)"]}
        })));
        let merged = json!({
            "permissions": {"allow": ["WebFetch(domain:ud.com)"], "deny": ["WebFetch(domain:blocked.com)"]},
            "sandbox": {"network": {"allowedDomains": ["user.com"]}}
        });
        let (config, _) = run_convert(merged, parts, &[], None);
        assert_eq!(config.network.allowed_domains, vec!["p.com", "pd.com"]);
        // Denied domains still come from merged permissions.
        assert_eq!(config.network.denied_domains, vec!["blocked.com"]);
        assert!(
            config
                .filesystem
                .allow_write
                .contains(&"C:\\Program Files\\ClaudeCode\\policy-edit".to_string())
        );
    }

    #[test]
    fn convert_managed_domains_only_without_policy_setting_is_off() {
        let merged = json!({"sandbox": {"network": {"allowedDomains": ["user.com"]}}});
        let (config, _) = run_convert(merged, base_parts(), &[], None);
        assert_eq!(config.network.allowed_domains, vec!["user.com"]);
    }

    #[test]
    fn convert_managed_read_paths_only_keeps_policy_entries() {
        let mut parts = base_parts();
        parts.sources[0] = Some(view(
            json!({"sandbox": {"filesystem": {"allowRead": ["/ar-user"]}}}),
        ));
        parts.sources[4] = Some(view(json!({
            "sandbox": {"filesystem": {"allowManagedReadPathsOnly": true, "allowRead": ["/policy-read"]}}
        })));
        let (config, _) = run_convert(json!({}), parts, &[], None);
        // '/policy-read' is POSIX-rooted, so on the Windows host it normalizes
        // to a root-relative '\policy-read' (standard semantics, #30067).
        assert_eq!(config.filesystem.allow_read, vec!["\\policy-read"]);
    }

    #[test]
    fn convert_null_and_undefined_fields() {
        let merged = json!({
            "sandbox": {
                "network": null,
                "filesystem": null,
                "ignoreViolations": null,
                "enableWeakerNestedSandbox": null,
                "enableWeakerNetworkIsolation": false,
                "ripgrep": null
            }
        });
        let (config, _) = run_convert(merged, base_parts(), &[], None);
        assert_eq!(config.ignore_violations, Some(json!(null)));
        assert_eq!(config.enable_weaker_nested_sandbox, Some(json!(null)));
        assert_eq!(config.enable_weaker_network_isolation, Some(json!(false)));
        // ripgrep null -> the default config.
        assert_eq!(
            config.ripgrep,
            json!({"command": "rg.exe", "args": ["--no-config"], "argv0": "rg"})
        );
    }

    #[test]
    fn convert_ripgrep_override_passthrough() {
        let merged =
            json!({"sandbox": {"ripgrep": {"command": "myrg", "args": ["-a"], "argv0": "x"}}});
        let (config, _) = run_convert(merged, base_parts(), &[], None);
        assert_eq!(
            config.ripgrep,
            json!({"command": "myrg", "args": ["-a"], "argv0": "x"})
        );
        // An empty object overrides with an empty object.
        let (config, _) = run_convert(json!({"sandbox": {"ripgrep": {}}}), base_parts(), &[], None);
        assert_eq!(config.ripgrep, json!({}));
    }

    #[test]
    fn convert_per_source_rules_resolve_against_their_root() {
        let mut parts = base_parts();
        parts.sources[0] = Some(view(json!({
            "permissions": {
                "allow": ["Edit(/user/**)", "Edit(//abs-user/**)", "Edit(rel-user)", "Edit(~/home-user)"],
                "deny": ["Edit(/user-deny)", "Read(/user-read-deny)", "Read(//abs-read)"]
            }
        })));
        parts.sources[4] = Some(view(json!({
            "permissions": {"allow": ["Edit(/policy/**)"], "deny": ["Read(/policy-read)"]}
        })));
        let merged =
            json!({"permissions": {"allow": ["Edit(/merged/**)"], "deny": ["Read(/merged-deny)"]}});
        let (config, _) = run_convert(merged, parts, &[], None);
        let aw = &config.filesystem.allow_write;
        assert!(aw.contains(&"C:\\Users\\test\\.claude\\user\\**".to_string()));
        assert!(aw.contains(&"/abs-user/**".to_string()));
        assert!(aw.contains(&"rel-user".to_string()));
        assert!(aw.contains(&"~/home-user".to_string()));
        assert!(aw.contains(&"C:\\Program Files\\ClaudeCode\\policy\\**".to_string()));
        // Merged-settings rules are NOT walked here (per-source loop only).
        assert!(!aw.contains(&"C:\\Users\\test\\project\\merged\\**".to_string()));
        let dr = &config.filesystem.deny_read;
        assert!(dr.contains(&"C:\\Users\\test\\.claude\\user-read-deny".to_string()));
        assert!(dr.contains(&"/abs-read".to_string()));
        assert!(dr.contains(&"C:\\Program Files\\ClaudeCode\\policy-read".to_string()));
    }

    #[test]
    fn convert_per_source_fs_settings_and_allow_read_gate() {
        let mut parts = base_parts();
        parts.sources[0] = Some(view(json!({"sandbox": {"filesystem": {
            "allowWrite": ["/w", "//w2", "~/w3", "relw"], "denyWrite": ["/dw"], "denyRead": ["/dr"], "allowRead": ["/ar"]
        }}})));
        parts.sources[4] = Some(view(
            json!({"sandbox": {"filesystem": {"allowRead": ["/arpol"]}}}),
        ));
        let (config, _) = run_convert(json!({}), parts, &[], None);
        let aw = &config.filesystem.allow_write;
        assert!(aw.contains(&"\\w".to_string()));
        assert!(aw.contains(&"/w2".to_string()));
        assert!(aw.contains(&"C:\\Users\\test\\w3".to_string()));
        assert!(aw.contains(&"C:\\Users\\test\\.claude\\relw".to_string()));
        assert!(config.filesystem.deny_write.contains(&"\\dw".to_string()));
        assert!(config.filesystem.deny_read.contains(&"\\dr".to_string()));
        assert_eq!(config.filesystem.allow_read, vec!["\\ar", "\\arpol"]);
    }

    #[test]
    fn detect_worktree_with_reader_table() {
        let d = |platform_win: bool, cwd: &str, file: Option<&str>| {
            let reader = |_: &str| file.map(str::to_string);
            detect_worktree_main_repo_path_with_reader(cwd, platform_win, &reader)
        };
        assert_eq!(
            d(
                true,
                "C:\\repo\\wt",
                Some("gitdir: C:\\repo\\.git\\worktrees\\wt\n")
            )
            .as_deref(),
            Some("C:\\repo")
        );
        assert_eq!(
            d(
                true,
                "C:\\repo\\wt",
                Some("gitdir: C:\\repo\\.git\\worktrees\\wt\r\n")
            )
            .as_deref(),
            Some("C:\\repo")
        );
        assert_eq!(
            d(
                true,
                "C:\\repo\\wt",
                Some("gitdir:  C:\\repo\\.git\\worktrees\\wt  \n")
            )
            .as_deref(),
            Some("C:\\repo")
        );
        assert_eq!(
            d(
                true,
                "C:\\repo\\wt",
                Some("gitdir: ../main/.git/worktrees/wt\n")
            )
            .as_deref(),
            Some("C:\\repo\\main")
        );
        assert_eq!(
            d(true, "C:\\repo\\wt", Some("gitdir: .git/worktrees/wt\n")).as_deref(),
            Some("C:\\repo\\wt")
        );
        assert_eq!(d(true, "C:\\repo\\wt", Some("gitdir:x\n")), None);
        assert_eq!(d(true, "C:\\repo\\wt", Some(" gitdir: x\n")), None);
        assert_eq!(
            d(
                true,
                "C:\\repo\\wt",
                Some("\u{feff}gitdir: C:\\repo\\.git\\worktrees\\wt\n")
            ),
            None
        );
        assert_eq!(d(true, "C:\\repo\\wt", Some("gitdir:  \nfoo\n")), None);
        assert_eq!(
            d(
                true,
                "C:\\repo\\wt",
                Some("junk\nmore junk\ngitdir: C:\\repo\\.git\\worktrees\\wt\n")
            )
            .as_deref(),
            Some("C:\\repo")
        );
        assert_eq!(d(true, "C:\\repo\\wt", None), None);
        assert_eq!(d(true, "C:\\repo\\wt", Some("")), None);
        assert_eq!(
            d(false, "/repo/wt", Some("gitdir: /repo/.git/worktrees/wt\n")).as_deref(),
            Some("/repo")
        );
        assert_eq!(
            d(
                false,
                "/repo/wt",
                Some("gitdir: ../main/.git/worktrees/wt\n")
            )
            .as_deref(),
            Some("/repo/main")
        );
        // The first `gitdir:` match wins even when its target has no marker.
        assert_eq!(
            d(
                false,
                "/repo/wt",
                Some("gitdir: x\rgitdir: /repo/.git/worktrees/wt\n")
            ),
            None
        );
        assert_eq!(
            d(
                false,
                "/repo/wt",
                Some("gitdir: /repo/.git/worktrees/wt\u{2028}junk\u{2028}gitdir: /bad\n")
            )
            .as_deref(),
            Some("/repo")
        );
    }

    #[test]
    fn detect_worktree_real_fs() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        let gitdir = format!("gitdir: {}\\.git\\worktrees\\wt\n", dir.path().display());
        std::fs::write(wt.join(".git"), gitdir).unwrap();
        let found = detect_worktree_main_repo_path(&wt.to_string_lossy(), true);
        assert_eq!(
            found.as_deref(),
            Some(dir.path().to_string_lossy().as_ref())
        );
        // .git as a directory -> read fails -> None
        let other = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(other.path().join(".git")).unwrap();
        assert_eq!(
            detect_worktree_main_repo_path(&other.path().to_string_lossy(), true),
            None
        );
    }

    #[test]
    fn scrub_bare_git_repo_files_removes_planted_paths() {
        let dir = tempfile::tempdir().unwrap();
        let head = dir.path().join("HEAD");
        std::fs::write(&head, b"x").unwrap();
        let refs = dir.path().join("refs");
        std::fs::create_dir_all(refs.join("heads")).unwrap();
        let missing = dir.path().join("missing");
        scrub_bare_git_repo_files(&[
            head.to_string_lossy().into_owned(),
            refs.to_string_lossy().into_owned(),
            missing.to_string_lossy().into_owned(),
        ]);
        assert!(!head.exists());
        assert!(!refs.exists());
    }

    // ---- `/sandbox` status text (`sandbox_status`) -------------------------
    //
    // Legacy `src/commands/sandbox-toggle/index.ts:22-36` builds the line from
    // exactly two status arms (`sandbox enabled…` / `sandbox disabled`) plus
    // three glyph choices (`:14-20`) and an optional ` (managed)` suffix
    // (`:32-34`). The three states below are asserted against those literals;
    // the fourth, `RuntimeMissing`, is the port's own state and is asserted to
    // land on legacy's *disabled* arm.

    fn status_of(
        settings: Value,
        supported: bool,
        errors: &[&str],
        locked: bool,
        runtime_present: bool,
    ) -> SandboxStatus {
        let merged = view(settings);
        let dependency_check = SandboxDependencyCheck {
            errors: errors.iter().map(|s| (*s).to_string()).collect(),
            warnings: vec![],
        };
        sandbox_status(
            &merged,
            supported,
            &dependency_check,
            Some(&merged),
            Platform::Windows,
            locked,
            runtime_present,
        )
    }

    #[test]
    fn sandbox_status_text_matches_the_legacy_enabled_arm() {
        // `autoAllowBashIfSandboxed ?? true` and
        // `allowUnsandboxedCommands ?? true`, so a bare `enabled: true` is the
        // "auto-allow, fallback allowed" variant (index.ts:24-29); index.ts:36
        // appends the hint.
        let status = status_of(
            json!({"sandbox": {"enabled": true}}),
            true,
            &[],
            false,
            true,
        );
        assert_eq!(status.state, SandboxStatusState::Enabled);
        assert_eq!(
            status.text,
            "\u{2714} sandbox enabled (auto-allow), fallback allowed (\u{23CE} to configure)"
        );
        // index.ts:24-26 and :29 without the auto-allow/fallback clauses.
        let status = status_of(
            json!({"sandbox": {
                "enabled": true,
                "autoAllowBashIfSandboxed": false,
                "allowUnsandboxedCommands": false
            }}),
            true,
            &[],
            false,
            true,
        );
        assert_eq!(
            status.text,
            "\u{2714} sandbox enabled (\u{23CE} to configure)"
        );
        // index.ts:32-34: `(managed)` lands after the fallback clause.
        let status = status_of(json!({"sandbox": {"enabled": true}}), true, &[], true, true);
        assert_eq!(
            status.text,
            "\u{2714} sandbox enabled (auto-allow), fallback allowed (managed) \
             (\u{23CE} to configure)"
        );
    }

    #[test]
    fn sandbox_status_text_does_not_claim_a_sandbox_without_a_runtime() {
        // The defect this pins: `is_sandboxing_enabled` has no runtime input at
        // all (`sandbox.rs:1212-1240`), while this build installs
        // `runtime: None` (`main.rs:300-308`). Reading the configured answer as
        // the status printed "sandbox enabled" for a session whose every
        // command runs direct. Legacy's vocabulary holds two arms, so the
        // honest rendering is its disabled arm -- `isSandboxingEnabled()` fails
        // closed on every host that cannot sandbox (`sandbox-adapter.ts:598-610`)
        // -- with the warning glyph legacy reserves for exactly that case
        // (index.ts:16-20: `!hasDeps ? warning : …`). The live legacy build
        // renders exactly this shape on a host that cannot sandbox (`bun`
        // oracle against `src/commands/sandbox-toggle/index.ts`, NODE_ENV=test,
        // Windows host: FACTS {"platform":"windows","supported":false,
        // "isSandboxingEnabled":false,"depErrors":["Unsupported platform"]}
        // -> DESCRIPTION "‼ sandbox disabled (⏎ to configure)"; the glyph
        // differs only by `figures`' win32 table, see the constants above).
        let status = status_of(
            json!({"sandbox": {"enabled": true}}),
            true,
            &[],
            false,
            false,
        );
        assert_eq!(status.state, SandboxStatusState::RuntimeMissing);
        assert_eq!(
            status.text,
            "\u{26A0} sandbox disabled (\u{23CE} to configure)"
        );
        assert!(
            !status.text.contains("sandbox enabled"),
            "a runtime-less session may not claim an enabled sandbox: {}",
            status.text
        );
        // Same settings, runtime present: the other half of the pair, so the
        // two answers cannot be produced by one predicate.
        assert_eq!(
            status_of(
                json!({"sandbox": {"enabled": true}}),
                true,
                &[],
                false,
                true
            )
            .state,
            SandboxStatusState::Enabled
        );
    }

    #[test]
    fn sandbox_status_text_reports_the_platform_as_unsupported() {
        // sandbox-toggle.tsx:14-20: the platform answer comes before the status
        // line and is an error, so no setting and no runtime can turn it into
        // "sandbox enabled".
        for (settings, runtime_present) in [
            (json!({}), false),
            (json!({"sandbox": {"enabled": true}}), true),
        ] {
            let status = status_of(settings, false, &[], false, runtime_present);
            assert_eq!(status.state, SandboxStatusState::PlatformUnsupported);
            assert_eq!(
                status.text,
                "Error: Sandboxing is currently only supported on macOS, Linux, and WSL2."
            );
        }
    }

    #[test]
    fn sandbox_status_text_reports_the_legacy_disabled_arm() {
        // index.ts:19-22: nothing configured -> circle + `sandbox disabled`.
        let status = status_of(json!({}), true, &[], false, true);
        assert_eq!(status.state, SandboxStatusState::NotConfigured);
        assert_eq!(
            status.text,
            "\u{25EF} sandbox disabled (\u{23CE} to configure)"
        );
        // index.ts:16-18: a failed dependency check fails the feature closed
        // and switches the glyph, still inside the disabled arm.
        let status = status_of(
            json!({"sandbox": {"enabled": true}}),
            true,
            &["bwrap missing"],
            false,
            true,
        );
        assert_eq!(status.state, SandboxStatusState::NotConfigured);
        assert_eq!(
            status.text,
            "\u{26A0} sandbox disabled (\u{23CE} to configure)"
        );
        // `isSandboxingEnabled()` also reads `enabledPlatforms`; an empty list
        // is a "no" and lands on the same arm.
        let status = status_of(
            json!({"sandbox": {"enabled": true, "enabledPlatforms": []}}),
            true,
            &[],
            false,
            true,
        );
        assert_eq!(status.state, SandboxStatusState::NotConfigured);
        assert_eq!(
            status.text,
            "\u{25EF} sandbox disabled (\u{23CE} to configure)"
        );
        // index.ts:32-34 applies to the disabled arm too.
        let status = status_of(json!({}), true, &[], true, false);
        assert_eq!(
            status.text,
            "\u{25EF} sandbox disabled (managed) (\u{23CE} to configure)"
        );
    }
}
