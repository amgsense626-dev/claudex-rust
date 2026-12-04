
//! Offline-testable core of `src/utils/ide.ts` (the whole file short of live
//! transports), plus the two helpers it imports from
//! `src/utils/idePathConversion.ts` (`WindowsToWSLConverter`,
//! `checkWSLDistroMatch`) and the `lt` it imports from `src/utils/semver.ts`.
//!
//! Ported surface (legacy file -> items):
//!
//! * `ide.ts`
//!   - `supportedIdeConfigs` (all 18 entries, byte-exact keywords/display
//!     names, insertion order preserved for `Object.entries` scans),
//!     `isVSCodeIde` / `isJetBrainsIde` (runtime-string lookup, as legacy),
//!     `isSupportedVSCodeTerminal` / `isSupportedJetBrainsTerminal` /
//!     `isSupportedTerminal` / `getTerminalIdeType` (env inputs injected;
//!     legacy's `memoize` wrappers cache per process and are the caller's --
//!     observable only when the env mutates mid-process)
//!   - `getSortedIdeLockfiles`, `readIdeLockfile` (`jsonParse` + old
//!     newline-list fallback, filename-port extraction incl. the
//!     first-occurrence `.replace('.lock','')` quirk), `getIdeLockfilesPaths`
//!     (WSL heuristics, `/mnt/c/Users` scan), `cleanupStaleIdeLockfiles`
//!   - `getWindowsUserProfile` (env first, PowerShell fallback via the runner)
//!   - `detectIDEs` -- the full validity pipeline: skip-valid-check env,
//!     SSE-port match, workspace-folder containment (WSL distro gate + both
//!     original/converted paths, Windows drive-letter case fold), the lazy
//!     ancestor-PID walk, name fallback, ws/sse URL construction, and the
//!     envPort single-out filter. A mid-loop JS TypeError on a non-array
//!     `workspaceFolders` returns the partial list (legacy catch), modeled
//!     as `DetectIdesOutcome { caught: true, .. }`
//!   - `checkIdeConnection` (TCP probe seam; real impl = connect_timeout),
//!     `detectHostIP` (env override, WSL gateway regex via the runner,
//!     connection check; legacy memoizes by `win:port` -- caller's)
//!   - `findAvailableIDE` (30s poll, 1s sleep, scroll-drain skip, abort of a
//!     previous search; clock/sleep/detect injected) and the module-global
//!     `currentIDESearch` as a caller-owned [`IdeSearchState`]
//!   - `detectRunningIDEs` / `detectRunningIDEsCached` /
//!     `resetDetectRunningIDEs` over a caller-owned [`RunningIdesCache`],
//!     with the three byte-verbatim `ps`/`tasklist` command strings and the
//!     Linux vscode-vs-cursor/appcode exclusion quirk
//!   - `toIDEDisplayName` (config name -> editor-name table -> command
//!     basename -> lodash `capitalize`), `EDITOR_DISPLAY_NAMES`
//!   - extension install flow: `maybeInstallIDEExtension` (status mapping,
//!     `tengu_ext_installed` / `tengu_ext_install_error` as returned event
//!     names, diffTool auto-set via an injected config pair),
//!     `installIDEExtension` (version compare via [`semver_lt`], the 500ms
//!     sleep, `${code}: ${error} ${stderr}` throw), `isIDEExtensionInstalled`,
//!     `getInstalledVSCodeExtensionVersion`, `getInstallationEnv` (Linux
//!     DISPLAY quirk), `getVSCodeIDECommand` (win `.cmd` suffix; mac
//!     parent-process walk), `getVSCodeIDECommandByParentProcess` (mac `ps`
//!     walk over the runner), `installFromArtifactory` (npmrc token parse,
//!     verbatim error texts, finally-cleanup), `isCursorInstalled` /
//!     `isWindsurfInstalled` / `isVSCodeInstalled`
//!   - MCP-client helpers: `hasAccessToIDEExtensionDiffFeature`,
//!     `getConnectedIdeName`, `getIdeClientName`, `getConnectedIdeClient`
//!     over a minimal [`McpClientView`]
//!   - `maybeNotifyIDEConnected` (notification seam), `closeOpenDiffs`
//!     (`callIdeRpc('closeAllDiffTabs', {})`, errors swallowed),
//!     `initializeIdeIntegration` (config/env gates; callback delivery order
//!     normalized to a deterministic sequence -- legacy's interleaving is
//!     scheduler-dependent, documented below)
//!
//! Seams (the caller owns these; they are deliberately not in this module):
//! `getFsImplementation` -> [`IdeFsProbe`] (`RealIdeFs` = std::fs),
//! `execFileNoThrow*` / `execa` / `execSyncWithDefaults_DEPRECATED` /
//! `wslpath` -> [`CommandRunner`] / [`ShellRunner`] (`RealCommandRunner` /
//! `RealShellRunner`), `createConnection` -> [`TcpConnectProbe`],
//! `process.kill(pid, 0)` -> [`ProcessProbe`], axios -> [`HttpGetter`],
//! `sleep` -> [`Sleeper`], `Date.now` -> injected `now_ms`, `getGlobalConfig`/
//! `saveGlobalConfig` -> the `IdeGlobalConfigBridge` pair, `logEvent` ->
//! returned event names, `logError` / `logForDebugging` -> dropped (debug
//! channel only; value-neutral), `env.terminal` / `envDynamic.terminal` /
//! `getPlatform` / `MACRO.VERSION` / `os.homedir` / `os.tmpdir` -> [`IdeEnv`],
//! `getOriginalCwd` -> `IdeEnv::cwd_original`, `process.cwd()` ->
//! `IdeEnv::cwd_host`, `memoize` -> caller caches.
//!
//! Documented limits (do not read the port as stronger than it is):
//! `normalize('NFC')` is skipped (no unicode-normalization dependency;
//! rounds 13/15 precedent) -- paths already in NFC compare identically, NFD
//! inputs on macOS may diverge; lockfile JSON fields are extracted with JS
//! truthiness for the realistic types (string/number/array), pathological
//! types (string `pid`, object `ideName`) are treated as absent rather than
//! coercing as JS would; `path.resolve` strictly throws on non-string path
//! elements in `workspaceFolders` (modeled as the caught partial-return);
//! UTF-16-vs-`char` indexing differences are limited to astral-plane
//! `capitalize`/`basename` inputs (probe-pinned where reachable).
//!
//! This module is self-contained (one `mod` line integrates it); the node
//! `path` subset it carries is byte-carried from the probe-verified copy in
//! `rust/prompt_suggestion.rs` (same lib/path.js v24.19.0 port).

// ============================================================================
// JS string semantics
// ============================================================================

/// The 25 BMP code points `String.prototype.trim` strips (ECMA-262). This is
/// also exactly the JS regex `\s` class (Whitespace + LineTerminator, all in
/// the BMP). Differs from Rust's `char::is_whitespace` at U+0085 (Rust
/// strips, JS keeps) and U+FEFF (JS strips, Rust keeps).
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
// Node `path` module subset -- posix + win32 (lib/path.js v24.19.0)
// ============================================================================
//
// Exactly the functions `ide.ts` consumes from the host `path` module
// (`join`, `resolve`, and via part-of-file `basename`, plus the `sep` used
// for splitting) and the `normalize` they build on. Byte-carried from the
// probe-verified copy in `rust/prompt_suggestion.rs` (trimmed to this
// surface); the file stays self-contained so the peer integrates it with one
// `mod` line.

fn chars_of(s: &str) -> Vec<char> {
    s.chars().collect()
}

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

/// `path.posix` (the subset `speculation.ts` imports).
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

    /// `posix.resolve(...)`. `cwd_posix` is `process.cwd()`.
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

    pub fn join(args: &[&str]) -> String {
        let parts: Vec<&str> = args.iter().copied().filter(|a| !a.is_empty()).collect();
        if parts.is_empty() {
            return ".".to_string();
        }
        normalize(&parts.join("/"))
    }
}

/// `path.win32` (the subset `ide.ts` consumes).
pub mod path_win32 {
    use super::*;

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

/// Host `path` semantics (Node's default `path` module on the host the binary
/// runs on).
pub fn host_join(args: &[&str], host_windows: bool) -> String {
    if host_windows {
        path_win32::join(args)
    } else {
        path_posix::join(args)
    }
}
use serde_json::Value;

// ============================================================================
// JS helpers this file needs beyond the carried bundle
// ============================================================================

/// JS `Number.parseInt(string, 10)` with no radix argument: leading JS
/// whitespace and a `+`/`-` sign are allowed, `0x`/`0X` selects base 16,
/// digits are consumed up to the first invalid character, `NaN` when none.
pub fn js_parse_int(s: &str) -> f64 {
    let t = s.trim_start_matches(is_js_whitespace);
    let (sign, rest) = if let Some(r) = t.strip_prefix('-') {
        (-1.0, r)
    } else if let Some(r) = t.strip_prefix('+') {
        (1.0, r)
    } else {
        (1.0, t)
    };
    let (radix, digits) =
        if let Some(r) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
            (16u32, r)
        } else {
            (10u32, rest)
        };
    let mut value = 0.0f64;
    let mut any = false;
    for c in digits.chars() {
        let d = c.to_digit(radix);
        match d {
            Some(d) => {
                value = value * radix as f64 + d as f64;
                any = true;
            }
            None => break,
        }
    }
    if any { sign * value } else { f64::NAN }
}

/// JS truthiness for a number (0 and NaN are falsy).
pub fn js_number_truthy(n: f64) -> bool {
    n != 0.0 && !n.is_nan()
}

/// lodash `capitalize`: `upperFirst(toLower(string))`. Reachable call sites
/// pass strings; `toLower` is `String.prototype.toLowerCase` for them.
pub fn lodash_capitalize(s: &str) -> String {
    let lower = s.to_lowercase();
    let mut chars = lower.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => {
            let mut out = String::new();
            for c in first.to_uppercase() {
                out.push(c);
            }
            out.push_str(chars.as_str());
            out
        }
    }
}

/// Node `path.win32.basename` / `path.posix.basename` (lib/path.js v24.19.0),
/// selected by the host platform. The Windows variant skips a leading drive
/// spec (`basename("C:foo")` is `"foo"`, `basename("C:")` is `""`).
pub fn host_basename(path: &str, host_windows: bool) -> String {
    if host_windows {
        win32_basename(path)
    } else {
        posix_basename(path)
    }
}

fn win32_basename(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let p = chars_of(path);
    let len = p.len();
    let mut start: usize = 0;
    let mut end: isize = -1;
    let mut matched_slash = true;
    // Skip a drive spec: `X:` at the beginning. `matchedSlash` stays true so a
    // trailing separator after the root (`C:\a\` -> "a") still resolves.
    // (Node and Bun agree on this; the probe pins it.)
    if len > 1 && p[1] == ':' {
        start = 2;
        end = -1;
    }
    let mut i: isize = len as isize - 1;
    while i >= start as isize {
        let code = p[i as usize];
        if is_path_separator(code) {
            if !matched_slash {
                start = i as usize + 1;
                break;
            }
        } else if end == -1 {
            matched_slash = false;
            end = i + 1;
        }
        i -= 1;
    }
    if end == -1 {
        return String::new();
    }
    let end = end as usize;
    let start = if start <= end { start } else { end };
    chars_of(path)[start..end].iter().collect()
}

fn posix_basename(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let p = chars_of(path);
    let len = p.len();
    let mut start: usize = 0;
    let mut end: isize = -1;
    let mut matched_slash = true;
    let mut i: isize = len as isize - 1;
    while i >= 0 {
        let code = p[i as usize];
        if code == '/' {
            if !matched_slash {
                start = i as usize + 1;
                break;
            }
        } else if end == -1 {
            matched_slash = false;
            end = i + 1;
        }
        i -= 1;
    }
    if end == -1 {
        return String::new();
    }
    let end = end as usize;
    let start = if start <= end { start } else { end };
    chars_of(path)[start..end].iter().collect()
}

/// `isFsInaccessible` (`src/utils/errors.ts`): ENOENT / EACCES / EPERM /
/// ENOTDIR / ELOOP.
pub fn is_fs_inaccessible_error(code: &str) -> bool {
    matches!(code, "ENOENT" | "EACCES" | "EPERM" | "ENOTDIR" | "ELOOP")
}

/// `isEnvTruthy` (`src/utils/envUtils.ts`). `None` models `undefined`; an
/// empty string is falsy; otherwise `lowercase().trim()` in
/// `{1, true, yes, on}`.
pub fn is_env_truthy(env_var: Option<&str>) -> bool {
    match env_var {
        None => false,
        Some("") => false,
        Some(value) => {
            let normalized = js_trim(value).to_lowercase();
            matches!(normalized.as_str(), "1" | "true" | "yes" | "on")
        }
    }
}

/// `isEnvDefinedFalsy` (`src/utils/envUtils.ts:39-47`).
/// `None` (unset) and `Some("")` are both `false` in legacy
/// (`if (envVar === undefined) return false; if (!envVar) return false`),
/// which is why this cannot be `!is_env_truthy`.
pub fn is_env_defined_falsy(env_var: Option<&str>) -> bool {
    match env_var {
        None => false,
        Some("") => false,
        Some(value) => {
            let normalized = js_trim(value).to_lowercase();
            matches!(normalized.as_str(), "0" | "false" | "no" | "off")
        }
    }
}

// ============================================================================
// semver `lt` (`src/utils/semver.ts` -- Bun.semver.order path)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidVersion(pub String);

impl std::fmt::Display for InvalidVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Invalid version: {}", self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SemverVersion {
    major: u64,
    /// Absent components compare GREATER than any present value on Bun
    /// (`Bun.semver.order('1.2', '1.2.1') === 1`); the probe pins this.
    minor: Option<u64>,
    patch: Option<u64>,
    prerelease: Option<Vec<SemverIdentifier>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SemverIdentifier {
    Numeric(u64),
    Alpha(String),
}

/// Parses a version per the npm-loose grammar Bun's `semver.order` accepts:
/// optional whitespace and `v`/`=` prefix, numeric major/minor/patch with
/// missing parts defaulting to 0, optional `-prerelease` (dot-separated
/// numeric/alpha identifiers) and `+build` (ignored).
fn parse_semver_loose(input: &str) -> Option<SemverVersion> {
    let s = js_trim(input);
    let s = s
        .strip_prefix('v')
        .or_else(|| s.strip_prefix('='))
        .unwrap_or(s);
    let s = s.trim_start_matches(is_js_whitespace);
    if s.is_empty() {
        return None;
    }
    let (core, rest) = match s.find(['-', '+']) {
        Some(idx) => (&s[..idx], &s[idx..]),
        None => (s, ""),
    };
    let (prerelease_src, build) = match rest.strip_prefix('-') {
        Some(after_dash) => match after_dash.find('+') {
            // A `+` inside the prerelease terminates it; everything after is
            // build metadata.
            Some(idx) => (Some(&after_dash[..idx]), &after_dash[idx + 1..]),
            None => (Some(after_dash), ""),
        },
        None => match rest.strip_prefix('+') {
            Some(after_plus) => (None, after_plus),
            None => (None, ""),
        },
    };
    if build
        .chars()
        .any(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '.'))
    {
        return None;
    }
    let mut nums: Vec<u64> = Vec::new();
    for part in core.split('.') {
        if nums.len() >= 3 {
            return None;
        }
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        nums.push(part.parse::<u64>().ok()?);
    }
    let major = *nums.first()?;
    let minor = nums.get(1).copied();
    let patch = nums.get(2).copied();
    let prerelease = match prerelease_src {
        // An empty prerelease (`1.2.3-`) is treated as absent on Bun.
        None => None,
        Some("") => None,
        Some(src) => {
            let mut ids = Vec::new();
            for ident in src.split('.') {
                if ident.is_empty() {
                    return None;
                }
                if !ident.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                    return None;
                }
                if ident.chars().all(|c| c.is_ascii_digit()) {
                    let value = ident.parse::<u64>().unwrap_or(u64::MAX);
                    ids.push(SemverIdentifier::Numeric(value));
                } else {
                    ids.push(SemverIdentifier::Alpha(ident.to_string()));
                }
            }
            Some(ids)
        }
    };
    Some(SemverVersion {
        major,
        minor,
        patch,
        prerelease,
    })
}

fn semver_compare_identifiers(a: &SemverIdentifier, b: &SemverIdentifier) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (SemverIdentifier::Numeric(x), SemverIdentifier::Numeric(y)) => x.cmp(y),
        (SemverIdentifier::Alpha(x), SemverIdentifier::Alpha(y)) => x.cmp(y),
        (SemverIdentifier::Numeric(_), SemverIdentifier::Alpha(_)) => Ordering::Less,
        (SemverIdentifier::Alpha(_), SemverIdentifier::Numeric(_)) => Ordering::Greater,
    }
}

fn semver_compare(a: &SemverVersion, b: &SemverVersion) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    // Present numeric components compare numerically; an ABSENT component is
    // greater than any present one (probe-pinned Bun behavior, e.g.
    // `Bun.semver.order('1.2', '1.2.1') === 1`).
    fn cmp_component(x: Option<u64>, y: Option<u64>) -> Ordering {
        match (x, y) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(x), Some(y)) => x.cmp(&y),
        }
    }
    match a.major.cmp(&b.major) {
        Ordering::Equal => {}
        other => return other,
    }
    for ordering in [
        cmp_component(a.minor, b.minor),
        cmp_component(a.patch, b.patch),
    ] {
        match ordering {
            Ordering::Equal => {}
            other => return other,
        }
    }
    match (&a.prerelease, &b.prerelease) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(xs), Some(ys)) => {
            let n = xs.len().min(ys.len());
            for i in 0..n {
                match semver_compare_identifiers(&xs[i], &ys[i]) {
                    Ordering::Equal => {}
                    other => return other,
                }
            }
            xs.len().cmp(&ys.len())
        }
    }
}

/// `lt(a, b)` from `src/utils/semver.ts` on the Bun path
/// (`Bun.semver.order(a, b) === -1`). Invalid versions error (legacy: the
/// throw propagates into the caller's catch).
pub fn semver_lt(a: &str, b: &str) -> Result<bool, InvalidVersion> {
    let pa = parse_semver_loose(a).ok_or_else(|| InvalidVersion(a.to_string()))?;
    let pb = parse_semver_loose(b).ok_or_else(|| InvalidVersion(b.to_string()))?;
    Ok(semver_compare(&pa, &pb) == std::cmp::Ordering::Less)
}

// ============================================================================
// supportedIdeConfigs
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdeKind {
    Vscode,
    Jetbrains,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdeType {
    Cursor,
    Windsurf,
    Vscode,
    Intellij,
    Pycharm,
    Webstorm,
    Phpstorm,
    Rubymine,
    Clion,
    Goland,
    Rider,
    Datagrip,
    Appcode,
    Dataspell,
    Aqua,
    Gateway,
    Fleet,
    Androidstudio,
}

impl IdeType {
    pub fn as_str(self) -> &'static str {
        match self {
            IdeType::Cursor => "cursor",
            IdeType::Windsurf => "windsurf",
            IdeType::Vscode => "vscode",
            IdeType::Intellij => "intellij",
            IdeType::Pycharm => "pycharm",
            IdeType::Webstorm => "webstorm",
            IdeType::Phpstorm => "phpstorm",
            IdeType::Rubymine => "rubymine",
            IdeType::Clion => "clion",
            IdeType::Goland => "goland",
            IdeType::Rider => "rider",
            IdeType::Datagrip => "datagrip",
            IdeType::Appcode => "appcode",
            IdeType::Dataspell => "dataspell",
            IdeType::Aqua => "aqua",
            IdeType::Gateway => "gateway",
            IdeType::Fleet => "fleet",
            IdeType::Androidstudio => "androidstudio",
        }
    }
}

/// `Object.entries(supportedIdeConfigs)` insertion order.
pub const IDE_ORDER: [IdeType; 18] = [
    IdeType::Cursor,
    IdeType::Windsurf,
    IdeType::Vscode,
    IdeType::Intellij,
    IdeType::Pycharm,
    IdeType::Webstorm,
    IdeType::Phpstorm,
    IdeType::Rubymine,
    IdeType::Clion,
    IdeType::Goland,
    IdeType::Rider,
    IdeType::Datagrip,
    IdeType::Appcode,
    IdeType::Dataspell,
    IdeType::Aqua,
    IdeType::Gateway,
    IdeType::Fleet,
    IdeType::Androidstudio,
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IdeConfig {
    pub ide_kind: IdeKind,
    pub display_name: &'static str,
    pub process_keywords_windows: &'static [&'static str],
}

pub fn ide_config(ide: IdeType) -> &'static IdeConfig {
    match ide {
        IdeType::Cursor => &IdeConfig {
            ide_kind: IdeKind::Vscode,
            display_name: "Cursor",
            process_keywords_windows: &["cursor.exe"],
        },
        IdeType::Windsurf => &IdeConfig {
            ide_kind: IdeKind::Vscode,
            display_name: "Windsurf",
            process_keywords_windows: &["windsurf.exe"],
        },
        IdeType::Vscode => &IdeConfig {
            ide_kind: IdeKind::Vscode,
            display_name: "VS Code",
            process_keywords_windows: &["code.exe"],
        },
        IdeType::Intellij => &IdeConfig {
            ide_kind: IdeKind::Jetbrains,
            display_name: "IntelliJ IDEA",
            process_keywords_windows: &["idea64.exe"],
        },
        IdeType::Pycharm => &IdeConfig {
            ide_kind: IdeKind::Jetbrains,
            display_name: "PyCharm",
            process_keywords_windows: &["pycharm64.exe"],
        },
        IdeType::Webstorm => &IdeConfig {
            ide_kind: IdeKind::Jetbrains,
            display_name: "WebStorm",
            process_keywords_windows: &["webstorm64.exe"],
        },
        IdeType::Phpstorm => &IdeConfig {
            ide_kind: IdeKind::Jetbrains,
            display_name: "PhpStorm",
            process_keywords_windows: &["phpstorm64.exe"],
        },
        IdeType::Rubymine => &IdeConfig {
            ide_kind: IdeKind::Jetbrains,
            display_name: "RubyMine",
            process_keywords_windows: &["rubymine64.exe"],
        },
        IdeType::Clion => &IdeConfig {
            ide_kind: IdeKind::Jetbrains,
            display_name: "CLion",
            process_keywords_windows: &["clion64.exe"],
        },
        IdeType::Goland => &IdeConfig {
            ide_kind: IdeKind::Jetbrains,
            display_name: "GoLand",
            process_keywords_windows: &["goland64.exe"],
        },
        IdeType::Rider => &IdeConfig {
            ide_kind: IdeKind::Jetbrains,
            display_name: "Rider",
            process_keywords_windows: &["rider64.exe"],
        },
        IdeType::Datagrip => &IdeConfig {
            ide_kind: IdeKind::Jetbrains,
            display_name: "DataGrip",
            process_keywords_windows: &["datagrip64.exe"],
        },
        IdeType::Appcode => &IdeConfig {
            ide_kind: IdeKind::Jetbrains,
            display_name: "AppCode",
            process_keywords_windows: &["appcode.exe"],
        },
        IdeType::Dataspell => &IdeConfig {
            ide_kind: IdeKind::Jetbrains,
            display_name: "DataSpell",
            process_keywords_windows: &["dataspell64.exe"],
        },
        IdeType::Aqua => &IdeConfig {
            ide_kind: IdeKind::Jetbrains,
            display_name: "Aqua",
            // Do not auto-detect since aqua is too common
            process_keywords_windows: &["aqua64.exe"],
        },
        IdeType::Gateway => &IdeConfig {
            ide_kind: IdeKind::Jetbrains,
            display_name: "Gateway",
            // Do not auto-detect since gateway is too common
            process_keywords_windows: &["gateway64.exe"],
        },
        IdeType::Fleet => &IdeConfig {
            ide_kind: IdeKind::Jetbrains,
            display_name: "Fleet",
            // Do not auto-detect since fleet is too common
            process_keywords_windows: &["fleet.exe"],
        },
        IdeType::Androidstudio => &IdeConfig {
            ide_kind: IdeKind::Jetbrains,
            display_name: "Android Studio",
            process_keywords_windows: &["studio64.exe"],
        },
    }
}

/// `supportedIdeConfigs[name]` for a runtime string (legacy casts freely).
pub fn ide_config_for_name(name: &str) -> Option<&'static IdeConfig> {
    IDE_ORDER
        .iter()
        .find(|ide| ide.as_str() == name)
        .map(|ide| ide_config(*ide))
}

pub fn is_vscode_ide(ide: Option<&str>) -> bool {
    match ide {
        None => false,
        Some(name) => ide_config_for_name(name)
            .map(|config| config.ide_kind == IdeKind::Vscode)
            .unwrap_or(false),
    }
}

pub fn is_jetbrains_ide(ide: Option<&str>) -> bool {
    match ide {
        None => false,
        Some(name) => ide_config_for_name(name)
            .map(|config| config.ide_kind == IdeKind::Jetbrains)
            .unwrap_or(false),
    }
}

// ============================================================================
// JetBrains plugin detection (`src/utils/jetbrains.ts`)
// ============================================================================

/// `PLUGIN_PREFIX` (`jetbrains.ts:6`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const JETBRAINS_PLUGIN_PREFIX: &str = "claude-code-jetbrains-plugin";

/// `ideNameToDirMap` (`jetbrains.ts:9-25`), keyed by the lowercased IDE name.
/// The values are literal directory prefixes: legacy turns each into
/// `new RegExp('^' + p)`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn jetbrains_ide_dir_patterns(ide_name: &str) -> &'static [&'static str] {
    match ide_name.to_ascii_lowercase().as_str() {
        "pycharm" => &["PyCharm"],
        "intellij" => &["IntelliJIdea", "IdeaIC"],
        "webstorm" => &["WebStorm"],
        "phpstorm" => &["PhpStorm"],
        "rubymine" => &["RubyMine"],
        "clion" => &["CLion"],
        "goland" => &["GoLand"],
        "rider" => &["Rider"],
        "datagrip" => &["DataGrip"],
        "appcode" => &["AppCode"],
        "dataspell" => &["DataSpell"],
        "aqua" => &["Aqua"],
        "gateway" => &["Gateway"],
        "fleet" => &["Fleet"],
        "androidstudio" => &["AndroidStudio"],
        _ => &[],
    }
}

/// `buildCommonPluginDirectoryPaths` (`jetbrains.ts:29-88`). `platform` is a
/// Node `process.platform` string, `home` is `os.homedir()`, and `appdata` /
/// `localappdata` are the Windows env values (`||`, so an empty value falls
/// back to the `AppData` join). An unknown IDE name returns no directories,
/// exactly as legacy returns before the platform switch.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn jetbrains_plugin_directory_paths(
    ide_name: &str,
    platform: &str,
    home: &str,
    appdata: Option<&str>,
    localappdata: Option<&str>,
) -> Vec<String> {
    let mut directories = Vec::new();
    if jetbrains_ide_dir_patterns(ide_name).is_empty() {
        return directories;
    }
    match platform {
        "darwin" => {
            directories.push(path_posix::join(&[
                home,
                "Library",
                "Application Support",
                "JetBrains",
            ]));
            directories.push(path_posix::join(&[home, "Library", "Application Support"]));
            if ide_name.eq_ignore_ascii_case("androidstudio") {
                directories.push(path_posix::join(&[
                    home,
                    "Library",
                    "Application Support",
                    "Google",
                ]));
            }
        }
        "win32" => {
            let app_data = appdata
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| path_win32::join(&[home, "AppData", "Roaming"]));
            let local_app_data = localappdata
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| path_win32::join(&[home, "AppData", "Local"]));
            directories.push(path_win32::join(&[&app_data, "JetBrains"]));
            directories.push(path_win32::join(&[&local_app_data, "JetBrains"]));
            directories.push(app_data);
            if ide_name.eq_ignore_ascii_case("androidstudio") {
                directories.push(path_win32::join(&[&local_app_data, "Google"]));
            }
        }
        "linux" => {
            directories.push(path_posix::join(&[home, ".config", "JetBrains"]));
            directories.push(path_posix::join(&[home, ".local", "share", "JetBrains"]));
            for pattern in jetbrains_ide_dir_patterns(ide_name) {
                directories.push(path_posix::join(&[home, &format!(".{pattern}")]));
            }
            if ide_name.eq_ignore_ascii_case("androidstudio") {
                directories.push(path_posix::join(&[home, ".config", "Google"]));
            }
        }
        _ => {}
    }
    directories
}

/// `detectPluginDirectories` (`jetbrains.ts:91-140`). Each base directory is
/// scanned pattern-major in legacy order; an entry matches on the `^pattern`
/// prefix and is accepted when it is a directory or a symlink (GNU stow users
/// symlink their config dirs). Linux pushes the IDE directory itself; every
/// other platform requires a `<dir>/plugins` that stats. Read errors on a base
/// directory are skipped, and the result is de-duplicated in first-seen order.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn detect_jetbrains_plugin_directories(
    ide_name: &str,
    base_dirs: &[String],
    platform: &str,
    fs: &dyn IdeFsProbe,
) -> Vec<String> {
    let patterns = jetbrains_ide_dir_patterns(ide_name);
    let mut found: Vec<String> = Vec::new();
    if patterns.is_empty() {
        return found;
    }
    let join: fn(&[&str]) -> String = if platform == "win32" {
        path_win32::join
    } else {
        path_posix::join
    };
    for base_dir in base_dirs {
        let Ok(entries) = fs.readdir(base_dir) else {
            continue;
        };
        for pattern in patterns {
            for entry in &entries {
                if !entry.name.starts_with(*pattern) {
                    continue;
                }
                if !entry.is_directory && !entry.is_symbolic_link {
                    continue;
                }
                let dir = join(&[base_dir, &entry.name]);
                if platform == "linux" {
                    push_unique(&mut found, dir);
                    continue;
                }
                let plugin_dir = join(&[&dir, "plugins"]);
                if fs.stat_mtime_ms(&plugin_dir).is_ok() {
                    push_unique(&mut found, plugin_dir);
                }
            }
        }
    }
    found
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn push_unique(found: &mut Vec<String>, value: String) {
    if !found.contains(&value) {
        found.push(value);
    }
}

/// `isJetBrainsPluginInstalled` (`jetbrains.ts:142-155`): the plugin directory
/// exists in any detected plugins dir. `stat` is modelled by
/// [`IdeFsProbe::stat_mtime_ms`], the probe's existence check.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_jetbrains_plugin_installed(
    ide_name: &str,
    base_dirs: &[String],
    platform: &str,
    fs: &dyn IdeFsProbe,
) -> bool {
    let join: fn(&[&str]) -> String = if platform == "win32" {
        path_win32::join
    } else {
        path_posix::join
    };
    detect_jetbrains_plugin_directories(ide_name, base_dirs, platform, fs)
        .iter()
        .any(|dir| {
            fs.stat_mtime_ms(&join(&[dir, JETBRAINS_PLUGIN_PREFIX]))
                .is_ok()
        })
}

/// `isJetBrainsPluginInstalledCached` (`jetbrains.ts:151-176`) as a
/// caller-owned cache. Legacy memoizes both the boolean and the in-flight
/// promise per `IdeType`; a synchronous caller cannot observe the promise, so
/// the first result is kept until `force_refresh` clears it.
#[derive(Debug, Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct JetBrainsPluginCache {
    installed: std::collections::HashMap<String, bool>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl JetBrainsPluginCache {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.installed.clear();
    }

    pub fn is_installed(
        &mut self,
        ide_name: &str,
        force_refresh: bool,
        probe: &dyn Fn(&str) -> bool,
    ) -> bool {
        if force_refresh {
            self.installed.remove(ide_name);
        }
        if let Some(cached) = self.installed.get(ide_name) {
            return *cached;
        }
        let result = probe(ide_name);
        self.installed.insert(ide_name.to_string(), result);
        result
    }
}

/// `buildCommonPluginDirectoryPaths` + `isJetBrainsPluginInstalled`
/// (`jetbrains.ts:29-148`) bound to a live [`IdeEnv`]: the same two steps
/// `isJetBrainsPluginInstalled` performs, but with `platform()`, `homedir()`
/// and `APPDATA`/`LOCALAPPDATA` supplied from the environment instead of the
/// process globals.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn jetbrains_plugin_installed_from_env(
    ide_name: &str,
    env: &IdeEnv,
    fs: &dyn IdeFsProbe,
) -> bool {
    let base_dirs = jetbrains_plugin_directory_paths(
        ide_name,
        env.node_platform,
        &env.home_dir,
        env.appdata.as_deref(),
        env.localappdata.as_deref(),
    );
    is_jetbrains_plugin_installed(ide_name, &base_dirs, env.node_platform, fs)
}

/// The `isJetBrainsPluginInstalledCached` production binding: legacy memoizes
/// per `IdeType` in a module-level map (`jetbrains.ts:150-180`), so a caller
/// that must answer synchronously owns one [`JetBrainsPluginCache`] for the
/// lifetime of the process. `force_refresh` mirrors the parameter: it drops
/// the entry before probing.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn jetbrains_plugin_installed_cached_from_env(
    cache: &mut JetBrainsPluginCache,
    ide_name: &str,
    force_refresh: bool,
    env: &IdeEnv,
    fs: &dyn IdeFsProbe,
) -> bool {
    cache.is_installed(ide_name, force_refresh, &|name: &str| {
        jetbrains_plugin_installed_from_env(name, env, fs)
    })
}

// ============================================================================
// IDE path conversion (`src/utils/idePathConversion.ts`)
// ============================================================================

/// The WSL UNC shape `^\\wsl(?:\.localhost|\$)\\([^\\]+)(.*)$`
/// (`idePathConversion.ts:35-38`, `:113-116`): the distro name and the
/// remainder after it. The regex is anchored, so a path without the prefix
/// does not match.
fn split_wsl_unc_path(windows_path: &str) -> Option<(&str, &str)> {
    let rest = windows_path.strip_prefix("\\\\wsl")?;
    let rest = if let Some(rest) = rest.strip_prefix(".localhost") {
        rest
    } else {
        rest.strip_prefix('$')?
    };
    let rest = rest.strip_prefix('\\')?;
    let separator = rest.find('\\').unwrap_or(rest.len());
    let distro = &rest[..separator];
    if distro.is_empty() {
        return None;
    }
    Some((distro, &rest[separator..]))
}

/// `checkWSLDistroMatch` (`idePathConversion.ts:106-118`): a WSL UNC path must
/// name the same distro; every other path counts as a match.
pub fn check_wsl_distro_match(windows_path: &str, wsl_distro_name: &str) -> bool {
    match split_wsl_unc_path(windows_path) {
        Some((distro, _)) => distro == wsl_distro_name,
        None => true,
    }
}

/// The catch-arm conversion of `toLocalPath` (`idePathConversion.ts:57-62`):
/// backslashes become forward slashes and a leading drive letter becomes
/// `/mnt/<letter>`. The drive replacement is case-insensitive and only runs
/// at the start of the string.
fn manual_windows_to_wsl_path(windows_path: &str) -> String {
    let replaced = windows_path.replace('\\', "/");
    let bytes = replaced.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return format!(
            "/mnt/{}{}",
            (bytes[0] as char).to_ascii_lowercase(),
            &replaced[2..]
        );
    }
    replaced
}

/// `WindowsToWSLConverter` (`idePathConversion.ts:25-77`) over the
/// [`CommandRunner`] `wslpath` seam. `execFileSync` throws on a non-zero exit
/// or a spawn error, so only a zero exit with no spawn error is a success;
/// `toLocalPath` then falls back to the manual mapping and `toIDEPath` keeps
/// the original path.
pub struct WindowsToWslConverter {
    pub wsl_distro_name: Option<String>,
}

impl WindowsToWslConverter {
    pub fn new(wsl_distro_name: Option<&str>) -> Self {
        Self {
            wsl_distro_name: wsl_distro_name.map(str::to_owned),
        }
    }

    pub fn to_local_path(&self, windows_path: &str, runner: &dyn CommandRunner) -> String {
        if windows_path.is_empty() {
            return windows_path.to_string();
        }
        if let Some(distro) = self.wsl_distro_name.as_deref() {
            if !check_wsl_distro_match(windows_path, distro) {
                return windows_path.to_string();
            }
        }
        let result = runner.run("wslpath", &["-u", windows_path], None);
        if result.code == 0 && result.error.is_empty() {
            return result.stdout.trim().to_string();
        }
        manual_windows_to_wsl_path(windows_path)
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_ide_path(&self, wsl_path: &str, runner: &dyn CommandRunner) -> String {
        if wsl_path.is_empty() {
            return wsl_path.to_string();
        }
        let result = runner.run("wslpath", &["-w", wsl_path], None);
        if result.code == 0 && result.error.is_empty() {
            return result.stdout.trim().to_string();
        }
        wsl_path.to_string()
    }
}

// ============================================================================
// terminal predicates
// ============================================================================

/// Terminal env values the predicates read (`env.terminal`,
/// `envDynamic.terminal`, `FORCE_CODE_TERMINAL`).
#[derive(Debug, Clone, Default)]
pub struct TerminalsEnv {
    pub terminal: Option<String>,
    pub terminal_dynamic: Option<String>,
    pub force_code_terminal: bool,
}

/// `isSupportedVSCodeTerminal()`. Legacy memoizes; the value depends only on
/// `env.terminal`, which is process-stable.
pub fn is_supported_vscode_terminal(env: &TerminalsEnv) -> bool {
    is_vscode_ide(env.terminal.as_deref())
}

/// `isSupportedJetBrainsTerminal()`.
pub fn is_supported_jetbrains_terminal(env: &TerminalsEnv) -> bool {
    is_jetbrains_ide(env.terminal_dynamic.as_deref())
}

/// `isSupportedTerminal()`.
pub fn is_supported_terminal(env: &TerminalsEnv) -> bool {
    is_supported_vscode_terminal(env)
        || is_supported_jetbrains_terminal(env)
        || env.force_code_terminal
}

/// `getTerminalIdeType()` -- `null` when not a supported terminal, otherwise
/// the raw `env.terminal` string (legacy casts it to `IdeType` without
/// validation, so unknown strings flow through as-is).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_terminal_ide_type(env: &TerminalsEnv) -> Option<String> {
    if !is_supported_terminal(env) {
        return None;
    }
    env.terminal.clone()
}

/// `JETBRAINS_IDES` (`src/utils/env.ts:123-140`) — the ordered keys the
/// `__CFBundleIdentifier` scan tests with `includes`. Order is load-bearing:
/// `jetbrains` precedes `androidstudio`, so a bundle id containing both
/// resolves to `jetbrains`.
pub const JETBRAINS_IDE_TERMINAL_KEYS: [&str; 16] = [
    "pycharm",
    "intellij",
    "webstorm",
    "phpstorm",
    "rubymine",
    "clion",
    "goland",
    "rider",
    "datagrip",
    "appcode",
    "dataspell",
    "aqua",
    "gateway",
    "fleet",
    "jetbrains",
    "androidstudio",
];

/// `detectTerminal()` (`src/utils/env.ts:143-242`) reduced to the ordered
/// chain this port needs, packaged as the [`TerminalsEnv`] the terminal
/// predicates consume.
///
/// The chain order is load-bearing (`env.ts:144-191`): the VS Code family is
/// identified by `CURSOR_TRACE_ID` and `VSCODE_GIT_ASKPASS_MAIN` *before*
/// `TERM_PROGRAM`, because Cursor/Windsurf/antigravity under WSL all report
/// `TERM_PROGRAM=vscode`. `__CFBundleIdentifier` is the macOS bundle path
/// (hence `vscodium`/`androidstudio`/the JetBrains names). Only after those
/// does `TERM_PROGRAM` get used verbatim — which is the step that matters on
/// Windows. The later arms (`WT_SESSION`, `ConEmuANSI`, `MSYSTEM`,
/// `SESSIONNAME`, `TMUX`, `KONSOLE_VERSION`, — are terminal names, never
/// IDE keys, so none of them can produce a supported `IdeType`; they are
/// deliberately not modelled, and their absence cannot change
/// [`get_terminal_ide_type`]'s answer.
///
/// `terminal_dynamic` mirrors `envDynamic.terminal` =
/// `getTerminalWithJetBrainsDetection()` (`envDynamic.ts:114-129`): the sync
/// fallback `'pycharm'` when `TERMINAL_EMULATOR` is JedieTerm.
pub fn detect_terminal_env() -> TerminalsEnv {
    detect_terminal_env_with(&|name: &str| {
        std::env::var(name).ok().filter(|value| !value.is_empty())
    })
}

/// [`detect_terminal_env`] with the process environment injected, so the
/// ordered chain can be pinned by a test without touching real env vars.
/// `lookup` models `process.env[name]` with legacy's truthiness: legacy's
/// `process.env.X` is `undefined` when unset and `''` when empty, and every
/// arm tests it as a condition, so empty behaves exactly like unset.
pub fn detect_terminal_env_with(lookup: &dyn Fn(&str) -> Option<String>) -> TerminalsEnv {
    let terminal = if lookup("CURSOR_TRACE_ID").is_some() {
        Some("cursor".to_owned())
    } else if let Some(askpass) = lookup("VSCODE_GIT_ASKPASS_MAIN") {
        // `VSCODE_GIT_ASKPASS_MAIN?.includes(...)` (`env.ts:146-154`).
        if askpass.contains("cursor") {
            Some("cursor".to_owned())
        } else if askpass.contains("windsurf") {
            Some("windsurf".to_owned())
        } else if askpass.contains("antigravity") {
            Some("antigravity".to_owned())
        } else {
            detect_terminal_from_bundle_and_term_program(lookup)
        }
    } else {
        detect_terminal_from_bundle_and_term_program(lookup)
    };

    let terminal_dynamic = if lookup("TERMINAL_EMULATOR").as_deref() == Some("JetBrains-JediTerm") {
        Some("pycharm".to_owned())
    } else {
        terminal.clone()
    };

    TerminalsEnv {
        terminal,
        terminal_dynamic,
        force_code_terminal: lookup("FORCE_CODE_TERMINAL").is_some(),
    }
}

/// The `__CFBundleIdentifier` -> `VisualStudioVersion` -> `TERM_PROGRAM` tail
/// of `detectTerminal()` (`env.ts:155-191`), split out so both entry paths
/// above run the same ordering instead of duplicating it.
fn detect_terminal_from_bundle_and_term_program(
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    if let Some(bundle) = lookup("__CFBundleIdentifier") {
        let bundle = bundle.to_lowercase();
        if bundle.contains("vscodium") {
            return Some("codium".to_owned());
        }
        if bundle.contains("windsurf") {
            return Some("windsurf".to_owned());
        }
        if bundle.contains("com.google.android.studio") {
            return Some("androidstudio".to_owned());
        }
        // `for (const ide of JETBRAINS_IDES) if (bundleId.includes(ide))`
        // (`env.ts:160-164`) -- first match in list order.
        for name in JETBRAINS_IDE_TERMINAL_KEYS {
            if bundle.contains(name) {
                return Some(name.to_owned());
            }
        }
    }

    if lookup("VisualStudioVersion").is_some() {
        // Desktop Visual Studio, not VS Code (`env.ts:166-169`).
        return Some("visualstudio".to_owned());
    }

    if lookup("TERMINAL_EMULATOR").as_deref() == Some("JetBrains-JediTerm") {
        return Some("pycharm".to_owned());
    }

    // `TERM` checks run before `TERM_PROGRAM` (`env.ts:180-187`).
    if lookup("TERM").as_deref() == Some("xterm-ghostty") {
        return Some("ghostty".to_owned());
    }
    if lookup("TERM").is_some_and(|term| term.contains("kitty")) {
        return Some("kitty".to_owned());
    }

    lookup("TERM_PROGRAM")
}

// ============================================================================
// toIDEDisplayName
// ============================================================================

pub const EDITOR_DISPLAY_NAMES: [(&str, &str); 12] = [
    ("code", "VS Code"),
    ("cursor", "Cursor"),
    ("windsurf", "Windsurf"),
    ("antigravity", "Antigravity"),
    ("vi", "Vim"),
    ("vim", "Vim"),
    ("nano", "nano"),
    ("notepad", "Notepad"),
    ("start /wait notepad", "Notepad"),
    ("emacs", "Emacs"),
    ("subl", "Sublime Text"),
    ("atom", "Atom"),
];

/// `toIDEDisplayName(terminal)`. `host_windows` selects the host `path`
/// module used for the basename step.
pub fn to_ide_display_name(terminal: Option<&str>, host_windows: bool) -> String {
    let terminal = match terminal {
        None => return "IDE".to_string(),
        Some(t) if t.is_empty() => return "IDE".to_string(),
        Some(t) => t,
    };

    if let Some(config) = ide_config_for_name(terminal) {
        return config.display_name.to_string();
    }

    // Check editor command names (exact match first)
    let lowered = js_trim(terminal).to_lowercase();
    if let Some((_, name)) = EDITOR_DISPLAY_NAMES.iter().find(|(k, _)| *k == lowered) {
        return name.to_string();
    }

    // Extract command name from path/arguments
    let command = terminal.split(' ').next().unwrap_or("");
    if !command.is_empty() {
        let command_name = host_basename(command, host_windows).to_lowercase();
        if !command_name.is_empty() {
            if let Some((_, mapped)) = EDITOR_DISPLAY_NAMES
                .iter()
                .find(|(k, _)| *k == command_name)
            {
                return mapped.to_string();
            }
            return lodash_capitalize(&command_name);
        }
    }

    lodash_capitalize(terminal)
} // ============================================================================
// seams
// ============================================================================

/// `NodeJS.ErrnoException`-shaped error: `code` feeds `isFsInaccessible` and
/// the WSL debug line; `message` is display-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsError {
    pub code: String,
    pub message: String,
}

impl FsError {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(code: &str, message: &str) -> Self {
        FsError {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntryInfo {
    pub name: String,
    pub is_directory: bool,
    pub is_symbolic_link: bool,
}

/// `getFsImplementation()` subset consumed by `ide.ts`.
pub trait IdeFsProbe {
    fn readdir(&self, path: &str) -> Result<Vec<DirEntryInfo>, FsError>;
    /// `stat(path).mtime.getTime()` (epoch milliseconds).
    fn stat_mtime_ms(&self, path: &str) -> Result<f64, FsError>;
    /// `readFile(path, 'utf-8')` (lossy UTF-8, as Node's decoder).
    fn read_file(&self, path: &str) -> Result<String, FsError>;
    fn unlink(&self, path: &str) -> Result<(), FsError>;
}

/// `execFileNoThrow` / `execFileNoThrowWithCwd` / `execa` shape. `code` is the
/// exit code (0 on success); `stdout`/`stderr` are raw; `error` is the spawn
/// error message when the process could not be started (`result.error`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecResult {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub error: String,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl ExecResult {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn ok(stdout: &str) -> Self {
        ExecResult {
            code: 0,
            stdout: stdout.to_string(),
            stderr: String::new(),
            error: String::new(),
        }
    }

    pub fn fail(code: i32, stderr: &str) -> Self {
        ExecResult {
            code,
            stdout: String::new(),
            stderr: stderr.to_string(),
            error: String::new(),
        }
    }
}

/// Sync program+args exec seam (`execFileNoThrow*`, `execFileSync wslpath`).
/// `env` carries the legacy `{ ...process.env, DISPLAY: '' }` override when
/// `getInstallationEnv` produced one (`Some(&[("DISPLAY", "")])`).
pub trait CommandRunner {
    fn run(&self, program: &str, args: &[&str], env: Option<&[(&str, &str)]>) -> ExecResult;
}

/// Shell-pipeline seam (`execa(script, { shell: true, reject: false })` for
/// the process-detection scans).
pub trait ShellRunner {
    fn shell(&self, script: &str) -> ExecResult;
}

/// `process.kill(pid, 0)` -- `true` when the call does not throw. Unlike
/// `pidLock.ts`'s helper there is no pid<=1 guard here; callers gate on JS
/// truthiness of the pid first.
pub trait ProcessProbe {
    fn is_running(&self, pid: f64) -> bool;
}

/// `net.createConnection({ host, port, timeout })` reduced to its observable
/// result: `true` iff the socket emits `connect` before `error`/`timeout`.
pub trait TcpConnectProbe {
    fn can_connect(&self, host: &str, port: f64, timeout_ms: u64) -> bool;
}

/// axios subset used by `installFromArtifactory`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct HttpError {
    /// `axios.isAxiosError(error)`.
    pub is_axios: bool,
    pub message: String,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait HttpGetter {
    /// `axios.get(url, { headers })` -> `response.data` as text (`.trim()` is
    /// applied by the caller).
    fn get_text(&self, url: &str, bearer: &str) -> Result<String, HttpError>;
    /// `axios.get(url, { responseType: 'stream' })` piped to `dest`.
    fn get_to_file(&self, url: &str, bearer: &str, dest: &str) -> Result<(), HttpError>;
}

/// `sleep(ms)` -- synchronous no-op in tests, real sleep in production.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait Sleeper {
    fn sleep_ms(&self, ms: u64);
}

/// `process.kill(pid, 0)` on the real machine.
pub struct RealProcessProbe;

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(
        dw_desired_access: u32,
        b_inherit_handle: i32,
        dw_process_id: u32,
    ) -> *mut core::ffi::c_void;
    fn CloseHandle(h_object: *mut core::ffi::c_void) -> i32;
}

impl ProcessProbe for RealProcessProbe {
    fn is_running(&self, pid: f64) -> bool {
        if !pid.is_finite() || pid <= 0.0 || pid.fract() != 0.0 {
            // process.kill throws for non-integer pids; the legacy catch
            // turns that into `false`.
            return false;
        }
        let pid = pid as i64;
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        if pid > u32::MAX as i64 {
            return false;
        }
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32) };
        if handle.is_null() {
            return false;
        }
        unsafe { CloseHandle(handle) };
        true
    }
}

/// Production runner: `Command` with output capture; no shell.
pub struct RealCommandRunner;

impl CommandRunner for RealCommandRunner {
    fn run(&self, program: &str, args: &[&str], env: Option<&[(&str, &str)]>) -> ExecResult {
        let mut command = std::process::Command::new(program);
        command.args(args);
        if let Some(pairs) = env {
            for (key, value) in pairs {
                command.env(key, value);
            }
        }
        match command.output() {
            Ok(output) => ExecResult {
                code: output.status.code().unwrap_or(1),
                stdout: String::from_utf8_lossy(&output.stdout).to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).to_string(),
                error: String::new(),
            },
            Err(error) => ExecResult {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
                error: error.to_string(),
            },
        }
    }
}

/// Production shell runner: `cmd /C` / `sh -c`.
pub struct RealShellRunner;

impl ShellRunner for RealShellRunner {
    fn shell(&self, script: &str) -> ExecResult {
        let output = std::process::Command::new("cmd")
            .args(["/C", script])
            .output();
        match output {
            Ok(output) => ExecResult {
                code: output.status.code().unwrap_or(1),
                stdout: String::from_utf8_lossy(&output.stdout).to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).to_string(),
                error: String::new(),
            },
            Err(error) => ExecResult {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
                error: error.to_string(),
            },
        }
    }
}

/// Production fs probe over `std::fs`.
pub struct RealIdeFs;

impl IdeFsProbe for RealIdeFs {
    fn readdir(&self, path: &str) -> Result<Vec<DirEntryInfo>, FsError> {
        let entries = std::fs::read_dir(path).map_err(io_to_fs_error)?;
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry.map_err(io_to_fs_error)?;
            let metadata = entry.metadata();
            let (is_directory, is_symbolic_link) = match &metadata {
                Ok(metadata) => (
                    metadata.is_dir(),
                    entry.file_type().map(|t| t.is_symlink()).unwrap_or(false),
                ),
                Err(_) => (false, false),
            };
            out.push(DirEntryInfo {
                name: entry.file_name().to_string_lossy().to_string(),
                is_directory,
                is_symbolic_link,
            });
        }
        Ok(out)
    }

    fn stat_mtime_ms(&self, path: &str) -> Result<f64, FsError> {
        let metadata = std::fs::metadata(path).map_err(io_to_fs_error)?;
        let modified = metadata.modified().map_err(io_to_fs_error)?;
        let ms = modified
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as f64)
            .unwrap_or(0.0);
        Ok(ms)
    }

    fn read_file(&self, path: &str) -> Result<String, FsError> {
        let bytes = std::fs::read(path).map_err(io_to_fs_error)?;
        Ok(String::from_utf8_lossy(&bytes).to_string())
    }

    fn unlink(&self, path: &str) -> Result<(), FsError> {
        std::fs::remove_file(path).map_err(io_to_fs_error)
    }
}

fn io_to_fs_error(error: std::io::Error) -> FsError {
    let code = match error.kind() {
        std::io::ErrorKind::NotFound => "ENOENT",
        std::io::ErrorKind::PermissionDenied => "EACCES",
        std::io::ErrorKind::AlreadyExists => "EEXIST",
        std::io::ErrorKind::InvalidInput => "EINVAL",
        _ => "UNKNOWN",
    };
    FsError {
        code: code.to_string(),
        message: error.to_string(),
    }
}

/// Production TCP probe.
pub struct RealTcpConnectProbe;

impl TcpConnectProbe for RealTcpConnectProbe {
    fn can_connect(&self, host: &str, port: f64, timeout_ms: u64) -> bool {
        if !port.is_finite() || port < 0.0 || port > 65535.0 {
            return false;
        }
        let addr = match std::net::ToSocketAddrs::to_socket_addrs(&(host, port as u16)) {
            Ok(mut addrs) => match addrs.next() {
                Some(addr) => addr,
                None => return false,
            },
            Err(_) => return false,
        };
        std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(timeout_ms))
            .is_ok()
    }
}

/// Production sleeper.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct RealSleeper;

impl Sleeper for RealSleeper {
    fn sleep_ms(&self, ms: u64) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

/// Environment facts consumed by IDE helpers on Windows.
#[derive(Debug, Clone)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct IdeEnv {
    pub terminals: TerminalsEnv,
    /// `process.env.USER_TYPE === 'ant'` (module-load-time `EXTENSION_ID`).
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub user_type_ant: bool,
    /// Raw `process.env.CLAUDE_CODE_SSE_PORT` string.
    pub claude_code_sse_port: Option<String>,
    /// Raw `process.env.CLAUDE_CODE_IDE_SKIP_VALID_CHECK` string.
    pub skip_valid_check: Option<String>,
    pub wsl_distro_name: Option<String>,
    pub ide_host_override: Option<String>,
    /// Raw `process.env.CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL` string.
    pub skip_auto_install: Option<String>,
    pub userprofile: Option<String>,
    /// `getOriginalCwd()`.
    pub cwd_original: String,
    /// `process.cwd()` -- used by the host `path.resolve`/`join`.
    pub cwd_host: String,
    /// `getClaudeConfigHomeDir()`.
    pub claude_config_home_dir: String,
    /// `os.homedir()` (`~/.npmrc`).
    pub home_dir: String,
    /// `os.tmpdir()` (artifactory vsix temp path).
    pub tmp_dir: String,
    /// `MACRO.VERSION` (`getClaudeCodeVersion()`).
    pub claude_code_version: String,
    /// `process.ppid`.
    pub ppid: f64,
    /// `process.pid`.
    pub pid: f64,
    /// Host `path` module selection for `join`/`resolve`/`basename`/sep.
    pub host_windows: bool,
    /// `os.platform()` — the string `jetbrains.ts:41` switches on
    /// (`win32` / `darwin` / `linux`).
    pub node_platform: &'static str,
    /// `getPlatform() === 'wsl'` (`src/utils/platform.ts:11-49`). This is the
    /// gate legacy uses for both the WSL lockfile-path heuristics
    /// (`ide.ts:465-467`) and the WSL branch of `detectIDEs`'
    /// workspace-containment check (`ide.ts:710-735`). On a native Windows
    /// host it is always `false`, so both legs are inert.
    pub platform_wsl: bool,
    /// `process.env.APPDATA` — `jetbrains.ts:37`'s first operand.
    pub appdata: Option<String>,
    /// `process.env.LOCALAPPDATA` — `jetbrains.ts:38-39`'s first operand.
    pub localappdata: Option<String>,
}

impl IdeEnv {
    pub fn path_separator(&self) -> char {
        if self.host_windows { '\\' } else { '/' }
    }

    /// Production [`IdeEnv`] bound to the live process environment.
    ///
    /// - `terminals.terminal` mirrors `env.terminal` = `detectTerminal()`
    ///   (`src/utils/env.ts:143-242`), via [`crate::commands::detect_terminal`]
    ///   which carries the same ordered chain.
    /// - `terminals.terminal_dynamic` mirrors `envDynamic.terminal` =
    ///   `getTerminalWithJetBrainsDetection()` (`envDynamic.ts:114-129`):
    ///   the synchronous cached JetBrains walk that falls back to `'pycharm'`
    ///   when `TERMINAL_EMULATOR === 'JetBrains-JediTerm'`. The live ancestor
    ///   command scan (`detectJetBrainsIDEFromParentProcessAsync`) is async
    ///   in legacy; here the uncached fallback `'pycharm'` is what the sync
    ///   getter returns before init completes, which only affects the JetBrains
    ///   terminal predicate, not the `ide` name fallback beyond that.
    /// - `force_code_terminal` mirrors `Boolean(process.env.FORCE_CODE_TERMINAL)`
    ///   (`ide.ts:283`) — presence truthiness, not the `isEnvTruthy` allowlist.
    /// - `cwd_original` / `cwd_host` both use `std::env::current_dir()`:
    ///   legacy's `getOriginalCwd()` is `STATE.originalCwd` initialised from
    ///   the process cwd (`bootstrap/state.ts:278`, `setup.ts:273` calls
    ///   `setOriginalCwd(getCwd())` which is `process.cwd()` at startup) and
    ///   only diverges after mid-session worktree switches (via
    ///   `EnterWorktreeTool`, which the Rust CLI does not implement).
    /// - `claude_config_home_dir` mirrors `getClaudeConfigHomeDir()`
    ///   (`envUtils.ts:7-14`): `$CLAUDE_CONFIG_DIR` else `~/.doge`.
    /// - `ppid` comes from the parent pid via `get_current_parent_pid`
    ///   (`getAncestorPidsAsync(process.ppid, 10)` needs it); `pid` is
    ///   `std::process::id()`.
    pub fn from_process_env() -> Option<IdeEnv> {
        let cwd = std::env::current_dir().ok()?;
        let cwd_str = cwd.to_string_lossy().into_owned();
        let claude_config_home_dir = std::env::var("CLAUDE_CONFIG_DIR")
            .ok()
            .filter(|value| !value.is_empty())
            .map(|value| config_normalize_nfc(&value))
            .or_else(|| {
                crate::config::home_dir().map(|home| {
                    let path = home.join(".doge");
                    config_normalize_nfc(&path.to_string_lossy())
                })
            })?;
        let home_dir = crate::config::home_dir()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        let tmp_dir = std::env::temp_dir().to_string_lossy().into_owned();
        let terminals = detect_terminal_env();
        let ppid = current_parent_pid().unwrap_or(0.0);
        let pid = std::process::id() as f64;
        Some(IdeEnv {
            terminals,
            user_type_ant: std::env::var("USER_TYPE")
                .ok()
                .is_some_and(|value| value == "ant"),
            claude_code_sse_port: std::env::var("CLAUDE_CODE_SSE_PORT").ok(),
            skip_valid_check: std::env::var("CLAUDE_CODE_IDE_SKIP_VALID_CHECK").ok(),
            wsl_distro_name: std::env::var("WSL_DISTRO_NAME").ok(),
            ide_host_override: std::env::var("CLAUDE_CODE_IDE_HOST_OVERRIDE").ok(),
            skip_auto_install: std::env::var("CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL").ok(),
            userprofile: std::env::var("USERPROFILE").ok(),
            cwd_original: cwd_str.clone(),
            cwd_host: cwd_str,
            claude_config_home_dir,
            home_dir,
            tmp_dir,
            claude_code_version: env!("CARGO_PKG_VERSION").to_string(),
            ppid,
            pid,
            host_windows: cfg!(windows),
            node_platform: node_platform(),
            platform_wsl: platform_is_wsl(),
            appdata: std::env::var("APPDATA").ok(),
            localappdata: std::env::var("LOCALAPPDATA").ok(),
        })
    }
}

/// `process.platform` (`node:os`): the exact string `jetbrains.ts:41`
/// switches on. Node reports `win32` / `darwin` / `linux`; anything else
/// (freebsd, aix, — falls to legacy's empty `default` arm, so an explicit
/// `"unknown"` for non-target hosts keeps that arm reachable.
fn node_platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "unknown"
    }
}

/// `getPlatform() === 'wsl'` (`src/utils/platform.ts:11-49`): Linux plus a
/// `/proc/version` carrying `microsoft` or `wsl`. `WSL_DISTRO_NAME` is the
/// reliable process-level signal and is what `wslpath` conversion is keyed on
/// (`ide.ts:475`, `:713`); `/proc/version` is the fallback platform.ts uses
/// when that variable is absent. Both are cheap reads, and on Windows
/// `cfg!(target_os = "linux")` short-circuits before any I/O.
fn platform_is_wsl() -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    if std::env::var("WSL_DISTRO_NAME").is_ok_and(|value| !value.is_empty()) {
        return true;
    }
    std::fs::read_to_string("/proc/version")
        .map(|version| {
            let lowered = version.to_ascii_lowercase();
            lowered.contains("microsoft") || lowered.contains("wsl")
        })
        .unwrap_or(false)
}

/// `String.prototype.normalize('NFC')` — Rust has no stable NFC; delegate to
/// the same `icu_normalizer` crate `config::normalize_path_nfc` uses.
/// For the `CLAUDE_CONFIG_DIR` value (a path string from `process.env`),
/// applying NFC matches `getClaudeConfigHomeDir().normalize('NFC')`.
fn config_normalize_nfc(value: &str) -> String {
    crate::config::normalize_path_nfc(std::path::Path::new(value))
        .to_string_lossy()
        .into_owned()
}

/// `process.ppid` on the host. Windows has no `getppid`; use the
/// `GetCurrentProcess` -> `ProcessId` + parent walk via
/// `Process32First/Process32Next` (Toolhelp32), cached OnceLock per process.
/// Returns `None` when the parent cannot be determined.
fn current_parent_pid() -> Option<f64> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Option<f64>> = OnceLock::new();
    *CACHE.get_or_init(|| unsafe { windows_parent_pid() })
}

unsafe fn windows_parent_pid() -> Option<f64> {
    windows_parent_pid_impl()
}

fn windows_parent_pid_impl() -> Option<f64> {
    unsafe {
        const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
        const INVALID_HANDLE_VALUE: isize = -1;
        const MAX_PATH: usize = 260;

        #[repr(C)]
        struct ProcessEntry32 {
            dw_size: u32,
            cnt_usage: u32,
            th32_process_id: u32,
            _default_heap_id: usize,
            th32_default_heap_id: u32,
            cnt_threads: u32,
            th32_parent_process_id: u32,
            pc_pri_class_base: i32,
            dw_priority_class: i32,
            dw_flags: u32,
            sz_exe_file: [u16; MAX_PATH],
        }

        unsafe extern "system" {
            fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> isize;
            fn Process32FirstW(h_snapshot: isize, lppe: *mut ProcessEntry32) -> i32;
            fn Process32NextW(h_snapshot: isize, lppe: *mut ProcessEntry32) -> i32;
            fn CloseHandle(h_object: *mut core::ffi::c_void) -> i32;
        }

        let h_snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if h_snapshot == INVALID_HANDLE_VALUE || h_snapshot == 0 {
            return None;
        }
        // `INVALID_HANDLE_VALUE` is `-1` as `isize`; the snapshot handle is a
        // raw `HANDLE` (pointer-sized). Cast at the call site so `CloseHandle`'s
        // `*mut c_void` signature matches the earlier declaration.
        let h_snapshot_cvoid = h_snapshot as *mut core::ffi::c_void;
        let mut entry = ProcessEntry32 {
            dw_size: std::mem::size_of::<ProcessEntry32>() as u32,
            cnt_usage: 0,
            th32_process_id: 0,
            _default_heap_id: 0,
            th32_default_heap_id: 0,
            cnt_threads: 0,
            th32_parent_process_id: 0,
            pc_pri_class_base: 0,
            dw_priority_class: 0,
            dw_flags: 0,
            sz_exe_file: [0; MAX_PATH],
        };
        let me = std::process::id();
        let mut parent: Option<u32> = None;
        if Process32FirstW(h_snapshot, &mut entry) != 0 {
            loop {
                if entry.th32_process_id == me {
                    parent = Some(entry.th32_parent_process_id);
                    break;
                }
                if Process32NextW(h_snapshot, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(h_snapshot_cvoid);
        parent.map(|pid| pid as f64)
    }
}

/// `getAncestorPidsAsync(process.ppid, 10)` (`genericProcessUtils.ts:36-80`).
/// Windows walks `Win32_Process` via PowerShell; legacy's unix `ps -o ppid=` arm
/// was deleted with the non-Windows targets (round 120).
/// Legacy's 3s `execFileNoThrowWithCwd` timeout maps to `RealCommandRunner`'s
/// unbounded `Command::output()`; this port keeps the same PowerShell script but
/// the outer timeout is not enforced — detection degrades to an
/// empty ancestor list on failure rather than blocking, and the ancestry check
/// then skips the pid (same as legacy's `[]` on timeout).
pub fn ancestor_pids_from_ppid(ppid: f64, runner: &dyn CommandRunner) -> Vec<f64> {
    if !js_number_truthy(ppid) {
        return Vec::new();
    }
    let ppid_int = ppid as i64;
    let script = format!(
        "$pid = {ppid_int}\n$ancestors = @()\nfor ($i = 0; $i -lt 10; $i++) {{\n  $proc = Get-CimInstance Win32_Process -Filter \"ProcessId=$pid\" -ErrorAction SilentlyContinue\n  if (-not $proc -or -not $proc.ParentProcessId -or $proc.ParentProcessId -eq 0) {{ break }}\n  $pid = $proc.ParentProcessId\n  $ancestors += $pid\n}}\n$ancestors -join ','"
    );
    let result = runner.run("powershell.exe", &["-NoProfile", "-Command", &script], None);
    if result.code != 0 || js_trim(&result.stdout).is_empty() {
        return Vec::new();
    }
    result
        .stdout
        .trim()
        .split(',')
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.trim().parse::<f64>().ok())
        .collect()
}

/// Host `path.resolve`. `cwd` is `process.cwd()`; `drive_cwd_lookup` models
/// `process.env['=' + device]` on Windows.
pub fn host_resolve(
    args: &[&str],
    cwd: &str,
    host_windows: bool,
    drive_cwd_lookup: Option<&dyn Fn(&str) -> Option<String>>,
) -> String {
    if host_windows {
        path_win32::resolve(args, cwd, true, drive_cwd_lookup)
    } else {
        path_posix::resolve(args, cwd)
    }
}

fn host_resolve_one(path: &str, env: &IdeEnv) -> String {
    host_resolve(&[path], &env.cwd_host, env.host_windows, None)
}

// ============================================================================
// lockfile discovery / parsing
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
pub struct IdeLockfileInfo {
    /// Raw `workspaceFolders` (array-of-strings for real lockfiles; kept as a
    /// `Value` because legacy keeps whatever truthy value the JSON held).
    pub workspace_folders: Value,
    /// `parseInt(filename.replace('.lock', ''))` -- `NaN` is representable.
    pub port: f64,
    pub pid: Option<f64>,
    pub ide_name: Option<String>,
    pub use_websocket: bool,
    pub running_in_windows: bool,
    /// Raw `authToken` (legacy assigns without narrowing; JSON `null` -> None).
    pub auth_token: Option<Value>,
}

/// `getWindowsUserProfile()` -- `USERPROFILE` first, then a PowerShell
/// shell-out; failure logs and returns `None`.
pub fn get_windows_user_profile(
    env: &IdeEnv,
    runner: &dyn CommandRunner,
    debug_log: &mut dyn FnMut(&str),
) -> Option<String> {
    if let Some(profile) = &env.userprofile {
        if !profile.is_empty() {
            return Some(profile.clone());
        }
    }
    let result = runner.run(
        "powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$env:USERPROFILE",
        ],
        None,
    );
    if result.code == 0 && !js_trim(&result.stdout).is_empty() {
        return Some(js_trim(&result.stdout).to_string());
    }
    debug_log("Unable to get Windows USERPROFILE via PowerShell - IDE detection may be incomplete");
    None
}

/// `getIdeLockfilesPaths()` (`ide.ts:462-515`).
///
/// Candidate paths are never pre-checked for existence — the consumer
/// `readdir`s each and handles ENOENT (legacy comment at `ide.ts:455-461`:
/// pre-checking would double the syscalls, and on WSL `/mnt/c` access is
/// 2-10x slower).
///
/// Off WSL this is exactly one path, `getClaudeConfigHomeDir()/ide`
/// (`ide.ts:463-467`) — which is the whole story on a native Windows host.
/// On WSL legacy adds two more sources, because the IDE is a Windows process
/// writing into the Windows profile:
/// 1. `$USERPROFILE` (or the `powershell.exe` fallback, `ide.ts:440-453`)
///    run through `wslpath -u` and then `resolve(..., '.claude', 'ide')`
///    (`ide.ts:472-478`).
/// 2. A scan of `/mnt/c/Users/*` skipping the four system profiles
///    (`ide.ts:480-513`).
pub fn get_ide_lockfiles_paths(
    env: &IdeEnv,
    fs: &dyn IdeFsProbe,
    runner: &dyn CommandRunner,
    debug_log: &mut dyn FnMut(&str),
) -> Vec<String> {
    let mut paths = vec![host_join(
        &[&env.claude_config_home_dir, "ide"],
        env.host_windows,
    )];

    if !env.platform_wsl {
        return paths;
    }

    if let Some(windows_home) = get_windows_user_profile(env, runner, debug_log) {
        let converter = WindowsToWslConverter::new(env.wsl_distro_name.as_deref());
        let wsl_path = converter.to_local_path(&windows_home, runner);
        paths.push(host_resolve(
            &[&wsl_path, ".claude", "ide"],
            &env.cwd_host,
            env.host_windows,
            None,
        ));
    }

    // Construct the path based on the standard Windows WSL locations. This can
    // fail if the current user does not have "List folder contents" permission
    // on C:\Users.
    const USERS_DIR: &str = "/mnt/c/Users";
    match fs.readdir(USERS_DIR) {
        Ok(entries) => {
            for user in entries {
                // Skip files (e.g. desktop.ini) — readdir on a file path throws
                // ENOTDIR. Symlinks are kept: Windows creates junction points
                // for user profiles.
                if !user.is_directory && !user.is_symbolic_link {
                    continue;
                }
                if matches!(
                    user.name.as_str(),
                    "Public" | "Default" | "Default User" | "All Users"
                ) {
                    continue;
                }
                paths.push(host_join(
                    &[USERS_DIR, &user.name, ".claude", "ide"],
                    env.host_windows,
                ));
            }
        }
        Err(error) => {
            if is_fs_inaccessible_error(&error.code) {
                // Expected on WSL when the C: drive is not mounted or the
                // user lacks permissions (`ide.ts:505-509`).
                debug_log(&format!(
                    "WSL IDE lockfile path detection failed ({}): {}",
                    error.code, error.message
                ));
            }
        }
    }

    paths
}

/// `getSortedIdeLockfiles()` -- every `*.lock` under the candidate dirs,
/// newest mtime first (stable: equal mtimes keep discovery order).
pub fn get_sorted_ide_lockfiles(
    env: &IdeEnv,
    fs: &dyn IdeFsProbe,
    runner: &dyn CommandRunner,
    debug_log: &mut dyn FnMut(&str),
) -> Vec<String> {
    let candidate_paths = get_ide_lockfiles_paths(env, fs, runner, debug_log);
    let mut all: Vec<(String, f64)> = Vec::new();
    for dir in candidate_paths {
        let entries = match fs.readdir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                // Missing/inaccessible dirs are expected -- skip silently
                // (non-inaccessible errors log, debug channel).
                let _ = is_fs_inaccessible_error(&error.code);
                continue;
            }
        };
        let lock_entries: Vec<&DirEntryInfo> = entries
            .iter()
            .filter(|e| e.name.ends_with(".lock"))
            .collect();
        for file in lock_entries {
            let full_path = host_join(&[&dir, &file.name], env.host_windows);
            if let Ok(mtime) = fs.stat_mtime_ms(&full_path) {
                all.push((full_path, mtime));
            }
        }
    }
    all.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    all.into_iter().map(|(path, _)| path).collect()
}

/// `readIdeLockfile(path)` -- JSON or the old newline-separated format; the
/// port comes from the filename. Unreadable/malformed-without-filename
/// returns `None`.
pub fn read_ide_lockfile(
    path: &str,
    fs: &dyn IdeFsProbe,
    host_windows: bool,
) -> Option<IdeLockfileInfo> {
    let content = match fs.read_file(path) {
        Ok(content) => content,
        Err(_) => return None,
    };

    let mut workspace_folders = Value::Array(Vec::new());
    let mut pid: Option<f64> = None;
    let mut ide_name: Option<String> = None;
    let mut use_websocket = false;
    let mut running_in_windows = false;
    let mut auth_token: Option<Value> = None;

    let parse_result = serde_json::from_str::<Value>(&content);
    match parse_result {
        // `JSON.parse('null')` gives legacy a `null` whose property access
        // throws inside the inner try -- caught, old-format fallback.
        Ok(Value::Null) | Err(_) => {
            // Older format -- just a list of paths.
            workspace_folders = Value::Array(
                content
                    .split('\n')
                    .map(|line| Value::String(js_trim(line).to_string()))
                    .collect(),
            );
        }
        Ok(parsed) => {
            if let Some(folders) = parsed.get("workspaceFolders") {
                if js_truthy(folders) {
                    workspace_folders = folders.clone();
                }
            }
            if let Some(value) = parsed.get("pid") {
                if let Some(number) = value.as_f64() {
                    pid = Some(number);
                }
            }
            if let Some(value) = parsed.get("ideName") {
                if let Some(name) = value.as_str() {
                    ide_name = Some(name.to_string());
                }
            }
            use_websocket = parsed.get("transport").and_then(Value::as_str) == Some("ws");
            running_in_windows =
                parsed.get("runningInWindows").and_then(Value::as_bool) == Some(true);
            // `authToken = parsedContent.authToken` -- raw, untyped.
            auth_token = parsed
                .get("authToken")
                .filter(|value| !value.is_null())
                .cloned();
        }
    }

    // Extract the port from the filename (e.g., 12345.lock -> 12345)
    let separator = if host_windows { '\\' } else { '/' };
    let filename = path.split(separator).next_back()?;
    if filename.is_empty() {
        return None;
    }

    let port_str = filename.replacen(".lock", "", 1);
    let port = js_parse_int(&port_str);

    Some(IdeLockfileInfo {
        workspace_folders,
        port,
        pid,
        ide_name,
        use_websocket,
        running_in_windows,
        auth_token,
    })
}

/// `cleanupStaleIdeLockfiles()` -- unlink unreadable lockfiles, files whose
/// pid is not running (WSL double-checks the connection), and pid-less files
/// whose port does not answer.
pub fn cleanup_stale_ide_lockfiles(
    env: &IdeEnv,
    fs: &dyn IdeFsProbe,
    runner: &dyn CommandRunner,
    shell: &dyn ShellRunner,
    process: &dyn ProcessProbe,
    connector: &dyn TcpConnectProbe,
    debug_log: &mut dyn FnMut(&str),
) {
    let lockfiles = get_sorted_ide_lockfiles(env, fs, runner, debug_log);
    for lockfile_path in lockfiles {
        let Some(lockfile_info) = read_ide_lockfile(&lockfile_path, fs, env.host_windows) else {
            // If we can't read the lockfile, delete it
            let _ = fs.unlink(&lockfile_path);
            continue;
        };

        let host = detect_host_ip(
            lockfile_info.running_in_windows,
            lockfile_info.port,
            env,
            shell,
            connector,
        );

        let mut should_delete = false;

        if let Some(pid) = lockfile_info.pid {
            if js_number_truthy(pid) {
                // The process ID is a hard existence signal: a dead pid means the
                // lockfile is stale.
                if !process.is_running(pid) {
                    if !env.platform_wsl {
                        should_delete = true;
                    } else {
                        // `ide.ts:552-559`: pids are not reliable across the
                        // WSL boundary (the IDE is a Windows process), so WSL
                        // also requires the port to be dead before unlinking.
                        let is_responding = connector.can_connect(&host, lockfile_info.port, 500);
                        if !is_responding {
                            should_delete = true;
                        }
                    }
                }
            } else {
                // pid 0 / NaN are falsy -- fall through to the URL check
                let is_responding = connector.can_connect(&host, lockfile_info.port, 500);
                if !is_responding {
                    should_delete = true;
                }
            }
        } else {
            // No PID, check if the URL is responding
            let is_responding = connector.can_connect(&host, lockfile_info.port, 500);
            if !is_responding {
                should_delete = true;
            }
        }

        if should_delete {
            let _ = fs.unlink(&lockfile_path);
        }
    }
}

// ============================================================================
// connection / host-IP detection
// ============================================================================

/// `checkIdeConnection(host, port[, timeout])` -- `true` iff the TCP connect
/// succeeds before the timeout.
pub fn check_ide_connection(
    host: &str,
    port: f64,
    timeout_ms: u64,
    connector: &dyn TcpConnectProbe,
) -> bool {
    connector.can_connect(host, port, timeout_ms)
}

/// `^default via (\d+\.\d+\.\d+\.\d+)` extraction from `ip route` output.
pub fn parse_default_gateway(stdout: &str) -> Option<String> {
    let needle = "default via ";
    let mut search_from = 0usize;
    while let Some(idx) = stdout[search_from..].find(needle) {
        let start = search_from + idx + needle.len();
        // Four dot-separated digit groups.
        let mut pos = start;
        let bytes = stdout.as_bytes();
        let mut ok = true;
        for group in 0..4 {
            let group_start = pos;
            while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                pos += 1;
            }
            if pos == group_start {
                ok = false;
                break;
            }
            if group < 3 {
                if pos < bytes.len() && bytes[pos] == b'.' {
                    pos += 1;
                } else {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            return Some(stdout[start..pos].to_string());
        }
        search_from = start;
    }
    None
}

/// `detectHostIP(isIdeRunningInWindows, port)` (`ide.ts:1353-1390`).
///
/// Three ordered legs, in legacy's order:
/// 1. `CLAUDE_CODE_IDE_HOST_OVERRIDE` wins outright (`ide.ts:1355-1357`);
///    JS truthiness of the raw env string, so an empty value does not count.
/// 2. Anything other than WSL-with-a-Windows-IDE is `127.0.0.1`
///    (`ide.ts:1359-1361`). On a native Windows host this is the only
///    reachable answer, which is why the gateway leg is inert there.
/// 3. WSL2 + Windows IDE: the WSL2 VM cannot reach the Windows-side plugin on
///    loopback, so legacy reads the default gateway out of
///    `ip route show | grep -i default` and uses it **only if** the port
///    actually answers on it (`ide.ts:1362-1384`).
///
/// Legacy memoizes by `win:port`; the caller owns that cache.
pub fn detect_host_ip(
    is_ide_running_in_windows: bool,
    port: f64,
    env: &IdeEnv,
    shell: &dyn ShellRunner,
    connector: &dyn TcpConnectProbe,
) -> String {
    if let Some(override_host) = &env.ide_host_override {
        if !override_host.is_empty() {
            return override_host.clone();
        }
    }

    if !env.platform_wsl || !is_ide_running_in_windows {
        return "127.0.0.1".to_string();
    }

    // `execa('ip route show | grep -i default', { shell: true, reject: false })`
    let route = shell.shell("ip route show | grep -i default");
    if route.code == 0 && !route.stdout.is_empty() {
        if let Some(gateway) = parse_default_gateway(&route.stdout) {
            if check_ide_connection(&gateway, port, 500, connector) {
                return gateway;
            }
        }
    }

    "127.0.0.1".to_string()
} // ============================================================================
// detectIDEs
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
pub struct DetectedIdeInfo {
    pub url: String,
    pub name: String,
    pub workspace_folders: Value,
    pub port: f64,
    pub is_valid: bool,
    pub auth_token: Option<Value>,
    pub ide_running_in_windows: bool,
}

pub struct DetectIdesInputs<'a> {
    pub env: &'a IdeEnv,
    /// `readIdeLockfile` results in lockfile order (`None` = null entry).
    pub lockfile_infos: Vec<Option<IdeLockfileInfo>>,
    pub process: &'a dyn ProcessProbe,
    pub shell: &'a dyn ShellRunner,
    pub connector: &'a dyn TcpConnectProbe,
    /// `getAncestorPidsAsync(process.ppid, 10)` -- legacy's lazy closure calls
    /// this at most once per `detectIDEs()` invocation.
    pub ancestor_pids: &'a dyn Fn() -> Vec<f64>,
    /// Runner for the WSL `wslpath` conversion.
    pub runner: &'a dyn CommandRunner,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DetectIdesOutcome {
    pub ides: Vec<DetectedIdeInfo>,
    /// True when a JS TypeError (non-string workspace folder element) cut the
    /// scan short -- legacy's catch returns the partial list.
    pub caught_type_error: bool,
}

/// `detectIDEs(includeInvalid)`.
pub fn detect_ides(include_invalid: bool, inputs: &DetectIdesInputs<'_>) -> DetectIdesOutcome {
    let env = inputs.env;
    let mut detected_ides: Vec<DetectedIdeInfo> = Vec::new();

    // `CLAUDE_CODE_SSE_PORT` truthiness then parseInt.
    let env_port: Option<f64> = match env.claude_code_sse_port.as_deref() {
        None | Some("") => None,
        Some(raw) => Some(js_parse_int(raw)),
    };

    let cwd = env.cwd_original.clone(); // normalize('NFC') skipped (documented)
    let needs_ancestry_check = is_supported_terminal(&env.terminals);
    let mut ancestors_cache: Option<Vec<f64>> = None;
    let mut get_ancestors = || -> Vec<f64> {
        if ancestors_cache.is_none() {
            ancestors_cache = Some((inputs.ancestor_pids)());
        }
        ancestors_cache.clone().unwrap_or_default()
    };

    let caught_type_error = run_detect_ides_body(
        include_invalid,
        env,
        env_port,
        &cwd,
        needs_ancestry_check,
        &mut get_ancestors,
        inputs,
        &mut detected_ides,
    );

    // The envPort should be defined for supported IDE terminals. If there is
    // an extension with a matching envPort, then we will single that one out
    // and return it, otherwise we return all the valid ones.
    if !include_invalid && !caught_type_error {
        if let Some(env_port) = env_port {
            if js_number_truthy(env_port) {
                let matches: Vec<DetectedIdeInfo> = detected_ides
                    .iter()
                    .filter(|ide| ide.is_valid && ide.port == env_port)
                    .cloned()
                    .collect();
                if matches.len() == 1 {
                    return DetectIdesOutcome {
                        ides: matches,
                        caught_type_error: false,
                    };
                }
            }
        }
    }

    DetectIdesOutcome {
        ides: detected_ides,
        caught_type_error,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_detect_ides_body(
    include_invalid: bool,
    env: &IdeEnv,
    env_port: Option<f64>,
    cwd: &str,
    needs_ancestry_check: bool,
    get_ancestors: &mut dyn FnMut() -> Vec<f64>,
    inputs: &DetectIdesInputs<'_>,
    detected_ides: &mut Vec<DetectedIdeInfo>,
) -> bool {
    for lockfile_info in &inputs.lockfile_infos {
        let Some(lockfile_info) = lockfile_info else {
            continue;
        };

        let is_valid = if is_env_truthy(env.skip_valid_check.as_deref()) {
            true
        } else if Some(lockfile_info.port) == env_port {
            // If the port matches the environment variable, mark as valid
            // regardless of directory
            true
        } else {
            // Otherwise, check if the current working directory is within the
            // workspace folders
            let folders = match &lockfile_info.workspace_folders {
                Value::Array(items) => items,
                // `value.some is not a function` in legacy -- caught by the
                // outer try/catch, partial list returned.
                _ => return true,
            };
            let mut matched = false;
            for ide_path in folders {
                let element_falsy = match ide_path {
                    Value::Null => true,
                    Value::Bool(b) => !b,
                    // 0 is falsy; -0.0 compares equal to 0.0 here. (NaN is
                    // unrepresentable in serde_json, so it cannot occur.)
                    Value::Number(n) => n.as_f64().map(|f| f == 0.0).unwrap_or(false),
                    Value::String(s) => s.is_empty(),
                    Value::Array(_) | Value::Object(_) => false,
                };
                if element_falsy {
                    continue;
                }
                let Some(ide_path) = ide_path.as_str() else {
                    // `path.resolve` (or the string ops before it) would throw
                    // a TypeError on a non-string; legacy's catch returns the
                    // partial list.
                    return true;
                };
                if workspace_folder_matches(ide_path, lockfile_info, cwd, env, inputs) {
                    matched = true;
                    break;
                }
            }
            matched
        };

        if !is_valid && !include_invalid {
            continue;
        }

        // PID ancestry check: when running in a supported IDE's built-in
        // terminal, ensure this lockfile's IDE is actually our parent process.
        if needs_ancestry_check {
            let port_matches_env = env_port.is_some_and(|port| lockfile_info.port == port);
            if !port_matches_env {
                let pid = lockfile_info.pid.filter(|pid| js_number_truthy(*pid));
                match pid {
                    None => continue,
                    Some(pid) => {
                        if !inputs.process.is_running(pid) {
                            continue;
                        }
                        if env.ppid != pid {
                            let ancestors = get_ancestors();
                            if !ancestors.contains(&pid) {
                                continue;
                            }
                        }
                    }
                }
            }
        }

        let ide_name = match &lockfile_info.ide_name {
            Some(name) => name.clone(),
            None => {
                if is_supported_terminal(&env.terminals) {
                    to_ide_display_name(env.terminals.terminal_dynamic.as_deref(), env.host_windows)
                } else {
                    "IDE".to_string()
                }
            }
        };

        let host = detect_host_ip(
            lockfile_info.running_in_windows,
            lockfile_info.port,
            env,
            inputs.shell,
            inputs.connector,
        );
        let url = if lockfile_info.use_websocket {
            format!("ws://{}:{}", host, js_number_string(lockfile_info.port))
        } else {
            format!(
                "http://{}:{}/sse",
                host,
                js_number_string(lockfile_info.port)
            )
        };

        detected_ides.push(DetectedIdeInfo {
            url,
            name: ide_name,
            workspace_folders: lockfile_info.workspace_folders.clone(),
            port: lockfile_info.port,
            is_valid,
            auth_token: lockfile_info.auth_token.clone(),
            ide_running_in_windows: lockfile_info.running_in_windows,
        });
    }
    false
}

/// The `.some(idePath => ...)` containment predicate (`ide.ts:704-757`),
/// including the WSL distro gate + double resolution and the Windows
/// drive-letter case fold.
///
/// Legacy's two platform legs are not interchangeable:
/// - WSL (`ide.ts:710-735`): when the lockfile's IDE runs in Windows and
///   `WSL_DISTRO_NAME` is set, a UNC path naming a *different* distro fails
///   outright; otherwise the original (probably `\\wsl$\Distro\...`) path is
///   tried first and, if it does not contain the cwd, `wslpath -u` converts it
///   to the local `/mnt/...` form and *that* is tried. Skipping this leg makes
///   every Windows-IDE lockfile look invalid under WSL.
/// - Windows (`ide.ts:739-752`): only the drive letter is case-folded.
fn workspace_folder_matches(
    ide_path: &str,
    lockfile_info: &IdeLockfileInfo,
    cwd: &str,
    env: &IdeEnv,
    inputs: &DetectIdesInputs<'_>,
) -> bool {
    let separator = env.path_separator();
    let mut local_path = ide_path.to_string();

    // WSL leg (`ide.ts:710-735`).
    if env.platform_wsl && lockfile_info.running_in_windows {
        if let Some(distro) = env.wsl_distro_name.as_deref().filter(|d| !d.is_empty()) {
            if !check_wsl_distro_match(ide_path, distro) {
                return false;
            }
            let resolved_original = host_resolve_one(&local_path, env);
            if cwd == resolved_original
                || cwd.starts_with(&format!("{resolved_original}{separator}"))
            {
                return true;
            }
            let converter = WindowsToWslConverter::new(Some(distro));
            local_path = converter.to_local_path(ide_path, inputs.runner);
        }
    }

    let resolved_path = host_resolve_one(&local_path, env);

    // Windows leg (`ide.ts:739-752`): normalize the drive letter on both
    // sides before comparing. On posix hosts the fold is a no-op, matching
    // legacy's `getPlatform() === 'windows'` arm never running there.
    let (normalized_cwd, normalized_resolved_path) = if env.host_windows {
        (
            uppercase_drive_letter(cwd),
            uppercase_drive_letter(&resolved_path),
        )
    } else {
        (cwd.to_string(), resolved_path)
    };
    normalized_cwd == normalized_resolved_path
        || normalized_cwd.starts_with(&format!("{normalized_resolved_path}{separator}"))
}

/// `str.replace(/^[a-zA-Z]:/, match => match.toUpperCase())`.
fn uppercase_drive_letter(path: &str) -> String {
    let mut chars = chars_of(path);
    if chars.len() >= 2 && chars[0].is_ascii_alphabetic() && chars[1] == ':' {
        chars[0] = chars[0].to_ascii_uppercase();
        return chars.into_iter().collect();
    }
    path.to_string()
}

/// JS `String(number)` for the URL interpolation (integral floats print
/// without a `.0`; NaN prints `NaN`, which the URL then carries verbatim).
pub fn js_number_string(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if value == value.trunc() && value.abs() < 1e21 {
        return format!("{}", value as i64);
    }
    format!("{value}")
}

// ============================================================================
// findAvailableIDE
// ============================================================================

/// Models one `AbortController` (the module-global `currentIDESearch`).
#[derive(Clone, Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct IdeSearchHandle {
    aborted: std::rc::Rc<std::cell::Cell<bool>>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl IdeSearchHandle {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn abort(&self) {
        self.aborted.set(true);
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted.get()
    }
}

/// Caller-owned copy of the module-global `currentIDESearch`.
#[derive(Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct IdeSearchState {
    current: Option<IdeSearchHandle>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl IdeSearchState {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Self {
        IdeSearchState { current: None }
    }

    /// `findAvailableIDE()` -- returns the single detected IDE, or `None`
    /// after 30s or an abort. The caller provides the IO seams:
    /// `cleanup` = `cleanupStaleIdeLockfiles()`, `detect` = `detectIDEs(false)`,
    /// `scroll_draining` = `getIsScrollDraining()`, `now_ms` = `Date.now()`,
    /// and `sleep` = `sleep(ms, signal)` (legacy's abort-responsive sleep
    /// resolves early when the handle aborts).
    pub fn find_available_ide(
        &mut self,
        cleanup: &mut dyn FnMut(),
        detect: &mut dyn FnMut() -> Vec<DetectedIdeInfo>,
        scroll_draining: &dyn Fn() -> bool,
        now_ms: &dyn Fn() -> f64,
        sleep: &mut dyn FnMut(u64, &IdeSearchHandle),
    ) -> Option<DetectedIdeInfo> {
        if let Some(current) = &self.current {
            current.abort();
        }
        let handle = IdeSearchHandle::default();
        self.current = Some(handle.clone());
        let signal = handle;

        cleanup();
        let start_time = now_ms();
        while now_ms() - start_time < 30_000.0 && !signal.is_aborted() {
            // Skip iteration during scroll drain -- detectIDEs reads lockfiles
            // + shells out to ps, competing for the event loop with scroll
            // frames. Next tick after scroll settles resumes the search.
            if scroll_draining() {
                sleep(1000, &signal);
                continue;
            }
            let mut ides = detect();
            if signal.is_aborted() {
                return None;
            }
            // Return the IDE if and only if there is exactly one match,
            // otherwise the user must use /ide to select an IDE.
            if ides.len() == 1 {
                return Some(ides.remove(0));
            }
            sleep(1000, &signal);
        }
        None
    }
} // ============================================================================
// detectRunningIDEs (process scans)
// ============================================================================

/// The Windows byte-verbatim detection command.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TASKLIST_WINDOWS_DETECT_COMMAND: &str = "tasklist | findstr /I \"Code.exe Cursor.exe Windsurf.exe idea64.exe pycharm64.exe webstorm64.exe phpstorm64.exe rubymine64.exe clion64.exe goland64.exe rider64.exe datagrip64.exe appcode.exe dataspell64.exe aqua64.exe gateway64.exe fleet.exe studio64.exe\"";

/// `detectRunningIDEsImpl()` — the Windows process scan, mapping output
/// through the Windows keyword table in `Object.entries` order.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub(crate) fn detect_running_ides_impl(shell: &dyn ShellRunner) -> Vec<IdeType> {
    let mut running_ides: Vec<IdeType> = Vec::new();
    let result = shell.shell(TASKLIST_WINDOWS_DETECT_COMMAND);
    let normalized_stdout = result.stdout.to_lowercase();
    for ide in IDE_ORDER {
        for keyword in ide_config(ide).process_keywords_windows {
            if normalized_stdout.contains(&keyword.to_lowercase()) {
                running_ides.push(ide);
                break;
            }
        }
    }
    running_ides
}

/// Caller-owned copy of the module's `cachedRunningIDEs` global.
#[derive(Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct RunningIdesCache {
    cached: Option<Vec<IdeType>>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl RunningIdesCache {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Self {
        RunningIdesCache { cached: None }
    }

    /// `detectRunningIDEs()` -- fresh Windows process detection, then updates
    /// the cache.
    pub fn detect_running_ides(&mut self, shell: &dyn ShellRunner) -> Vec<IdeType> {
        let result = detect_running_ides_impl(shell);
        self.cached = Some(result.clone());
        result
    }

    /// `detectRunningIDEsCached()`.
    pub fn detect_running_ides_cached(&mut self, shell: &dyn ShellRunner) -> Vec<IdeType> {
        match &self.cached {
            Some(cached) => cached.clone(),
            None => self.detect_running_ides(shell),
        }
    }

    /// `resetDetectRunningIDEs()`.
    pub fn reset(&mut self) {
        self.cached = None;
    }
}

// ============================================================================
// VS Code command resolution / version helpers
// ============================================================================

/// `getVSCodeIDECommand(ideType)` — explicitly requests the Windows
/// `.cmd` wrapper so PowerShell resolves it through PATHEXT.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_vscode_ide_command(ide_type: &str) -> Option<String> {
    match ide_type {
        "vscode" => Some("code.cmd".to_owned()),
        "cursor" => Some("cursor.cmd".to_owned()),
        "windsurf" => Some("windsurf.cmd".to_owned()),
        _ => None,
    }
}

/// `getClaudeCodeVersion()` -- `MACRO.VERSION`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_claude_code_version(env: &IdeEnv) -> String {
    env.claude_code_version.clone()
}

/// `getInstallationEnv()` — the Windows wrapper needs no display override.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_installation_env(_env: &IdeEnv) -> Option<[(&'static str, &'static str); 1]> {
    None
}

/// `getInstalledVSCodeExtensionVersion(command)` -- parses
/// `--list-extensions --show-versions` output.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_installed_vscode_extension_version(
    command: &str,
    env: &IdeEnv,
    runner: &dyn CommandRunner,
) -> Option<String> {
    let installation_env = get_installation_env(env);
    let env_pairs: Option<&[(&str, &str)]> =
        installation_env.as_ref().map(|pairs| pairs.as_slice());
    let result = runner.run(
        command,
        &["--list-extensions", "--show-versions"],
        env_pairs,
    );
    let stdout = result.stdout;
    for line in stdout.split('\n') {
        let mut parts = line.split('@');
        let extension_id = parts.next().unwrap_or("");
        let version = parts.next();
        if extension_id == "anthropic.claude-code" {
            if let Some(version) = version {
                if !version.is_empty() {
                    return Some(version.to_string());
                }
            }
        }
    }
    None
}

/// `isCursorInstalled()`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_cursor_installed(runner: &dyn CommandRunner) -> bool {
    runner.run("cursor", &["--version"], None).code == 0
}

/// `isWindsurfInstalled()`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_windsurf_installed(runner: &dyn CommandRunner) -> bool {
    runner.run("windsurf", &["--version"], None).code == 0
}

/// `isVSCodeInstalled()`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_vscode_installed(runner: &dyn CommandRunner) -> bool {
    let result = runner.run("code", &["--help"], None);
    // Check if the output indicates this is actually Visual Studio Code
    result.code == 0 && result.stdout.contains("Visual Studio Code")
} // ============================================================================
// extension install flows
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct IdeExtensionInstallationStatus {
    pub installed: bool,
    pub error: Option<String>,
    pub installed_version: Option<String>,
    pub ide_type: String,
}

/// The `getGlobalConfig()` / `saveGlobalConfig()` pair used by
/// `maybeInstallIDEExtension` (legacy: set `diffTool: 'auto'` when unset).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait IdeConfigBridge {
    /// `getGlobalConfig().diffTool` (raw value; JS truthiness decides).
    fn diff_tool(&self) -> Option<Value>;
    /// `saveGlobalConfig(current => ({ ...current, diffTool: 'auto' }))`.
    fn save_diff_tool_auto(&mut self);
}

/// `maybeInstallIDEExtension(ideType)` -- always returns a status; records
/// the `tengu_ext_installed` / `tengu_ext_install_error` event names through
/// `events`.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn maybe_install_ide_extension(
    ide_type: &str,
    env: &IdeEnv,
    runner: &dyn CommandRunner,
    fs: &dyn IdeFsProbe,
    http: &dyn HttpGetter,
    sleeper: &dyn Sleeper,
    now_ms: f64,
    config: &mut dyn IdeConfigBridge,
    events: &mut dyn FnMut(&str),
) -> IdeExtensionInstallationStatus {
    match install_ide_extension(ide_type, env, runner, fs, http, sleeper, now_ms) {
        Ok(installed_version) => {
            events("tengu_ext_installed");
            // Set diff tool config to auto if it has not been set already
            let diff_tool_set = config.diff_tool().map(|v| js_truthy(&v)).unwrap_or(false);
            if !diff_tool_set {
                config.save_diff_tool_auto();
            }
            IdeExtensionInstallationStatus {
                installed: true,
                error: None,
                installed_version,
                ide_type: ide_type.to_string(),
            }
        }
        Err(error_message) => {
            events("tengu_ext_install_error");
            IdeExtensionInstallationStatus {
                installed: false,
                error: Some(error_message),
                installed_version: None,
                ide_type: ide_type.to_string(),
            }
        }
    }
}

/// `installIDEExtension(ideType)` -- `Ok(None)` = the legacy `null` return
/// (no automatic installation), `Err(message)` = the thrown error's message.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn install_ide_extension(
    ide_type: &str,
    env: &IdeEnv,
    runner: &dyn CommandRunner,
    fs: &dyn IdeFsProbe,
    http: &dyn HttpGetter,
    sleeper: &dyn Sleeper,
    now_ms: f64,
) -> Result<Option<String>, String> {
    if is_vscode_ide(Some(ide_type)) {
        let command = get_vscode_ide_command(ide_type);

        if let Some(command) = command {
            if env.user_type_ant {
                return install_from_artifactory(&command, env, runner, fs, http, sleeper, now_ms)
                    .map(Some);
            }
            let mut version = get_installed_vscode_extension_version(&command, env, runner);
            // If it's not installed or the version is older than the one we
            // have bundled,
            let needs_install = match &version {
                None => true,
                Some(current) => semver_lt(current, &get_claude_code_version(env))
                    .map_err(|error| error.to_string())?,
            };
            if needs_install {
                // `code` may crash when invoked too quickly in succession
                sleeper.sleep_ms(500);
                let installation_env = get_installation_env(env);
                let env_pairs: Option<&[(&str, &str)]> =
                    installation_env.as_ref().map(|pairs| pairs.as_slice());
                let result = runner.run(
                    &command,
                    &["--force", "--install-extension", "anthropic.claude-code"],
                    env_pairs,
                );
                if result.code != 0 {
                    return Err(format!(
                        "{}: {} {}",
                        result.code, result.error, result.stderr
                    ));
                }
                version = Some(get_claude_code_version(env));
            }
            return Ok(version);
        }
    }
    // No automatic installation for JetBrains IDEs as it is not supported in
    // native builds. We show a prominent notice for them to download from the
    // marketplace instead.
    Ok(None)
}

/// `installFromArtifactory(command)` -- ANT-only internal flow. `Err` carries
/// the legacy thrown error's message exactly.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn install_from_artifactory(
    command: &str,
    env: &IdeEnv,
    runner: &dyn CommandRunner,
    fs: &dyn IdeFsProbe,
    http: &dyn HttpGetter,
    sleeper: &dyn Sleeper,
    now_ms: f64,
) -> Result<String, String> {
    // Read auth token from ~/.npmrc
    let npmrc_path = host_join(&[&env.home_dir, ".npmrc"], env.host_windows);
    let npmrc_content = match fs.read_file(&npmrc_path) {
        Ok(content) => content,
        Err(error) => {
            // `${error}` on a Node fs error: `Error: <message>`.
            return Err(format!(
                "Failed to read npm authentication: Error: {}",
                error.message
            ));
        }
    };

    let token_prefix = "//artifactory.infra.ant.dev/artifactory/api/npm/npm-all/:_authToken=";
    let mut auth_token: Option<String> = None;
    for line in npmrc_content.split('\n') {
        if let Some(idx) = line.find(token_prefix) {
            // `(.+)`: at least one character, ending at the first line
            // terminator.
            let tail = &line[idx + token_prefix.len()..];
            let capture: String = tail
                .chars()
                .take_while(|c| !matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
                .collect();
            if !capture.is_empty() {
                auth_token = Some(js_trim(&capture).to_string());
                break;
            }
        }
    }

    let Some(auth_token) = auth_token.filter(|token| valid_artifactory_token(token)) else {
        return Err("No artifactory auth token found in ~/.npmrc".to_string());
    };

    // Fetch the version from artifactory
    let version_url = "https://artifactory.infra.ant.dev/artifactory/armorcode-claude-code-internal/claude-vscode-releases/stable";
    let version = match http.get_text(version_url, &auth_token) {
        Ok(data) => js_trim(&data).to_string(),
        Err(error) => return Err(map_artifactory_fetch_error(&error)),
    };
    if version.is_empty() {
        return Err("No version found in artifactory response".to_string());
    }
    if !valid_artifactory_version(&version) {
        return Err("Invalid version returned by artifactory".to_string());
    }

    // Download the .vsix file from artifactory
    let vsix_url = format!(
        "https://artifactory.infra.ant.dev/artifactory/armorcode-claude-code-internal/claude-vscode-releases/{version}/claude-code.vsix"
    );
    let temp_vsix_path = host_join(
        &[
            &env.tmp_dir,
            &format!("claude-code-{version}-{}.vsix", js_number_string(now_ms)),
        ],
        env.host_windows,
    );

    let result = (|| -> Result<String, String> {
        if let Err(error) = http.get_to_file(&vsix_url, &auth_token, &temp_vsix_path) {
            return Err(map_artifactory_fetch_error(&error));
        }

        // Install the .vsix file; add delay to prevent code command crashes
        sleeper.sleep_ms(500);

        let installation_env = get_installation_env(env);
        let env_pairs: Option<&[(&str, &str)]> =
            installation_env.as_ref().map(|pairs| pairs.as_slice());
        let result = runner.run(
            command,
            &["--force", "--install-extension", &temp_vsix_path],
            env_pairs,
        );

        if result.code != 0 {
            return Err(format!(
                "{}: {} {}",
                result.code, result.error, result.stderr
            ));
        }

        Ok(version.clone())
    })();

    // finally -- clean up the temporary file (errors ignored)
    let _ = fs.unlink(&temp_vsix_path);

    result
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn valid_artifactory_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 16 * 1024 && !token.chars().any(char::is_control)
}

/// The version becomes both a URL path segment and part of a temp filename.
/// Keep it to the semver/tag alphabet so it cannot traverse either.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn valid_artifactory_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 128
        && !version.contains("..")
        && !version.starts_with('.')
        && !version.ends_with('.')
        && version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'+'))
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn map_artifactory_fetch_error(error: &HttpError) -> String {
    if error.is_axios {
        format!(
            "Failed to fetch extension version from artifactory: {}",
            error.message
        )
    } else {
        error.message.clone()
    }
}

/// `isIDEExtensionInstalled(ideType)`. `jetbrains_installed` is the caller's
/// `isJetBrainsPluginInstalledCached` (a full plugin scan).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_ide_extension_installed(
    ide_type: &str,
    env: &IdeEnv,
    runner: &dyn CommandRunner,
    _fs: &dyn IdeFsProbe,
    jetbrains_installed: &dyn Fn(&str) -> bool,
) -> bool {
    if is_vscode_ide(Some(ide_type)) {
        if let Some(command) = get_vscode_ide_command(ide_type) {
            let installation_env = get_installation_env(env);
            let env_pairs: Option<&[(&str, &str)]> =
                installation_env.as_ref().map(|pairs| pairs.as_slice());
            let result = runner.run(&command, &["--list-extensions"], env_pairs);
            // `result.stdout?.includes(EXTENSION_ID)` -- an empty stdout is
            // falsy and skips the check.
            if !result.stdout.is_empty() && result.stdout.contains(extension_id(env)) {
                return true;
            }
        }
    } else if is_jetbrains_ide(Some(ide_type)) {
        return jetbrains_installed(ide_type);
    }
    false
}

/// The module-load-time `EXTENSION_ID` constant.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn extension_id(env: &IdeEnv) -> &'static str {
    if env.user_type_ant {
        "anthropic.claude-code-internal"
    } else {
        "anthropic.claude-code"
    }
} // ============================================================================
// MCP-client helpers (`MCPServerConnection` views)
// ============================================================================

/// Minimal view of `MCPServerConnection` (`src/services/mcp/types.ts`) -- the
/// fields the helpers here read: `name`, `type === 'connected'`, and the
/// `config` discriminator with its `ideName`.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum McpClientConfigView {
    /// `type: 'sse-ide'` (carries `ideName`).
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    SseIde { ide_name: Option<String> },
    /// `type: 'ws-ide'` (carries `ideName`).
    WsIde { ide_name: Option<String> },
    /// Any other config type (legacy's `getIdeClientName` falls through to the
    /// terminal-derived name).
    Other,
}

#[derive(Debug, Clone, PartialEq)]
pub struct McpClientView {
    pub name: String,
    /// `client.type === 'connected'`.
    pub is_connected: bool,
    /// `client.config` (`None` = `undefined`).
    pub config: Option<McpClientConfigView>,
}

/// `client => client.type === 'connected' && client.name === 'ide'`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn is_connected_ide_client(client: &McpClientView) -> bool {
    client.is_connected && client.name == "ide"
}

/// `hasAccessToIDEExtensionDiffFeature(mcpClients)`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn has_access_to_ide_extension_diff_feature(clients: &[McpClientView]) -> bool {
    clients.iter().any(is_connected_ide_client)
}

/// `getConnectedIdeClient(mcpClients)` -- first connected client named `ide`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_connected_ide_client(clients: Option<&[McpClientView]>) -> Option<&McpClientView> {
    let clients = clients?;
    clients
        .iter()
        .find(|client| is_connected_ide_client(client))
}

/// `getIdeClientName(ideClient)`. An sse-ide/ws-ide config returns its
/// `ideName` (which legacy may hold as `undefined` -> `None`); anything else
/// falls back to the supported-terminal display name, then `null`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_ide_client_name(
    ide_client: Option<&McpClientView>,
    terminals: &TerminalsEnv,
    host_windows: bool,
) -> Option<String> {
    match ide_client.and_then(|client| client.config.as_ref()) {
        Some(McpClientConfigView::SseIde { ide_name })
        | Some(McpClientConfigView::WsIde { ide_name }) => ide_name.clone(),
        _ => {
            if is_supported_terminal(terminals) {
                Some(to_ide_display_name(
                    terminals.terminal_dynamic.as_deref(),
                    host_windows,
                ))
            } else {
                None
            }
        }
    }
}

/// `getConnectedIdeName(mcpClients)` -- the connected `ide` client's name via
/// [`get_ide_client_name`].
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_connected_ide_name(
    clients: &[McpClientView],
    terminals: &TerminalsEnv,
    host_windows: bool,
) -> Option<String> {
    let ide_client = clients
        .iter()
        .find(|client| is_connected_ide_client(client));
    get_ide_client_name(ide_client, terminals, host_windows)
}

/// `maybeNotifyIDEConnected(client)` -- returns the `(method, params)` pair
/// the caller sends as the JSON-RPC notification (`params.pid` is
/// `process.pid`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn ide_connected_notification(pid: i64) -> (&'static str, Value) {
    ("ide_connected", serde_json::json!({ "pid": pid }))
}

/// `callIdeRpc(method, params, ideClient)` (`src/services/mcp/client.js`).
pub trait IdeRpc {
    /// Errors are the transport error text; `close_open_diffs` swallows them.
    fn call_ide_rpc(
        &mut self,
        method: &str,
        params: Value,
        client: &McpClientView,
    ) -> Result<Value, String>;
}

/// `closeOpenDiffs(ideClient)` -- always `closeAllDiffTabs` with `{}`; the
/// legacy `catch (_)` swallows every error.
pub fn close_open_diffs(rpc: &mut dyn IdeRpc, client: &McpClientView) {
    let _ = rpc.call_ide_rpc(
        "closeAllDiffTabs",
        Value::Object(Default::default()),
        client,
    );
}

// ============================================================================
// initializeIdeIntegration (the synchronous decision half)
// ============================================================================

/// Which install branch `initializeIdeIntegration` takes for the selected
/// IDE. `None` covers "no IDE type" and unknown strings (legacy enters no
/// arm).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum IdeInstallBranch {
    Vscode,
    Jetbrains,
    None,
}

/// `if (ideType)` then `isVSCodeIde` / `isJetBrainsIde`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn ide_install_branch(ide_type: Option<&str>) -> IdeInstallBranch {
    match ide_type {
        None => IdeInstallBranch::None,
        Some("") => IdeInstallBranch::None,
        Some(name) if is_vscode_ide(Some(name)) => IdeInstallBranch::Vscode,
        Some(name) if is_jetbrains_ide(Some(name)) => IdeInstallBranch::Jetbrains,
        Some(_) => IdeInstallBranch::None,
    }
}

/// `getGlobalConfig().autoInstallIdeExtension ?? true`, gated by
/// `!isEnvTruthy(process.env.CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL)`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn should_auto_install_extension(
    skip_auto_install_env: Option<&str>,
    auto_install_setting: Option<bool>,
) -> bool {
    !is_env_truthy(skip_auto_install_env) && auto_install_setting.unwrap_or(true)
}

/// `ideToInstallExtension ?? getTerminalIdeType()` (nullish fallback: an
/// empty explicit value is kept, as in legacy).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn select_install_ide_type(explicit: Option<&str>, terminals: &TerminalsEnv) -> Option<String> {
    match explicit {
        Some(value) => Some(value.to_string()),
        None => get_terminal_ide_type(terminals),
    }
}

/// The `.catch(...)` mapping in the VSCode branch:
/// `error.message || 'Installation failed'` with the nulled fields.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn install_status_from_error(
    message: Option<&str>,
    ide_type: &str,
) -> IdeExtensionInstallationStatus {
    let error = match message {
        Some(message) if !message.is_empty() => message.to_string(),
        _ => "Installation failed".to_string(),
    };
    IdeExtensionInstallationStatus {
        installed: false,
        error: Some(error),
        installed_version: None,
        ide_type: ide_type.to_string(),
    }
}

/// One callback invocation of `initializeIdeIntegration`'s async tail, in
/// the order the legacy source performs it. Legacy's promise interleaving is
/// scheduler-dependent; this sequence is the literal statement order.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum IdeIntegrationAction {
    /// `onInstallationComplete(status)`.
    InstallationComplete(IdeExtensionInstallationStatus),
    /// `void findAvailableIDE().then(onIdeDetected)` (the second search).
    SearchAgain,
    /// `onShowIdeOnboarding()`.
    ShowOnboarding,
}

/// The VSCode branch after `maybeInstallIDEExtension` settles: complete ->
/// (if installed) search again -> (if newly installed and the onboarding
/// dialog was never shown) show onboarding.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn vscode_install_followups(
    is_already_installed: bool,
    status: &IdeExtensionInstallationStatus,
    onboarding_shown: bool,
) -> Vec<IdeIntegrationAction> {
    let mut actions = vec![IdeIntegrationAction::InstallationComplete(status.clone())];
    if status.installed {
        actions.push(IdeIntegrationAction::SearchAgain);
    }
    if !is_already_installed && status.installed && !onboarding_shown {
        actions.push(IdeIntegrationAction::ShowOnboarding);
    }
    actions
}

/// The JetBrains branch after `isIDEExtensionInstalled`: onboarding only when
/// the plugin is installed and the dialog was never shown.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn jetbrains_install_followups(
    installed: bool,
    onboarding_shown: bool,
) -> Vec<IdeIntegrationAction> {
    if installed && !onboarding_shown {
        vec![IdeIntegrationAction::ShowOnboarding]
    } else {
        Vec::new()
    }
}

// ============================================================================
// Background-poll decision (`useIDEStatusIndicator` / `initializeIdeIntegration`
// without a transport)
// ============================================================================
//
// Legacy has two non-slash IDE-detection sites:
//
// 1. `initializeIdeIntegration` (`src/utils/ide.ts:1288`) — called once from
//    `src/hooks/useIDEIntegration.tsx:54` inside a `useEffect`. It does:
//    `void findAvailableIDE().then(onIdeDetected)` (30s poll, `ide.ts:626`),
//    and on success `addIde` writes `dynamicMcpConfig.ide` with
//    `type: "ws-ide" | "sse-ide"` (`useIDEIntegration.tsx:43-50`). The
//    auto-connect gate (`autoConnectIde || autoConnectIdeFlag ||
//    isSupportedTerminal() || CLAUDE_CODE_SSE_PORT || ideToInstallExtension
//    || CLAUDE_CODE_AUTO_CONNECT_IDE`, minus the falsy override) decides
//    whether the detected IDE is ever connected.
// 2. `useIDEStatusIndicator` (`src/hooks/notifs/useIDEStatusIndicator.tsx:167`)
//    — NOT a periodic poll. It arms one `setTimeout(3000)`; when it fires,
//    `_temp2` runs `detectIDEs(true)` once and, if `infos[0]?.name` exists and
//    the hint was never shown, bumps `ideHintShownCount` and posts the
//    `ide-status-hint` notification with `jsx: /ide for {name}`. The whole
//    effect is skipped when `getIsRemoteMode()`, when
//    `isSupportedTerminal() || ideStatus !== null || showJetBrainsInfo`, or
//    after `MAX_IDE_HINT_SHOW_COUNT` (5) hints.
//
// Rust cannot wire either site end-to-end today: `--ide` is deliberately
// undeclared (`rust/cli_args.rs:607`, pinned by
// `tests/cli_fixture.rs::four_unported_legacy_flags_fail_in_the_parser_not_silently`)
// because the TUI has no IDE connection-status source: `rust/mcp.rs` connects
// the `sse-ide`/`ws-ide` entry at startup (`connect_startup_servers_with_ide`),
// but no TUI state observes the connection. A background poll that detects an
// IDE and cannot connect it would produce a hint the user can
// only discharge through `/ide`, which is exactly the slash-only path that
// already exists (`rust/slash.rs:339` -> `commands::ide_text` ->
// `discover_ide_locks`).
//
// Decision (Round 12 Lane 4, re-checked r149): detection stays slash-only.
// The decision below is the pure gate a TUI hint would consult; it is
// total and fail-closed, and the tests pin that the TUI loop does NOT call it
// (see `rust/tty.rs` — no `ide` call in `run_tui`).

/// The one-shot hint gate of `useIDEStatusIndicator` (`_temp2`), as a pure
/// function of the inputs the effect reads. `RemoteMode` is
/// `getIsRemoteMode()`; `supported_terminal` is `isSupportedTerminal()`;
/// `ide_status` is `useIdeConnectionStatus(mcpClients).status` (`null` when
/// no IDE connection object exists); `show_jetbrains_info` is the effect's
/// local; `hint_shown_count` is `getGlobalConfig().ideHintShownCount ?? 0`.
/// Returns `true` iff legacy would arm the 3s `setTimeout` AND the timeout
/// would post `ide-status-hint` — i.e. detection is allowed to run at all.
/// The `max` is `MAX_IDE_HINT_SHOW_COUNT` (5).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn should_probe_ide_for_hint(
    remote_mode: bool,
    supported_terminal: bool,
    ide_status: Option<&str>,
    show_jetbrains_info: bool,
    hint_shown_count: u32,
) -> bool {
    if remote_mode {
        return false;
    }
    if supported_terminal || ide_status.is_some() || show_jetbrains_info {
        return false;
    }
    hint_shown_count < 5
}

/// The second half of `_temp2`: legacy posts the hint iff `infos[0]?.name`
/// is truthy and the ref was not already set in this mount. Returns the name
/// to display, or `None` when no hint is posted. An empty name is falsy in
/// JS, so it suppresses the hint the same way a missing first entry does.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn ide_hint_name(first: Option<&str>, already_shown: bool) -> Option<String> {
    if already_shown {
        return None;
    }
    match first {
        Some(name) if !name.is_empty() => Some(name.to_owned()),
        _ => None,
    }
}

// ============================================================================
// Startup auto-connect gate (`useIDEIntegration` `autoConnectEnabled`)
// ============================================================================

/// Inputs to [`should_auto_connect_ide`].
///
/// - `auto_connect_ide_setting` is `getGlobalConfig().autoConnectIde`
///   (`useIDEIntegration.tsx:33`). Rust has no live `getGlobalConfig` for this
///   key (config.rs has `load_global_config` for `~/.claudex/config.json`,
///   but no `autoConnectIde` consumer exists yet — see the note on `is_global`
///   config keys at `config.rs:5749` where `autoConnectIde` is listed but
///   unread). The caller passes `false` until a persisted-config reader for
///   that key lands; the `AUTO_CONNECT_IDE` env and `--ide` flag carry the
///   startup wiring for this lane.
/// - `auto_connect_ide_flag` is `--ide` / `autoConnectIdeFlag`
///   (`src/main.tsx:3082` -> `useIDEIntegration.tsx:33`).
/// - `supported_terminal` is `isSupportedTerminal()` over [`IdeEnv::terminals`].
/// - `claude_code_sse_port` is the raw `process.env.CLAUDE_CODE_SSE_PORT`
///   string — legacy's `||` arm is JS truthiness of the raw string, not
///   `parseInt` validity, so the gate checks `!is_empty` here.
/// - `ide_to_install` is `ideToInstallExtension` (`useIDEIntegration.tsx:33`,
///   set only by `/ide`'s `onInstallIDEExtension` callback in
///   `src/commands/ide/ide.tsx:479-480`, which does not exist in Rust). At
///   startup it is always `None`; the field is threaded so the gate matches
///   legacy's shape for when the slash command lands.
/// - `auto_connect_env` is the raw `CLAUDE_CODE_AUTO_CONNECT_IDE` string; both
///   `isEnvTruthy` and `isEnvDefinedFalsy` are evaluated over it per
///   `envUtils.ts:32-47`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoConnectIdeInputs<'a> {
    pub auto_connect_ide_setting: bool,
    pub auto_connect_ide_flag: bool,
    pub supported_terminal: bool,
    pub claude_code_sse_port: Option<&'a str>,
    pub ide_to_install: Option<&'a str>,
    pub auto_connect_env: Option<&'a str>,
}

/// The `autoConnectEnabled` gate of `useIDEIntegration.tsx:33`:
///
/// ```text
/// (globalConfig.autoConnectIde || autoConnectIdeFlag ||
///  isSupportedTerminal() || process.env.CLAUDE_CODE_SSE_PORT ||
///  ideToInstallExtension || isEnvTruthy(process.env.CLAUDE_CODE_AUTO_CONNECT_IDE))
/// && !isEnvDefinedFalsy(process.env.CLAUDE_CODE_AUTO_CONNECT_IDE)
/// ```
///
/// Legacy's `||` operands are JS truthiness: `autoConnectIde`/`autoConnectIdeFlag`
/// are booleans, `process.env.CLAUDE_CODE_SSE_PORT` is the raw string
/// (any non-empty string is truthy, including `"0"`), `ideToInstallExtension`
/// is `IdeType | null` (never empty string at the call site — set only from
/// `detectRunningIDEs()[i]` in `ide.tsx:476-480` which are non-empty keys).
pub fn should_auto_connect_ide(inputs: &AutoConnectIdeInputs<'_>) -> bool {
    let affirm = inputs.auto_connect_ide_setting
        || inputs.auto_connect_ide_flag
        || inputs.supported_terminal
        || inputs
            .claude_code_sse_port
            .is_some_and(|raw| !raw.is_empty())
        || inputs.ide_to_install.is_some()
        || is_env_truthy(inputs.auto_connect_env);
    affirm && !is_env_defined_falsy(inputs.auto_connect_env)
}

/// Production binding of [`should_auto_connect_ide`]: reads the process env
/// for the gate inputs and the `--ide` flag. `auto_connect_ide_setting`
/// (the persisted global config key) is `false` — see the note on
/// [`AutoConnectIdeInputs`]; no `getGlobalConfig().autoConnectIde` reader
/// exists in Rust.
pub fn should_auto_connect_ide_from_env(auto_connect_ide_flag: bool) -> bool {
    // `isSupportedTerminal()` over the same `detectTerminal()` +
    // `TERMINAL_EMULATOR` chain `IdeEnv::from_process_env` uses, so the gate
    // and detection agree on what "running in an IDE's terminal" means.
    // Legacy memoises `isSupportedTerminal` per process; the redundancy here
    // is only when the env mutates mid-process.
    let terminals = detect_terminal_env();
    let sse_port = std::env::var("CLAUDE_CODE_SSE_PORT").ok();
    let auto_connect_env = std::env::var("CLAUDE_CODE_AUTO_CONNECT_IDE").ok();
    let inputs = AutoConnectIdeInputs {
        auto_connect_ide_setting: false,
        auto_connect_ide_flag,
        supported_terminal: is_supported_terminal(&terminals),
        claude_code_sse_port: sse_port.as_deref(),
        ide_to_install: None,
        auto_connect_env: auto_connect_env.as_deref(),
    };
    should_auto_connect_ide(&inputs)
}

/// Production `detectIDEs(false)` + `cleanupStaleIdeLockfiles()` —
/// the `findAvailableIDE()` body without the 30s poll loop or the scroll-
/// drain skip (`ide.ts:626-657`). Both call sites are one-shot detection:
/// [`find_available_ide_once`] returns the single IDE only when exactly one
/// is detected (legacy's `ides.length === 1` rule), else `None` (the user
/// must use `/ide` to select).
pub fn find_available_ide_once() -> Option<DetectedIdeInfo> {
    let env = IdeEnv::from_process_env()?;
    let fs = RealIdeFs;
    let runner = RealCommandRunner;
    let shell = RealShellRunner;
    let process = RealProcessProbe;
    let connector = RealTcpConnectProbe;
    let mut debug_log = |_: &str| {};
    cleanup_stale_ide_lockfiles(
        &env,
        &fs,
        &runner,
        &shell,
        &process,
        &connector,
        &mut debug_log,
    );
    let lockfiles = get_sorted_ide_lockfiles(&env, &fs, &runner, &mut debug_log);
    let lockfile_infos: Vec<Option<IdeLockfileInfo>> = lockfiles
        .iter()
        .map(|path| read_ide_lockfile(path, &fs, env.host_windows))
        .collect();
    let ancestor_fn = || ancestor_pids_from_ppid(env.ppid, &runner);
    let inputs = DetectIdesInputs {
        env: &env,
        lockfile_infos,
        process: &process,
        shell: &shell,
        connector: &connector,
        ancestor_pids: &ancestor_fn,
        runner: &runner,
    };
    let outcome = detect_ides(false, &inputs);
    // `findAvailableIDE` returns the IDE iff exactly one match
    // (`ide.ts:651-653`); zero or multiple means "use /ide to select".
    if outcome.ides.len() == 1 {
        outcome.ides.into_iter().next()
    } else {
        None
    }
}

/// `initializeIdeIntegration` startup injection (`ide.ts:1288-1297`) …
/// `addIde`'s `dynamicMcpConfig.ide` write (`useIDEIntegration.tsx:43-50`).
/// Pure over a detected [`DetectedIdeInfo`] and the lockfile's transport flag —
/// the caller owns detection ([`find_available_ide_once`]) and the gate
/// ([`should_auto_connect_ide`]). Returns the `ides` entry type name
/// (`"ws-ide"` / `"sse-ide"`) and the `authToken` lifted off the detected
/// info's `auth_token` (string facts only).
///
/// The mapping mirrors legacy exactly:
/// ```ts
/// type: ide.url.startsWith("ws:") ? "ws-ide" : "sse-ide"  // 44
/// url: ide.url            // 45
/// ideName: ide.name       // 46
/// authToken: ide.authToken // 47
/// ideRunningInWindows: ide.ideRunningInWindows // 48
/// ```
/// `ide.authToken` is `DetectedIDEInfo.authToken` (`ide.ts:98`), which
/// `detectIDEs` carries from the lockfile's `authToken` field verbatim
/// (`readIdeLockfile` keeps the raw JSON value, `ide.ts:79`). The dynamic
/// entry is `scope: "dynamic"` in legacy — that field is a `ScopedMcpServerConfig`
/// concern, not transport, and the Rust entry carries no `scope` field.
pub fn add_ide_dynamic_config(detected: &DetectedIdeInfo) -> (IdeDynamicConfig, Option<String>) {
    let transport = if detected.url.starts_with("ws:") {
        "ws-ide"
    } else {
        "sse-ide"
    };
    let auth_token = detected
        .auth_token
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .filter(|token| valid_ide_auth_token(token))
        .map(str::to_owned);
    // Legacy passes `ide.authToken` straight through as `authToken?: string`. In
    // practice lockfiles carry a string, but legacy never narrows — a non-string
    // token would be written into the dynamic config and then handed to
    // `X-Claude-Code-Ide-Authorization` at connect time. Here `WsIdeConfig.auth_token`
    // is `Option<String>`, so only strings thread through; a non-string token
    // degrades to `None` (no wire header), matching the lossy JSON `auth_token`
    // the lockfile parser already preserves (`read_ide_lockfile` keeps the raw
    // `Value`, but the wire field cannot hold it).
    (
        IdeDynamicConfig {
            transport,
            url: detected.url.clone(),
            ide_name: detected.name.clone(),
            ide_running_in_windows: Some(detected.ide_running_in_windows),
        },
        auth_token,
    )
}

/// Lockfiles are writable by the same desktop user but are still input to an
/// HTTP header. Accept only a bounded, single-line token; a control character
/// here would otherwise reach the MCP transport as header-injection material.
fn valid_ide_auth_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 16 * 1024 && !token.chars().any(char::is_control)
}

/// The transport-bearing half of legacy's `dynamicMcpConfig.ide` entry
/// (`useIDEIntegration.tsx:43-50`) — `type`, `url`, `ideName`,
/// `ideRunningInWindows`. `authToken` is returned separately by
/// [`add_ide_dynamic_config`] because only the `ws-ide` arm carries it on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeDynamicConfig {
    pub transport: &'static str,
    pub url: String,
    pub ide_name: String,
    pub ide_running_in_windows: Option<bool>,
}

/// Convert a detected IDE + dynamic config into the Rust
/// [`crate::mcp::McpServerEntry`] named `ide` (legacy's `dynamicMcpConfig.ide`).
pub fn ide_entry_from_detected(detected: &DetectedIdeInfo) -> crate::mcp::McpServerEntry {
    let (config, auth_token) = add_ide_dynamic_config(detected);
    match config.transport {
        "ws-ide" => crate::mcp::McpServerEntry::WsIde(crate::mcp::WsIdeServerConfig {
            name: "ide".to_owned(),
            transport: crate::mcp::WsIdeConfig {
                url: config.url,
                ide_name: config.ide_name,
                auth_token,
                ide_running_in_windows: config.ide_running_in_windows,
            },
        }),
        _ => crate::mcp::McpServerEntry::SseIde(crate::mcp::SseIdeServerConfig {
            name: "ide".to_owned(),
            transport: crate::mcp::SseIdeConfig {
                url: config.url,
                ide_name: config.ide_name,
                ide_running_in_windows: config.ide_running_in_windows,
            },
        }),
    }
}

// ============================================================================
// tests
// ============================================================================

// ============================================================================
// IDE MCP callers: selection context, diagnostics subscription, diff open
// ============================================================================
//
// These are the three consumers the legacy client helpers exist for. All of
// them go through [`IdeRpc`], legacy's `callIdeRpc` -> `callMCPTool`
// (`src/services/mcp/client.ts:2110-2119`, `:3023-3165`), which answers the
// call's `content` blocks. [`RegistryIdeRpc`] is the production binding over the
// live registry: it calls the IDE's NATIVE tool name, because legacy's
// `callMCPTool` addresses the client directly and the model-facing
// `mcp__ide__` allowlist (`ALLOWED_IDE_TOOLS`, `client.ts:564`) only filters
// what is advertised -- `openDiff`, `close_tab` and `closeAllDiffTabs` are
// callable but never listed.

use crate::lsp_diagnostics::{Diagnostic, DiagnosticFile};
use std::collections::HashMap;

/// A zero-based IDE selection point (`useIdeSelection.ts:11-14`).
#[derive(Debug, Clone, Copy, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SelectionPoint {
    pub line: f64,
    pub character: f64,
}

/// The selection half of a `selection_changed` notification
/// (`useIdeSelection.ts:16-23`). `selection` is `None` for the
/// `selection: null` spelling legacy sends when only `text` changed.
#[derive(Debug, Clone, PartialEq, Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SelectionData {
    pub selection: Option<(SelectionPoint, SelectionPoint)>,
    pub text: Option<String>,
    pub file_path: Option<String>,
}

/// `IDESelection` (`useIdeSelection.ts:25-30`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct IdeSelection {
    pub line_count: f64,
    pub line_start: Option<f64>,
    pub text: Option<String>,
    pub file_path: Option<String>,
}

/// `selectionChangeHandler` + the schema-gated notification body
/// (`useIdeSelection.ts:88-147`).
///
/// Only a notification WITH `selection.start`/`selection.end` updates the
/// selection: the `selection: null` branch calls the same handler, which
/// returns early for a missing range. That means an empty selection never
/// clears the previous one -- legacy leaves the stale selection in place, and
/// this reproduces it rather than "fixing" it.
pub fn parse_selection_changed(params: &Value) -> Option<IdeSelection> {
    let selection = params.get("selection")?;
    let start = selection.get("start")?;
    let end = selection.get("end")?;
    let start_line = start.get("line")?.as_f64()?;
    start.get("character")?.as_f64()?;
    let end_line = end.get("line")?.as_f64()?;
    let end_character = end.get("character")?.as_f64()?;
    // `start.character` presence is part of the schema; the value is not read.
    let mut line_count = end_line - start_line + 1.0;
    // "If on the first character of the line, do not count the line as being
    // selected." (`useIdeSelection.ts:97-99`).
    if end_character == 0.0 {
        line_count -= 1.0;
    }
    Some(IdeSelection {
        line_count,
        line_start: Some(start_line),
        text: string_field(params, "text"),
        file_path: string_field(params, "filePath"),
    })
}

/// [`parse_selection_changed`] over either the raw `params` object or a whole
/// JSON-RPC notification (`{"method":"selection_changed","params":{…}}`).
pub fn selection_from_notification(value: &Value) -> Option<IdeSelection> {
    match value.get("params") {
        Some(params) => parse_selection_changed(params),
        None => parse_selection_changed(value),
    }
}

fn string_field(value: &Value, name: &str) -> Option<String> {
    value.get(name).and_then(Value::as_str).map(str::to_owned)
}

impl IdeSelection {
    /// `lineStart + lineCount - 1` (`attachments.ts:1635`). `None` when the
    /// selection has no start (legacy's `lineStart === undefined` guard).
    pub fn line_end(&self) -> Option<f64> {
        self.line_start.map(|start| start + self.line_count - 1.0)
    }
}

/// `getSelectedLinesFromIDE` (`attachments.ts:1612-1646`). The gates, in
/// legacy's order: a connected IDE name, a defined `lineStart`, truthy `text`,
/// a truthy `filePath`, then the read-deny rule.
///
/// `is_read_denied` is the caller's `isFileReadDenied(filePath, — `; the caller
/// already owns the permission context, so this stays a pure builder.
pub fn selected_lines_attachment(
    selection: &IdeSelection,
    ide_name: Option<&str>,
    is_read_denied: bool,
    cwd: &std::path::Path,
    host_windows: bool,
) -> Option<crate::attachments::Attachment> {
    let ide_name = ide_name.filter(|name| !name.is_empty())?;
    let line_start = selection.line_start?;
    let text = selection.text.as_deref().filter(|text| !text.is_empty())?;
    let file_path = selection
        .file_path
        .as_deref()
        .filter(|path| !path.is_empty())?;
    if is_read_denied {
        return None;
    }
    Some(crate::attachments::Attachment::SelectedLinesInIde {
        ide_name: ide_name.to_owned(),
        line_start: line_start as u64,
        line_end: selection.line_end()? as u64,
        filename: file_path.to_owned(),
        content: text.to_owned(),
        display_path: crate::attachments::display_path(
            cwd,
            std::path::Path::new(file_path),
            host_windows,
        ),
    })
}

/// `getOpenedFileFromIDE` (`attachments.ts:1862-1893`): an opened file with no
/// selection text, and a path the read rules allow.
///
/// The producer's `getNestedMemoryAttachmentsForFile` prefix is owned by
/// `instruction_context` in this port (nested memory has its own producer and
/// dedup state), so this returns only the `opened_file_in_ide` arm. Legacy's
/// `ideSelection.text` truthiness is reproduced: `""` does not suppress it.
pub fn opened_file_attachment(
    selection: &IdeSelection,
    is_read_denied: bool,
) -> Option<crate::attachments::Attachment> {
    let file_path = selection
        .file_path
        .as_deref()
        .filter(|path| !path.is_empty())?;
    if selection
        .text
        .as_deref()
        .is_some_and(|text| !text.is_empty())
    {
        return None;
    }
    if is_read_denied {
        return None;
    }
    Some(crate::attachments::Attachment::OpenedFileInIde {
        filename: file_path.to_owned(),
    })
}

/// The two `mainThreadAttachments` producers in legacy's order
/// (`attachments.ts:944-949`): `ide_selection` then `ide_opened_file`.
pub fn main_thread_ide_attachments(
    selection: &IdeSelection,
    ide_name: Option<&str>,
    is_read_denied: bool,
    cwd: &std::path::Path,
    host_windows: bool,
) -> Vec<crate::attachments::Attachment> {
    let mut attachments = Vec::new();
    if let Some(attachment) =
        selected_lines_attachment(selection, ide_name, is_read_denied, cwd, host_windows)
    {
        attachments.push(attachment);
    }
    if let Some(attachment) = opened_file_attachment(selection, is_read_denied) {
        attachments.push(attachment);
    }
    attachments
}

/// `normalizeFileUri` + `normalizePathForComparison`
/// (`diagnosticTracking.ts:89-107`): strip the protocol prefix, then normalize.
fn normalize_ide_file_uri(uri: &str, host_windows: bool) -> String {
    let mut normalized = uri;
    for prefix in ["file://", "_claude_fs_right:", "_claude_fs_left:"] {
        if let Some(rest) = uri.strip_prefix(prefix) {
            normalized = rest;
            break;
        }
    }
    crate::fs_operations::normalize_path_for_comparison(normalized, host_windows)
}

/// `parseDiagnosticResult` (`diagnosticTracking.ts:313-324`): the RPC's
/// `content` array carries one text block whose text is JSON.
pub fn parse_diagnostic_result(result: &Value) -> Vec<DiagnosticFile> {
    let Some(blocks) = result.as_array() else {
        return Vec::new();
    };
    let Some(text) = blocks
        .iter()
        .find(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .and_then(|block| block.get("text"))
        .and_then(Value::as_str)
    else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<DiagnosticFile>>(text).unwrap_or_default()
}

/// The IDE half of `DiagnosticTrackingService` (`diagnosticTracking.ts`):
/// the baseline map, the right-file preference, and the deliver-then-update
/// transition of `getNewDiagnostics`.
///
/// Not carried: the singleton/`initialize`/`shutdown` lifecycle. The session is
/// created only when an IDE client is connected and is reset per query (see
/// [`IdeDiagnosticSession::handle_query_start`]), which is what legacy's
/// `initialize`/`reset` pair does.
#[derive(Debug, Default, Clone)]
pub struct IdeDiagnosticTracker {
    baseline: HashMap<String, Vec<Diagnostic>>,
    right_file_diagnostics_state: HashMap<String, Vec<Diagnostic>>,
    last_processed_timestamps: HashMap<String, f64>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl IdeDiagnosticTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// `reset` (`diagnosticTracking.ts:87-91`).
    pub fn reset(&mut self) {
        self.baseline.clear();
        self.right_file_diagnostics_state.clear();
        self.last_processed_timestamps.clear();
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn baseline_len(&self) -> usize {
        self.baseline.len()
    }

    pub fn has_baseline(&self, file_path: &str, host_windows: bool) -> bool {
        self.baseline
            .contains_key(&normalize_ide_file_uri(file_path, host_windows))
    }

    /// `ensureFileOpened` (`diagnosticTracking.ts:111-135`): the `openFile`
    /// RPC, verbatim including the selection fields. Failures are logged-only in
    /// legacy (`catch (error) { logError(error) }`), so this reports nothing.
    pub fn ensure_file_opened(&self, rpc: &mut dyn IdeRpc, client: &McpClientView, file_uri: &str) {
        let _ = rpc.call_ide_rpc(
            "openFile",
            serde_json::json!({
                "filePath": file_uri,
                "preview": false,
                "startText": "",
                "endText": "",
                "selectToEndOfLine": false,
                "makeFrontmost": false,
            }),
            client,
        );
    }

    /// `beforeFileEdited` (`diagnosticTracking.ts:141-190`): snapshot the file's
    /// diagnostics (or an empty baseline when the RPC fails or returns no file).
    /// A URI mismatch is a logged error in legacy and records NOTHING, which is
    /// the branch that keeps a mismatched file from suppressing real
    /// diagnostics later.
    pub fn before_file_edited(
        &mut self,
        rpc: &mut dyn IdeRpc,
        client: &McpClientView,
        file_path: &str,
        now_ms: f64,
        host_windows: bool,
    ) {
        let timestamp = now_ms;
        let result = match rpc.call_ide_rpc(
            "getDiagnostics",
            serde_json::json!({ "uri": format!("file://{file_path}") }),
            client,
        ) {
            Ok(result) => result,
            Err(_) => return,
        };
        let key = normalize_ide_file_uri(file_path, host_windows);
        let files = parse_diagnostic_result(&result);
        match files.first() {
            Some(file) => {
                if normalize_ide_file_uri(&file.uri, host_windows)
                    != normalize_ide_file_uri(file_path, host_windows)
                {
                    return;
                }
                self.baseline.insert(key.clone(), file.diagnostics.clone());
            }
            None => {
                self.baseline.insert(key.clone(), Vec::new());
            }
        }
        self.last_processed_timestamps.insert(key, timestamp);
    }

    /// `getNewDiagnostics` (`diagnosticTracking.ts:195-301`).
    pub fn get_new_diagnostics(
        &mut self,
        rpc: &mut dyn IdeRpc,
        client: &McpClientView,
        host_windows: bool,
    ) -> Vec<DiagnosticFile> {
        let result = match rpc.call_ide_rpc("getDiagnostics", serde_json::json!({}), client) {
            Ok(result) => result,
            Err(_) => return Vec::new(),
        };
        let all_files = parse_diagnostic_result(&result);
        let with_baselines = |uri: &str| {
            self.baseline
                .contains_key(&normalize_ide_file_uri(uri, host_windows))
        };
        let mut right_files: HashMap<String, DiagnosticFile> = HashMap::new();
        for file in all_files
            .iter()
            .filter(|file| with_baselines(&file.uri))
            .filter(|file| file.uri.starts_with("_claude_fs_right:"))
        {
            right_files.insert(
                normalize_ide_file_uri(&file.uri, host_windows),
                file.clone(),
            );
        }
        let mut diagnosed_files = Vec::new();
        // Baseline updates are applied after the loops: `with_baselines` holds
        // an immutable borrow of `self.baseline` for the iterator's lifetime, so
        // mutating it inside the loop body would not borrow-check (E0502).
        let mut updated_baselines: Vec<(String, Vec<Diagnostic>)> = Vec::new();
        for file in all_files
            .iter()
            .filter(|file| with_baselines(&file.uri))
            .filter(|file| file.uri.starts_with("file://"))
        {
            let key = normalize_ide_file_uri(&file.uri, host_windows);
            let baseline = self.baseline.get(&key).cloned().unwrap_or_default();
            let mut file_to_use = file.clone();
            if let Some(right) = right_files.get(&key) {
                let previous = self.right_file_diagnostics_state.get(&key);
                if previous.is_none()
                    || previous.is_some_and(|previous| {
                        !diagnostic_arrays_equal(previous, &right.diagnostics)
                    })
                {
                    file_to_use = right.clone();
                }
                self.right_file_diagnostics_state
                    .insert(key.clone(), right.diagnostics.clone());
            }
            let new_diagnostics: Vec<Diagnostic> = file_to_use
                .diagnostics
                .iter()
                .filter(|diagnostic| !baseline.contains(diagnostic))
                .cloned()
                .collect();
            if !new_diagnostics.is_empty() {
                diagnosed_files.push(DiagnosticFile {
                    uri: file.uri.clone(),
                    diagnostics: new_diagnostics,
                });
            }
            self.baseline.contains_key(&key);
            updated_baselines.push((key, file_to_use.diagnostics.clone()));
        }
        for (key, diagnostics) in updated_baselines {
            self.baseline.insert(key, diagnostics);
        }
        diagnosed_files
    }
}

fn diagnostic_arrays_equal(a: &[Diagnostic], b: &[Diagnostic]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().all(|diagnostic| b.contains(diagnostic))
        && b.iter().all(|diagnostic| a.contains(diagnostic))
}

/// `openDiff`'s request (`useDiffInIDE.ts:285-293`). The WSL path conversion is
/// the caller's (`WindowsToWSLConverter`); this carries whatever paths it
/// computed, exactly as legacy passes `ideOldPath` for both sides.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct OpenDiffRequest {
    pub old_file_path: String,
    pub new_file_path: String,
    pub new_file_contents: String,
    pub tab_name: String,
}

impl OpenDiffRequest {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn params(&self) -> Value {
        serde_json::json!({
            "old_file_path": self.old_file_path,
            "new_file_path": self.new_file_path,
            "new_file_contents": self.new_file_contents,
            "tab_name": self.tab_name,
        })
    }
}

/// `isSaveMessage` / `isClosedMessage` / `isRejectedMessage`
/// (`useDiffInIDE.ts:340-377`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum OpenDiffOutcome {
    /// `FILE_SAVED` followed by the saved contents.
    FileSaved(String),
    /// `TAB_CLOSED`.
    TabClosed,
    /// `DIFF_REJECTED` (the user reverted).
    Rejected,
}

/// `showDiffInIDE`'s RPC half (`useDiffInIDE.ts:260-330`). Any shape other than
/// the three markers is legacy's `throw new Error('Not accepted')`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn open_diff(
    rpc: &mut dyn IdeRpc,
    client: &McpClientView,
    request: &OpenDiffRequest,
) -> Result<OpenDiffOutcome, String> {
    let result = rpc.call_ide_rpc("openDiff", request.params(), client)?;
    let data = match result {
        Value::Array(items) => items,
        other => vec![other],
    };
    let first_text = data
        .first()
        .and_then(|block| block.get("text"))
        .and_then(Value::as_str);
    match first_text {
        Some("FILE_SAVED") => data
            .get(1)
            .and_then(|block| block.get("text"))
            .and_then(Value::as_str)
            .map(|contents| OpenDiffOutcome::FileSaved(contents.to_owned()))
            .ok_or_else(|| "Not accepted".to_owned()),
        Some("TAB_CLOSED") => Ok(OpenDiffOutcome::TabClosed),
        Some("DIFF_REJECTED") => Ok(OpenDiffOutcome::Rejected),
        _ => Err("Not accepted".to_owned()),
    }
}

/// `closeTabInIDE` (`useDiffInIDE.ts:330-347`): `close_tab` with
/// `{tab_name}`, every error swallowed (cleanup must not throw).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn close_ide_tab(rpc: &mut dyn IdeRpc, client: &McpClientView, tab_name: &str) {
    let _ = rpc.call_ide_rpc(
        "close_tab",
        serde_json::json!({ "tab_name": tab_name }),
        client,
    );
}

// ----------------------------------------------------------------------------
// Production bindings
// ----------------------------------------------------------------------------

/// `callIdeRpc` over the live registry, addressing the server's NATIVE tool.
///
/// The registry's advertised-tool path ([`crate::mcp::McpRegistry::call`])
/// cannot reach `openDiff`/`close_tab`/`closeAllDiffTabs`: legacy hides every
/// `mcp__ide__` tool except `executeCode`/`getDiagnostics` from the model
/// (`client.ts:564-568`), yet the RPC helpers call the client directly.
/// [`crate::mcp::McpRegistry::call_server_tool`] is that direct door.
pub struct RegistryIdeRpc<'a> {
    registry: &'a mut crate::mcp::McpRegistry,
    server: &'a str,
}

impl<'a> RegistryIdeRpc<'a> {
    pub fn new(registry: &'a mut crate::mcp::McpRegistry, server: &'a str) -> Self {
        Self { registry, server }
    }
}

impl IdeRpc for RegistryIdeRpc<'_> {
    fn call_ide_rpc(
        &mut self,
        method: &str,
        params: Value,
        _client: &McpClientView,
    ) -> Result<Value, String> {
        self.registry
            .call_server_tool("ide-rpc", self.server, method, params)
            .map(|result| result.content)
            .map_err(|error| error.to_string())
    }
}

/// The connected IDE client view legacy's helpers pass around.
pub fn ide_client_view(name: &str) -> McpClientView {
    McpClientView {
        name: name.to_owned(),
        is_connected: true,
        config: None,
    }
}

/// The live `DiagnosticTrackingService` for one IDE server: owns the tracker and
/// borrows the registry on each call, so it can live on the tool registry and be
/// drained from the attachment pipeline.
pub struct IdeDiagnosticSession {
    registry: std::sync::Arc<std::sync::Mutex<crate::mcp::McpRegistry>>,
    server: String,
    client: McpClientView,
    tracker: IdeDiagnosticTracker,
    host_windows: bool,
}

impl IdeDiagnosticSession {
    pub fn new(
        registry: std::sync::Arc<std::sync::Mutex<crate::mcp::McpRegistry>>,
        server: &str,
        host_windows: bool,
    ) -> Self {
        Self {
            registry,
            server: server.to_owned(),
            client: ide_client_view(server),
            tracker: IdeDiagnosticTracker::new(),
            host_windows,
        }
    }

    /// `handleQueryStart` (`diagnosticTracking.ts:330-346`) with the client
    /// already resolved at construction: each new query resets the tracking.
    /// Legacy initializes on the first query; the session only exists once a
    /// client is connected, so there is no "uninitialized" arm to model.
    pub fn handle_query_start(&mut self) {
        self.tracker.reset();
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn ensure_file_opened(&mut self, file_uri: &str) {
        let mut registry = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut rpc = RegistryIdeRpc::new(&mut *registry, &self.server);
        self.tracker
            .ensure_file_opened(&mut rpc, &self.client, file_uri);
    }

    pub fn before_file_edited(&mut self, file_path: &str, now_ms: f64) {
        let mut registry = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut rpc = RegistryIdeRpc::new(&mut *registry, &self.server);
        self.tracker.before_file_edited(
            &mut rpc,
            &self.client,
            file_path,
            now_ms,
            self.host_windows,
        );
    }

    pub fn take_new_diagnostics(&mut self) -> Vec<DiagnosticFile> {
        let mut registry = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut rpc = RegistryIdeRpc::new(&mut *registry, &self.server);
        self.tracker
            .get_new_diagnostics(&mut rpc, &self.client, self.host_windows)
    }
}

/// The gate-first half of `initializeIdeIntegration` (`ide.ts:1288-1297`):
/// `should_auto_connect_ide` decides whether the caller's connect closure -- the
/// thing that opens a socket -- is reached at all.
///
/// `connect` is where a caller binds/connects once the gate is open; with the
/// gate closed it must not run. `Err` is the closure's transport failure.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn open_ide_session<T>(
    inputs: &AutoConnectIdeInputs<'_>,
    connect: impl FnOnce() -> Result<T, String>,
) -> Result<Option<T>, String> {
    if !should_auto_connect_ide(inputs) {
        return Ok(None);
    }
    connect().map(Some)
}

/// Production binding of [`open_ide_session`]: the env gate then the caller's
/// detection/connect closure. With the gate closed the closure is never called,
/// so no IDE socket is opened (legacy's `addIde` returns before
/// `setDynamicMcpConfig` writes the `ide` entry, which is what causes the
/// startup MCP loop to connect it).
pub fn open_ide_session_from_env<T>(
    auto_connect_ide_flag: bool,
    detect: impl FnOnce() -> Option<T>,
) -> Option<T> {
    if !should_auto_connect_ide_from_env(auto_connect_ide_flag) {
        return None;
    }
    detect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    use std::collections::HashMap;

    // ------------------------------------------------------------------
    // fakes
    // ------------------------------------------------------------------

    #[derive(Default)]
    pub(super) struct FakeRunner {
        calls: RefCell<Vec<(String, Vec<String>)>>,
        by_program: RefCell<HashMap<String, ExecResult>>,
    }

    impl FakeRunner {
        fn with(map: &[(&str, ExecResult)]) -> Self {
            let runner = FakeRunner::default();
            for (program, result) in map {
                runner
                    .by_program
                    .borrow_mut()
                    .insert((*program).to_string(), result.clone());
            }
            runner
        }

        fn call_count(&self) -> usize {
            self.calls.borrow().len()
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, program: &str, args: &[&str], _env: Option<&[(&str, &str)]>) -> ExecResult {
            self.calls.borrow_mut().push((
                program.to_string(),
                args.iter().map(|a| a.to_string()).collect(),
            ));
            self.by_program
                .borrow()
                .get(program)
                .cloned()
                .unwrap_or_else(|| ExecResult::fail(1, ""))
        }
    }

    #[derive(Default)]
    pub(super) struct FakeShell {
        calls: RefCell<Vec<String>>,
        by_script: RefCell<HashMap<String, ExecResult>>,
    }

    impl FakeShell {
        fn with(map: &[(&str, ExecResult)]) -> Self {
            let shell = FakeShell::default();
            for (script, result) in map {
                shell
                    .by_script
                    .borrow_mut()
                    .insert((*script).to_string(), result.clone());
            }
            shell
        }
    }

    impl ShellRunner for FakeShell {
        fn shell(&self, script: &str) -> ExecResult {
            self.calls.borrow_mut().push(script.to_string());
            self.by_script
                .borrow()
                .get(script)
                .cloned()
                .unwrap_or_else(|| ExecResult::fail(1, ""))
        }
    }

    #[derive(Default)]
    pub(super) struct FakeFs {
        dirs: RefCell<HashMap<String, Vec<DirEntryInfo>>>,
        files: RefCell<HashMap<String, String>>,
        mtimes: RefCell<HashMap<String, f64>>,
        unlinked: RefCell<Vec<String>>,
    }

    impl FakeFs {
        fn dir(&self, path: &str, entries: &[(&str, bool, bool)]) {
            self.dirs.borrow_mut().insert(
                path.to_string(),
                entries
                    .iter()
                    .map(|(name, is_dir, is_link)| DirEntryInfo {
                        name: (*name).to_string(),
                        is_directory: *is_dir,
                        is_symbolic_link: *is_link,
                    })
                    .collect(),
            );
        }

        fn file(&self, path: &str, content: &str) {
            self.files
                .borrow_mut()
                .insert(path.to_string(), content.to_string());
        }
    }

    impl IdeFsProbe for FakeFs {
        fn readdir(&self, path: &str) -> Result<Vec<DirEntryInfo>, FsError> {
            self.dirs
                .borrow()
                .get(path)
                .cloned()
                .ok_or_else(|| FsError::new("ENOENT", "no such directory"))
        }

        fn stat_mtime_ms(&self, path: &str) -> Result<f64, FsError> {
            self.mtimes
                .borrow()
                .get(path)
                .copied()
                .ok_or_else(|| FsError::new("ENOENT", "no such file"))
        }

        fn read_file(&self, path: &str) -> Result<String, FsError> {
            self.files
                .borrow()
                .get(path)
                .cloned()
                .ok_or_else(|| FsError::new("ENOENT", "no such file"))
        }

        fn unlink(&self, path: &str) -> Result<(), FsError> {
            self.unlinked.borrow_mut().push(path.to_string());
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeProcess {
        running: Vec<f64>,
    }

    impl ProcessProbe for FakeProcess {
        fn is_running(&self, pid: f64) -> bool {
            self.running.contains(&pid)
        }
    }

    #[derive(Default)]
    pub(super) struct FakeTcp {
        open: Vec<(String, f64)>,
        calls: RefCell<Vec<(String, f64, u64)>>,
    }

    impl TcpConnectProbe for FakeTcp {
        fn can_connect(&self, host: &str, port: f64, timeout_ms: u64) -> bool {
            self.calls
                .borrow_mut()
                .push((host.to_string(), port, timeout_ms));
            self.open.iter().any(|(h, p)| h == host && *p == port)
        }
    }

    #[derive(Default)]
    struct FakeSleeper {
        sleeps: RefCell<Vec<u64>>,
    }

    impl Sleeper for FakeSleeper {
        fn sleep_ms(&self, ms: u64) {
            self.sleeps.borrow_mut().push(ms);
        }
    }

    #[derive(Default)]
    struct FakeHttp {
        text: RefCell<HashMap<String, Result<String, HttpError>>>,
        downloads: RefCell<Vec<String>>,
    }

    impl HttpGetter for FakeHttp {
        fn get_text(&self, url: &str, _bearer: &str) -> Result<String, HttpError> {
            self.text.borrow().get(url).cloned().unwrap_or_else(|| {
                Err(HttpError {
                    is_axios: true,
                    message: "no route".into(),
                })
            })
        }

        fn get_to_file(&self, url: &str, _bearer: &str, _dest: &str) -> Result<(), HttpError> {
            self.downloads.borrow_mut().push(url.to_string());
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeConfig {
        diff_tool: Option<Value>,
        saved: RefCell<bool>,
    }

    impl IdeConfigBridge for FakeConfig {
        fn diff_tool(&self) -> Option<Value> {
            self.diff_tool.clone()
        }

        fn save_diff_tool_auto(&mut self) {
            *self.saved.borrow_mut() = true;
        }
    }

    #[derive(Default)]
    struct FakeRpc {
        calls: RefCell<Vec<(String, Value)>>,
        result: Option<Result<Value, String>>,
    }

    impl IdeRpc for FakeRpc {
        fn call_ide_rpc(
            &mut self,
            method: &str,
            params: Value,
            _client: &McpClientView,
        ) -> Result<Value, String> {
            self.calls.borrow_mut().push((method.to_string(), params));
            self.result.clone().unwrap_or(Ok(Value::Null))
        }
    }

    pub(super) fn win_env() -> IdeEnv {
        IdeEnv {
            terminals: TerminalsEnv::default(),
            user_type_ant: false,
            claude_code_sse_port: None,
            skip_valid_check: None,
            wsl_distro_name: None,
            ide_host_override: None,
            skip_auto_install: None,
            userprofile: None,
            cwd_original: "C:\\work".to_string(),
            cwd_host: "C:\\work".to_string(),
            claude_config_home_dir: "C:\\home\\.doge".to_string(),
            home_dir: "C:\\home".to_string(),
            tmp_dir: "C:\\tmp".to_string(),
            claude_code_version: "1.0.0".to_string(),
            ppid: 100.0,
            pid: 200.0,
            host_windows: true,
            // A native Windows host, which is what `win_env` describes: the
            // JetBrains switch reads `win32` and the WSL legs stay inert.
            node_platform: "win32",
            platform_wsl: false,
            appdata: None,
            localappdata: None,
        }
    }

    fn lockfile(port: f64, folders: Value) -> Option<IdeLockfileInfo> {
        Some(IdeLockfileInfo {
            workspace_folders: folders,
            port,
            pid: None,
            ide_name: None,
            use_websocket: false,
            running_in_windows: false,
            auth_token: None,
        })
    }

    // ------------------------------------------------------------------
    // JS helpers
    // ------------------------------------------------------------------

    #[test]
    fn js_trim_uses_the_ecma_whitespace_set() {
        assert_eq!(js_trim("\u{feff}x\u{00a0}"), "x");
        assert_eq!(js_trim("\t\r\n x \u{2028}"), "x");
        assert_eq!(js_trim(""), "");
        assert_eq!(js_trim("\u{feff}"), "");
        // U+0085 is NOT in the JS set: it must survive.
        assert_eq!(js_trim("\u{85}y"), "\u{85}y");
    }

    #[test]
    fn js_parse_int_matches_parse_int_semantics() {
        assert_eq!(js_parse_int("12345"), 12345.0);
        assert_eq!(js_parse_int("  +42px"), 42.0);
        assert_eq!(js_parse_int("-7"), -7.0);
        assert_eq!(js_parse_int("0x1F"), 31.0);
        assert_eq!(js_parse_int("0Xf"), 15.0);
        assert_eq!(js_parse_int("08"), 8.0);
        assert_eq!(js_parse_int("12.9"), 12.0);
        assert_eq!(js_parse_int("1e3"), 1.0);
        assert!(js_parse_int("abc").is_nan());
        assert!(js_parse_int("").is_nan());
        assert!(js_parse_int("   ").is_nan());
        assert!(js_parse_int("+").is_nan());
        // Arabic-Indic digits are not ASCII digits to parseInt.
        assert!(js_parse_int("\u{661}\u{662}").is_nan());
    }

    #[test]
    fn lodash_capitalize_lowercases_the_rest() {
        assert_eq!(lodash_capitalize("FOO"), "Foo");
        assert_eq!(lodash_capitalize("code"), "Code");
        assert_eq!(lodash_capitalize(""), "");
        assert_eq!(lodash_capitalize("GitKraken"), "Gitkraken");
        assert_eq!(lodash_capitalize("\u{c9}COLE"), "\u{c9}cole");
    }

    #[test]
    fn js_number_string_drops_integral_decimal_and_prints_nan() {
        assert_eq!(js_number_string(12345.0), "12345");
        assert_eq!(js_number_string(0.0), "0");
        assert_eq!(js_number_string(-0.0), "0");
        assert_eq!(js_number_string(f64::NAN), "NaN");
        assert_eq!(js_number_string(f64::INFINITY), "Infinity");
        assert_eq!(js_number_string(1.5), "1.5");
    }

    #[test]
    fn js_truthy_matches_ecmascript_toboolean() {
        assert!(!js_truthy(&Value::Null));
        assert!(!js_truthy(&json!(false)));
        assert!(!js_truthy(&json!(0)));
        assert!(!js_truthy(&json!("")));
        assert!(js_truthy(&json!([])));
        assert!(js_truthy(&json!({})));
        assert!(js_truthy(&json!("0")));
        assert!(js_truthy(&json!(-1)));
    }

    #[test]
    fn is_env_truthy_follows_the_legacy_list() {
        assert!(is_env_truthy(Some("1")));
        assert!(is_env_truthy(Some(" TRUE ")));
        assert!(is_env_truthy(Some("yes")));
        assert!(is_env_truthy(Some("On")));
        assert!(!is_env_truthy(Some("0")));
        assert!(!is_env_truthy(Some("no")));
        assert!(!is_env_truthy(Some("")));
        assert!(!is_env_truthy(None));
    }

    #[test]
    fn is_env_defined_falsy_follows_the_legacy_list() {
        // `src/utils/envUtils.ts:39-47` — `{0,false,no,off}` after
        // `lowercase().trim()`; `undefined` and `""` are NOT falsy, which is
        // why the AUTO_CONNECT_IDE veto cannot be `!is_env_truthy`.
        assert!(is_env_defined_falsy(Some("0")));
        assert!(is_env_defined_falsy(Some(" OFF ")));
        assert!(is_env_defined_falsy(Some("No")));
        assert!(is_env_defined_falsy(Some("FALSE")));
        assert!(!is_env_defined_falsy(Some("1")));
        assert!(!is_env_defined_falsy(Some("true")));
        assert!(!is_env_defined_falsy(Some("maybe")));
        assert!(!is_env_defined_falsy(Some("")));
        assert!(!is_env_defined_falsy(None));
    }

    #[test]
    fn should_auto_connect_ide_matches_the_legacy_gate() {
        // `useIDEIntegration.tsx:33` — the falsy veto wins over ANY affirm.
        let base = AutoConnectIdeInputs {
            auto_connect_ide_setting: false,
            auto_connect_ide_flag: true,
            supported_terminal: false,
            claude_code_sse_port: None,
            ide_to_install: None,
            auto_connect_env: Some("0"),
        };
        assert!(!should_auto_connect_ide(&base), "veto beats the flag");
        // Every affirm arm independently forces the gate open.
        let no_veto = AutoConnectIdeInputs {
            auto_connect_env: None,
            ..base
        };
        assert!(should_auto_connect_ide(&no_veto));
        let empty_env = AutoConnectIdeInputs {
            auto_connect_env: Some(""),
            ..base
        };
        assert!(should_auto_connect_ide(&empty_env), "empty is not a veto");
        let via_setting = AutoConnectIdeInputs {
            auto_connect_ide_flag: false,
            auto_connect_ide_setting: true,
            auto_connect_env: None,
            ..base
        };
        assert!(should_auto_connect_ide(&via_setting));
        let via_terminal = AutoConnectIdeInputs {
            auto_connect_ide_flag: false,
            supported_terminal: true,
            auto_connect_env: None,
            ..base
        };
        assert!(should_auto_connect_ide(&via_terminal));
        // `process.env.CLAUDE_CODE_SSE_PORT` arm: raw-string JS truthiness —
        // even `"0"` affirms (unlike `isEnvTruthy`).
        let via_sse_port = AutoConnectIdeInputs {
            auto_connect_ide_flag: false,
            claude_code_sse_port: Some("0"),
            auto_connect_env: None,
            ..base
        };
        assert!(should_auto_connect_ide(&via_sse_port));
        let empty_sse_port = AutoConnectIdeInputs {
            auto_connect_ide_flag: false,
            claude_code_sse_port: Some(""),
            auto_connect_env: None,
            ..base
        };
        assert!(
            !should_auto_connect_ide(&empty_sse_port),
            "empty string is falsy"
        );
        let via_install = AutoConnectIdeInputs {
            auto_connect_ide_flag: false,
            ide_to_install: Some("vscode"),
            auto_connect_env: None,
            ..base
        };
        assert!(should_auto_connect_ide(&via_install));
        let via_env_truthy = AutoConnectIdeInputs {
            auto_connect_ide_flag: false,
            auto_connect_env: Some("yes"),
            ..base
        };
        assert!(should_auto_connect_ide(&via_env_truthy));
        // No arm, no veto, no connect.
        let none = AutoConnectIdeInputs {
            auto_connect_ide_flag: false,
            auto_connect_env: None,
            ..base
        };
        assert!(!should_auto_connect_ide(&none));
        // A truthy AUTO_CONNECT_IDE with a falsy veto spelling is impossible:
        // "0"/"false"/"no"/"off" are never isEnvTruthy. `OFF` vetoes even
        // the truthy arms.
        let vetoed_by_env = AutoConnectIdeInputs {
            auto_connect_env: Some("OFF"),
            ..base
        };
        assert!(!should_auto_connect_ide(&vetoed_by_env));
    }

    #[test]
    fn add_ide_dynamic_config_matches_legacy_add_ide() {
        // `useIDEIntegration.tsx:43-50`: `type` from `url.startsWith("ws:")`.
        let ws = DetectedIdeInfo {
            url: "ws://127.0.0.1:5000".into(),
            name: "VS Code".into(),
            workspace_folders: json!([]),
            port: 5000.0,
            is_valid: true,
            auth_token: Some(json!("tok")),
            ide_running_in_windows: false,
        };
        let (config, token) = add_ide_dynamic_config(&ws);
        assert_eq!(config.transport, "ws-ide");
        assert_eq!(config.url, "ws://127.0.0.1:5000");
        assert_eq!(config.ide_name, "VS Code");
        assert_eq!(config.ide_running_in_windows, Some(false));
        assert_eq!(token.as_deref(), Some("tok"));

        let sse = DetectedIdeInfo {
            url: "http://127.0.0.1:5000/sse".into(),
            name: "Cursor".into(),
            workspace_folders: json!([]),
            port: 5000.0,
            is_valid: true,
            auth_token: None,
            ide_running_in_windows: true,
        };
        let (config, token) = add_ide_dynamic_config(&sse);
        assert_eq!(config.transport, "sse-ide");
        assert_eq!(token, None);

        // Non-string `authToken` (legacy keeps the raw JSON value untyped):
        // `WsIdeConfig.auth_token` is `Option<String>`, so a number/null
        // degrades to `None` (no wire header) — documented on
        // `add_ide_dynamic_config`.
        let weird = DetectedIdeInfo {
            auth_token: Some(json!(42)),
            ..ws.clone()
        };
        let (_, token) = add_ide_dynamic_config(&weird);
        assert_eq!(token, None);

        let injected = DetectedIdeInfo {
            auth_token: Some(json!("tok\r\nX-Injected: yes")),
            ..ws
        };
        let (_, token) = add_ide_dynamic_config(&injected);
        assert_eq!(token, None, "header controls never reach the transport");
    }

    #[test]
    fn ide_entry_from_detected_names_the_entry_ide() {
        let ws = DetectedIdeInfo {
            url: "ws://127.0.0.1:5000".into(),
            name: "VS Code".into(),
            workspace_folders: json!([]),
            port: 5000.0,
            is_valid: true,
            auth_token: Some(json!("tok")),
            ide_running_in_windows: false,
        };
        match ide_entry_from_detected(&ws) {
            crate::mcp::McpServerEntry::WsIde(entry) => {
                assert_eq!(entry.name, "ide");
                assert_eq!(entry.transport.ide_name, "VS Code");
                assert_eq!(entry.transport.auth_token.as_deref(), Some("tok"));
                assert_eq!(entry.transport.ide_running_in_windows, Some(false));
            }
            other => panic!("expected WsIde, got {other:?}"),
        }
        let sse = DetectedIdeInfo {
            url: "http://127.0.0.1:5000/sse".into(),
            name: "Cursor".into(),
            workspace_folders: json!([]),
            port: 5000.0,
            is_valid: true,
            auth_token: Some(json!("tok")),
            ide_running_in_windows: true,
        };
        match ide_entry_from_detected(&sse) {
            crate::mcp::McpServerEntry::SseIde(entry) => {
                assert_eq!(entry.name, "ide");
                assert_eq!(entry.transport.ide_name, "Cursor");
                // sse-ide carries no authToken on the wire (`client.ts:674-703`).
                assert_eq!(entry.transport.ide_running_in_windows, Some(true));
            }
            other => panic!("expected SseIde, got {other:?}"),
        }
    }

    #[test]
    fn ancestor_pids_from_ppid_follows_the_legacy_scripts() {
        // Windows: PowerShell `Get-CimInstance Win32_Process` walk; the fake
        // runner returns `ExecResult::ok` with a comma list. The unix `sh`/`ps`
        // arm of this test was deleted with its arm (round 120).
        let runner = FakeRunner::default();
        runner.by_program.borrow_mut().insert(
            "powershell.exe".to_string(),
            ExecResult::ok("100, 101, 102"),
        );
        let ancestors = ancestor_pids_from_ppid(200.0, &runner);
        assert_eq!(ancestors, vec![100.0, 101.0, 102.0]);
        // The script carries the ppid + 10 depth the legacy source names.
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "powershell.exe");
        let script = calls[0].1.join(" ");
        assert!(script.contains("200"), "{script}");
        assert!(script.contains("10"), "{script}");
        // Falsy ppid never shells out (legacy `getAncestorPidsAsync` would
        // walk pid 0's parent, but `makeAncestorPidLookup` is only consulted
        // after the ppid != pid ancestry short-circuit in `detectIDEs`, and
        // the caller here degrades to `[]` rather than running a bad walk).
        let runner = FakeRunner::default();
        assert!(ancestor_pids_from_ppid(0.0, &runner).is_empty());
        assert_eq!(runner.call_count(), 0);
    }

    #[test]
    fn is_fs_inaccessible_covers_the_legacy_errno_set() {
        for code in ["ENOENT", "EACCES", "EPERM", "ENOTDIR", "ELOOP"] {
            assert!(is_fs_inaccessible_error(code), "{code}");
        }
        assert!(!is_fs_inaccessible_error("EEXIST"));
        assert!(!is_fs_inaccessible_error("UNKNOWN"));
    }

    // ------------------------------------------------------------------
    // path subset (smoke; the full corpus lives in the prompt_suggestion
    // differential this copy was byte-carried from)
    // ------------------------------------------------------------------

    #[test]
    fn host_join_selects_the_host_module() {
        assert_eq!(host_join(&["a", "b"], true), "a\\b");
        assert_eq!(host_join(&["a", "b"], false), "a/b");
        assert_eq!(host_join(&[], true), ".");
    }

    #[test]
    fn host_resolve_win32_and_posix() {
        assert_eq!(
            host_resolve(&["C:\\x", "..\\y"], "C:\\cwd", true, None),
            "C:\\y"
        );
        assert_eq!(host_resolve(&["/x/../y"], "/cwd", false, None), "/y");
    }

    #[test]
    fn host_basename_win32_skips_drive_specs() {
        assert_eq!(host_basename("C:\\a\\b.txt", true), "b.txt");
        assert_eq!(host_basename("C:", true), "");
        assert_eq!(host_basename("C:foo", true), "foo");
        // A trailing separator after the root still resolves (node/bun agree).
        assert_eq!(host_basename("C:\\a\\", true), "a");
        assert_eq!(host_basename("C:\\", true), "");
        assert_eq!(host_basename("/a/b/", false), "b");
        // A root-only posix path has an empty basename.
        assert_eq!(host_basename("//", false), "");
        assert_eq!(host_basename("/", false), "");
        assert_eq!(host_basename("", true), "");
    }

    // ------------------------------------------------------------------
    // tables / display names
    // ------------------------------------------------------------------

    #[test]
    fn ide_table_has_18_entries_in_legacy_order() {
        assert_eq!(IDE_ORDER.len(), 18);
        assert_eq!(IDE_ORDER[0], IdeType::Cursor);
        assert_eq!(IDE_ORDER[2], IdeType::Vscode);
        assert_eq!(IDE_ORDER[17], IdeType::Androidstudio);
        for ide in IDE_ORDER {
            assert_eq!(ide_config_for_name(ide.as_str()), Some(ide_config(ide)));
        }
    }

    #[test]
    fn aqua_gateway_fleet_do_not_autodetect_on_windows() {
        for name in ["aqua", "gateway", "fleet"] {
            let config = ide_config_for_name(name).unwrap();
            assert!(!config.process_keywords_windows.is_empty(), "{name}");
        }
    }

    #[test]
    fn ide_kind_predicates() {
        assert!(is_vscode_ide(Some("cursor")));
        assert!(is_vscode_ide(Some("vscode")));
        assert!(!is_vscode_ide(Some("intellij")));
        assert!(is_jetbrains_ide(Some("androidstudio")));
        assert!(!is_jetbrains_ide(Some("windsurf")));
        assert!(!is_vscode_ide(Some("notanide")));
        assert!(!is_jetbrains_ide(None));
    }

    #[test]
    fn editor_display_names_includes_atom() {
        assert_eq!(EDITOR_DISPLAY_NAMES.len(), 12);
        assert!(EDITOR_DISPLAY_NAMES.contains(&("atom", "Atom")));
    }

    #[test]
    fn to_ide_display_name_covers_config_editor_and_fallback_paths() {
        assert_eq!(to_ide_display_name(Some("cursor"), true), "Cursor");
        assert_eq!(
            to_ide_display_name(Some("androidstudio"), true),
            "Android Studio"
        );
        assert_eq!(to_ide_display_name(Some("code --wait"), true), "VS Code");
        assert_eq!(to_ide_display_name(Some("/usr/bin/vim"), true), "Vim");
        assert_eq!(to_ide_display_name(Some("atom"), true), "Atom");
        assert_eq!(to_ide_display_name(Some("VSCode"), true), "Vscode");
        assert_eq!(to_ide_display_name(Some("GitKraken"), true), "Gitkraken");
        assert_eq!(to_ide_display_name(Some("nano"), true), "nano");
        assert_eq!(to_ide_display_name(None, true), "IDE");
        assert_eq!(to_ide_display_name(Some(""), true), "IDE");
        assert_eq!(to_ide_display_name(Some("  "), true), "  ");
        assert_eq!(
            to_ide_display_name(Some("C:\\tools\\cursor.exe"), true),
            "Cursor.exe"
        );
    }

    #[test]
    fn terminal_predicates_and_terminal_ide_type() {
        let vscode = TerminalsEnv {
            terminal: Some("vscode".into()),
            terminal_dynamic: None,
            force_code_terminal: false,
        };
        assert!(is_supported_terminal(&vscode));
        assert_eq!(get_terminal_ide_type(&vscode), Some("vscode".into()));

        let forced = TerminalsEnv {
            terminal: None,
            terminal_dynamic: None,
            force_code_terminal: true,
        };
        assert!(is_supported_terminal(&forced));
        assert_eq!(get_terminal_ide_type(&forced), None);

        let dynamic = TerminalsEnv {
            terminal: None,
            terminal_dynamic: Some("pycharm".into()),
            force_code_terminal: false,
        };
        assert!(is_supported_terminal(&dynamic));
        assert_eq!(get_terminal_ide_type(&dynamic), None);

        let none = TerminalsEnv::default();
        assert!(!is_supported_terminal(&none));
        assert_eq!(get_terminal_ide_type(&none), None);
    }

    // ------------------------------------------------------------------
    // semver
    // ------------------------------------------------------------------

    #[test]
    fn semver_lt_basic_and_loose_forms() {
        assert_eq!(semver_lt("1.2.3", "1.2.4"), Ok(true));
        assert_eq!(semver_lt("1.2.4", "1.2.3"), Ok(false));
        assert_eq!(semver_lt("1.2.3", "1.2.3"), Ok(false));
        assert_eq!(semver_lt("v1.2.3", "1.2.4"), Ok(true));
        assert_eq!(semver_lt("=1.2.3", "1.3.0"), Ok(true));
        // Bun: an ABSENT component is greater than any present one, so
        // `1.2` sorts above `1.2.1` (probe-pinned).
        assert_eq!(semver_lt("1.2", "1.2.1"), Ok(false));
        assert_eq!(semver_lt("1.2", "1.3.0"), Ok(true));
        assert_eq!(semver_lt("1", "0.9"), Ok(false));
        assert_eq!(semver_lt("1.2.3+build.5", "1.2.4"), Ok(true));
        // Empty prerelease/build are treated as absent.
        assert_eq!(semver_lt("1.2.3-", "1.2.3"), Ok(false));
        assert_eq!(semver_lt("1.2.3+", "1.2.3"), Ok(false));
    }

    #[test]
    fn semver_lt_prerelease_ordering() {
        assert_eq!(semver_lt("1.0.0-alpha", "1.0.0"), Ok(true));
        assert_eq!(semver_lt("1.0.0", "1.0.0-alpha"), Ok(false));
        assert_eq!(semver_lt("1.0.0-alpha.1", "1.0.0-alpha.2"), Ok(true));
        assert_eq!(semver_lt("1.0.0-alpha.9", "1.0.0-alpha.10"), Ok(true));
        assert_eq!(semver_lt("1.0.0-alpha.beta", "1.0.0-beta"), Ok(true));
    }

    #[test]
    fn semver_lt_invalid_versions_error() {
        assert!(semver_lt("abc", "1.0.0").is_err());
        assert!(semver_lt("1.0.0", "").is_err());
        assert!(semver_lt("1.2.3.4", "1.2.3").is_err());
    }

    // ------------------------------------------------------------------
    // lockfile parsing
    // ------------------------------------------------------------------

    #[test]
    fn read_ide_lockfile_full_json() {
        let fs = FakeFs::default();
        fs.file(
            "C:\\home\\.doge\\ide\\12345.lock",
            r#"{"workspaceFolders":["C:\\work"],"pid":4321,"ideName":"Cursor","transport":"ws","runningInWindows":true,"authToken":"t0k"}"#,
        );
        let info = read_ide_lockfile("C:\\home\\.doge\\ide\\12345.lock", &fs, true).unwrap();
        assert_eq!(info.workspace_folders, json!(["C:\\work"]));
        assert_eq!(info.port, 12345.0);
        assert_eq!(info.pid, Some(4321.0));
        assert_eq!(info.ide_name.as_deref(), Some("Cursor"));
        assert!(info.use_websocket);
        assert!(info.running_in_windows);
        assert_eq!(info.auth_token, Some(json!("t0k")));
    }

    #[test]
    fn read_ide_lockfile_defaults_for_missing_fields() {
        let fs = FakeFs::default();
        fs.file("C:\\ide\\7.lock", "{}");
        let info = read_ide_lockfile("C:\\ide\\7.lock", &fs, true).unwrap();
        assert_eq!(info.workspace_folders, json!([]));
        assert_eq!(info.port, 7.0);
        assert_eq!(info.pid, None);
        assert!(!info.use_websocket);
        assert!(!info.running_in_windows);
        assert_eq!(info.auth_token, None);
    }

    #[test]
    fn read_ide_lockfile_old_format_and_invalid_json_fall_back() {
        let fs = FakeFs::default();
        fs.file("C:\\ide\\9.lock", "C:\\a\n  C:\\b  \n");
        let info = read_ide_lockfile("C:\\ide\\9.lock", &fs, true).unwrap();
        // split('\n') keeps the trailing empty line; each line is trimmed.
        assert_eq!(info.workspace_folders, json!(["C:\\a", "C:\\b", ""]));

        fs.file("C:\\ide\\8.lock", "null");
        let info = read_ide_lockfile("C:\\ide\\8.lock", &fs, true).unwrap();
        assert_eq!(info.workspace_folders, json!(["null"]));

        fs.file("C:\\ide\\6.lock", "{not json");
        let info = read_ide_lockfile("C:\\ide\\6.lock", &fs, true).unwrap();
        assert_eq!(info.workspace_folders, json!(["{not json"]));
    }

    #[test]
    fn read_ide_lockfile_keeps_truthy_non_array_workspace_folders() {
        let fs = FakeFs::default();
        fs.file("C:\\ide\\5.lock", r#"{"workspaceFolders":null}"#);
        assert_eq!(
            read_ide_lockfile("C:\\ide\\5.lock", &fs, true)
                .unwrap()
                .workspace_folders,
            json!([])
        );
        fs.file("C:\\ide\\4.lock", r#"{"workspaceFolders":[]}"#);
        assert_eq!(
            read_ide_lockfile("C:\\ide\\4.lock", &fs, true)
                .unwrap()
                .workspace_folders,
            json!([])
        );
        // A truthy non-array is kept verbatim (detectIDEs then throws).
        fs.file("C:\\ide\\3.lock", r#"{"workspaceFolders":"C:\\x"}"#);
        assert_eq!(
            read_ide_lockfile("C:\\ide\\3.lock", &fs, true)
                .unwrap()
                .workspace_folders,
            json!("C:\\x")
        );
    }

    #[test]
    fn read_ide_lockfile_port_quirks() {
        let fs = FakeFs::default();
        let cases: &[(&str, f64)] = &[
            ("C:\\ide\\12345.lock", 12345.0),
            ("C:\\ide\\12x.lock", 12.0),
            ("C:\\ide\\1.lock.lock", 1.0),
        ];
        for (path, expected) in cases {
            fs.file(path, "{}");
            let info = read_ide_lockfile(path, &fs, true).unwrap();
            assert_eq!(info.port, *expected, "{path}");
        }
        fs.file("C:\\ide\\abc.lock", "{}");
        assert!(
            read_ide_lockfile("C:\\ide\\abc.lock", &fs, true)
                .unwrap()
                .port
                .is_nan()
        );
        fs.file("C:\\ide\\.lock", "{}");
        assert!(
            read_ide_lockfile("C:\\ide\\.lock", &fs, true)
                .unwrap()
                .port
                .is_nan()
        );
        // A path ending in the separator has an empty basename -> None.
        assert_eq!(read_ide_lockfile("C:\\ide\\", &fs, true), None);
        // Unreadable file -> None.
        assert_eq!(read_ide_lockfile("C:\\ide\\nope.lock", &fs, true), None);
    }

    #[test]
    fn get_sorted_ide_lockfiles_orders_by_mtime_desc_stable() {
        let env = win_env();
        let fs = FakeFs::default();
        fs.dir(
            "C:\\home\\.doge\\ide",
            &[
                ("a.lock", false, false),
                ("b.lock", false, false),
                ("c.lock", false, false),
                ("x.txt", false, false),
            ],
        );
        fs.file("C:\\home\\.doge\\ide\\a.lock", "{}");
        fs.file("C:\\home\\.doge\\ide\\b.lock", "{}");
        fs.file("C:\\home\\.doge\\ide\\c.lock", "{}");
        let mtimes = fs.mtimes.borrow_mut();
        let mut m = mtimes;
        m.insert("C:\\home\\.doge\\ide\\a.lock".into(), 300.0);
        m.insert("C:\\home\\.doge\\ide\\b.lock".into(), 100.0);
        m.insert("C:\\home\\.doge\\ide\\c.lock".into(), 100.0);
        drop(m);
        let runner = FakeRunner::default();
        let mut debug = |_: &str| {};
        let sorted = get_sorted_ide_lockfiles(&env, &fs, &runner, &mut debug);
        assert_eq!(
            sorted,
            vec![
                "C:\\home\\.doge\\ide\\a.lock",
                "C:\\home\\.doge\\ide\\b.lock",
                "C:\\home\\.doge\\ide\\c.lock"
            ]
        );
    }

    // ------------------------------------------------------------------
    // cleanup decisions
    // ------------------------------------------------------------------

    fn cleanup_env_and_fs(lock_json: &str) -> (IdeEnv, FakeFs) {
        let env = win_env();
        let fs = FakeFs::default();
        fs.file("C:\\home\\.doge\\ide\\1.lock", lock_json);
        fs.dir("C:\\home\\.doge\\ide", &[("1.lock", false, false)]);
        fs.mtimes
            .borrow_mut()
            .insert("C:\\home\\.doge\\ide\\1.lock".into(), 1.0);
        (env, fs)
    }

    #[test]
    fn cleanup_deletes_dead_pid_lockfile_off_wsl() {
        let (env, fs) = cleanup_env_and_fs(r#"{"pid":999,"workspaceFolders":["C:\\work"]}"#);
        let runner = FakeRunner::default();
        let shell = FakeShell::default();
        let process = FakeProcess { running: vec![] };
        let tcp = FakeTcp::default();
        let mut debug = |_: &str| {};
        cleanup_stale_ide_lockfiles(&env, &fs, &runner, &shell, &process, &tcp, &mut debug);
        assert_eq!(
            fs.unlinked.borrow().as_slice(),
            &["C:\\home\\.doge\\ide\\1.lock"]
        );
    }

    #[test]
    fn cleanup_keeps_live_pid_without_connection_check() {
        let (env, fs) = cleanup_env_and_fs(r#"{"pid":999,"workspaceFolders":["C:\\work"]}"#);
        let runner = FakeRunner::default();
        let shell = FakeShell::default();
        let process = FakeProcess {
            running: vec![999.0],
        };
        let tcp = FakeTcp::default();
        let mut debug = |_: &str| {};
        cleanup_stale_ide_lockfiles(&env, &fs, &runner, &shell, &process, &tcp, &mut debug);
        assert!(fs.unlinked.borrow().is_empty());
        assert!(tcp.calls.borrow().is_empty());
    }

    #[test]
    fn cleanup_dead_pid_deletes_lockfile_without_connection_check() {
        let (env, fs) = cleanup_env_and_fs(r#"{"pid":999,"workspaceFolders":["C:\\work"]}"#);
        let runner = FakeRunner::default();
        let shell = FakeShell::default();
        let process = FakeProcess { running: vec![] };
        let mut debug = |_: &str| {};
        let tcp = FakeTcp::default();
        cleanup_stale_ide_lockfiles(&env, &fs, &runner, &shell, &process, &tcp, &mut debug);
        assert_eq!(
            fs.unlinked.borrow().as_slice(),
            &["C:\\home\\.doge\\ide\\1.lock"]
        );
        assert!(tcp.calls.borrow().is_empty());
    }

    #[test]
    fn cleanup_pid_less_or_nan_pid_uses_connection_check() {
        for lock_json in [
            r#"{"workspaceFolders":["C:\\work"]}"#,
            r#"{"pid":0,"workspaceFolders":["C:\\work"]}"#,
            r#"{"pid":null,"workspaceFolders":["C:\\work"]}"#,
        ] {
            let (env, fs) = cleanup_env_and_fs(lock_json);
            let runner = FakeRunner::default();
            let shell = FakeShell::default();
            let process = FakeProcess { running: vec![0.0] };
            let tcp = FakeTcp::default();
            let mut debug = |_: &str| {};
            cleanup_stale_ide_lockfiles(&env, &fs, &runner, &shell, &process, &tcp, &mut debug);
            assert_eq!(
                fs.unlinked.borrow().as_slice(),
                &["C:\\home\\.doge\\ide\\1.lock"],
                "{lock_json}"
            );
            assert_eq!(tcp.calls.borrow().len(), 1, "{lock_json}");
        }
    }

    #[test]
    fn cleanup_unlinks_unreadable_lockfiles() {
        let env = win_env();
        let fs = FakeFs::default();
        fs.dir("C:\\home\\.doge\\ide", &[("1.lock", false, false)]);
        fs.mtimes
            .borrow_mut()
            .insert("C:\\home\\.doge\\ide\\1.lock".into(), 1.0);
        let runner = FakeRunner::default();
        let shell = FakeShell::default();
        let process = FakeProcess::default();
        let tcp = FakeTcp::default();
        let mut debug = |_: &str| {};
        cleanup_stale_ide_lockfiles(&env, &fs, &runner, &shell, &process, &tcp, &mut debug);
        assert_eq!(
            fs.unlinked.borrow().as_slice(),
            &["C:\\home\\.doge\\ide\\1.lock"]
        );
    }

    // ------------------------------------------------------------------
    // gateway / host IP
    // ------------------------------------------------------------------

    #[test]
    fn parse_default_gateway_extracts_first_four_groups() {
        assert_eq!(
            parse_default_gateway("default via 10.1.2.3 dev eth0"),
            Some("10.1.2.3".into())
        );
        assert_eq!(
            parse_default_gateway("x\ndefault via 172.17.0.1 proto dhcp"),
            Some("172.17.0.1".into())
        );
        assert_eq!(parse_default_gateway("dEfault via 1.2.3.4"), None);
        assert_eq!(parse_default_gateway("default via 1..2"), None);
        assert_eq!(parse_default_gateway("default via "), None);
        assert_eq!(
            parse_default_gateway("default via 999.1.2.3.4"),
            Some("999.1.2.3".into())
        );
        assert_eq!(parse_default_gateway("no route here"), None);
    }

    #[test]
    fn detect_host_ip_override_and_windows_localhost() {
        let shell = FakeShell::default();
        let tcp = FakeTcp::default();

        let mut env = win_env();
        env.ide_host_override = Some("10.9.9.9".into());
        assert_eq!(detect_host_ip(false, 1.0, &env, &shell, &tcp), "10.9.9.9");

        let mut env = win_env();
        env.ide_host_override = Some(String::new());
        assert_eq!(detect_host_ip(true, 1.0, &env, &shell, &tcp), "127.0.0.1");
    }

    // ------------------------------------------------------------------
    // detectIDEs
    // ------------------------------------------------------------------

    struct DetectFixture {
        env: IdeEnv,
        process: FakeProcess,
        shell: FakeShell,
        tcp: FakeTcp,
        runner: FakeRunner,
        ancestors: Vec<f64>,
    }

    impl DetectFixture {
        fn new(env: IdeEnv) -> Self {
            DetectFixture {
                env,
                process: FakeProcess::default(),
                shell: FakeShell::default(),
                tcp: FakeTcp::default(),
                runner: FakeRunner::default(),
                ancestors: Vec::new(),
            }
        }

        fn run(
            &self,
            include_invalid: bool,
            infos: Vec<Option<IdeLockfileInfo>>,
        ) -> DetectIdesOutcome {
            let ancestors = self.ancestors.clone();
            let ancestor_fn = move || ancestors.clone();
            let inputs = DetectIdesInputs {
                env: &self.env,
                lockfile_infos: infos,
                process: &self.process,
                shell: &self.shell,
                connector: &self.tcp,
                ancestor_pids: &ancestor_fn,
                runner: &self.runner,
            };
            detect_ides(include_invalid, &inputs)
        }
    }

    #[test]
    fn detect_ides_workspace_containment_boundaries() {
        // cwd C:\work: exact match valid; a folder BELOW cwd is not a
        // container; a disjoint folder is invalid.
        let fixture = DetectFixture::new(win_env());
        let outcome = fixture.run(
            false,
            vec![
                lockfile(5000.0, json!(["C:\\work"])),
                lockfile(5001.0, json!(["C:\\work\\sub"])),
                lockfile(5002.0, json!(["C:\\other"])),
            ],
        );
        let ports: Vec<f64> = outcome.ides.iter().map(|ide| ide.port).collect();
        assert_eq!(ports, vec![5000.0]);
        assert!(outcome.ides.iter().all(|ide| ide.is_valid));
        assert!(!outcome.caught_type_error);

        // cwd below the workspace folder: containment holds.
        let mut deep = win_env();
        deep.cwd_original = "C:\\work\\sub".to_string();
        let deep_fixture = DetectFixture::new(deep);
        let outcome = deep_fixture.run(false, vec![lockfile(6000.0, json!(["C:\\work"]))]);
        assert_eq!(outcome.ides.len(), 1);
        assert_eq!(outcome.ides[0].port, 6000.0);
    }

    #[test]
    fn detect_ides_sibling_prefix_is_not_contained() {
        let mut env = win_env();
        env.cwd_original = "C:\\wor".to_string();
        let fixture = DetectFixture::new(env);
        let outcome = fixture.run(false, vec![lockfile(5000.0, json!(["C:\\work"]))]);
        assert!(outcome.ides.is_empty());
    }

    #[test]
    fn detect_ides_env_port_matches_and_single_out_filter() {
        let mut env = win_env();
        env.claude_code_sse_port = Some("5001".into());
        let fixture = DetectFixture::new(env);

        // Port match wins even without a workspace match.
        let outcome = fixture.run(false, vec![lockfile(5001.0, json!(["C:\\elsewhere"]))]);
        assert_eq!(outcome.ides.len(), 1);
        assert!(outcome.ides[0].is_valid);

        // With two valids and one envPort match, only the match is returned.
        let mut env = win_env();
        env.claude_code_sse_port = Some("5001".into());
        let fixture = DetectFixture::new(env);
        let outcome = fixture.run(
            false,
            vec![
                lockfile(5000.0, json!(["C:\\work"])),
                lockfile(5001.0, json!(["C:\\elsewhere"])),
            ],
        );
        assert_eq!(outcome.ides.len(), 1);
        assert_eq!(outcome.ides[0].port, 5001.0);
    }

    #[test]
    fn detect_ides_env_port_garbage_never_matches() {
        let mut env = win_env();
        env.claude_code_sse_port = Some("abc".into());
        let fixture = DetectFixture::new(env);
        let outcome = fixture.run(false, vec![lockfile(5000.0, json!(["C:\\work"]))]);
        // NaN envPort cannot === any port; the single-out filter is skipped
        // because NaN is falsy.
        assert_eq!(outcome.ides.len(), 1);
        assert!(outcome.ides[0].is_valid);
    }

    #[test]
    fn detect_ides_skip_valid_check_env() {
        let mut env = win_env();
        env.skip_valid_check = Some("1".into());
        let fixture = DetectFixture::new(env);
        let outcome = fixture.run(false, vec![lockfile(1.0, json!(["C:\\other"]))]);
        assert_eq!(outcome.ides.len(), 1);
        assert!(outcome.ides[0].is_valid);
    }

    #[test]
    fn detect_ides_include_invalid_keeps_failures() {
        let fixture = DetectFixture::new(win_env());
        let outcome = fixture.run(true, vec![lockfile(1.0, json!(["C:\\other"]))]);
        assert_eq!(outcome.ides.len(), 1);
        assert!(!outcome.ides[0].is_valid);
    }

    #[test]
    fn detect_ides_windows_drive_letter_case_fold() {
        // Only the drive letter is case-folded; the rest must match exactly
        // (same as legacy's replace on `^[a-zA-Z]:`).
        let mut env = win_env();
        env.cwd_original = "c:\\work".to_string();
        let fixture = DetectFixture::new(env);
        let outcome = fixture.run(false, vec![lockfile(1.0, json!(["C:\\work"]))]);
        assert_eq!(outcome.ides.len(), 1);

        let mut env = win_env();
        env.cwd_original = "c:\\work".to_string();
        let fixture = DetectFixture::new(env);
        let outcome = fixture.run(false, vec![lockfile(1.0, json!(["C:\\WORK"]))]);
        assert!(outcome.ides.is_empty());
    }

    #[test]
    fn detect_ides_ancestry_rules() {
        // Supported terminal triggers the ancestry check.
        let mut env = win_env();
        env.terminals = TerminalsEnv {
            terminal: Some("vscode".into()),
            terminal_dynamic: None,
            force_code_terminal: false,
        };

        // Dead pid and no envPort match: skipped entirely.
        let mut fixture = DetectFixture::new(env.clone());
        let mut info = lockfile(1.0, json!(["C:\\work"]));
        info.as_mut().unwrap().pid = Some(999.0);
        fixture.process = FakeProcess { running: vec![] };
        assert!(fixture.run(false, vec![info]).ides.is_empty());

        // ppid equality passes without consulting ancestors.
        let mut fixture = DetectFixture::new(env.clone());
        let mut info = lockfile(1.0, json!(["C:\\work"]));
        info.as_mut().unwrap().pid = Some(100.0);
        fixture.process = FakeProcess {
            running: vec![100.0],
        };
        assert_eq!(fixture.run(false, vec![info]).ides.len(), 1);

        // Ancestor-set membership passes.
        let mut fixture = DetectFixture::new(env.clone());
        fixture.ancestors = vec![777.0];
        let mut info = lockfile(1.0, json!(["C:\\work"]));
        info.as_mut().unwrap().pid = Some(777.0);
        fixture.process = FakeProcess {
            running: vec![777.0],
        };
        assert_eq!(fixture.run(false, vec![info]).ides.len(), 1);

        // A live pid that is neither ppid nor an ancestor is skipped.
        let mut fixture = DetectFixture::new(env.clone());
        let mut info = lockfile(1.0, json!(["C:\\work"]));
        info.as_mut().unwrap().pid = Some(555.0);
        fixture.process = FakeProcess {
            running: vec![555.0],
        };
        assert!(fixture.run(false, vec![info]).ides.is_empty());

        // envPort match short-circuits the ancestry check.
        let mut env_port = env.clone();
        env_port.claude_code_sse_port = Some("1".into());
        let mut fixture = DetectFixture::new(env_port);
        let mut info = lockfile(1.0, json!(["C:\\work"]));
        info.as_mut().unwrap().pid = Some(999.0);
        fixture.process = FakeProcess { running: vec![] };
        assert_eq!(fixture.run(false, vec![info]).ides.len(), 1);
    }

    #[test]
    fn detect_ides_name_fallback_and_urls() {
        let fixture = DetectFixture::new(win_env());
        let mut info = lockfile(4321.0, json!(["C:\\work"]));
        info.as_mut().unwrap().ide_name = Some("My IDE".into());
        let mut ws_info = lockfile(4322.0, json!(["C:\\work"]));
        ws_info.as_mut().unwrap().use_websocket = true;
        ws_info.as_mut().unwrap().running_in_windows = false;
        let outcome = fixture.run(false, vec![info, ws_info]);
        assert_eq!(outcome.ides[0].name, "My IDE");
        assert_eq!(outcome.ides[0].url, "http://127.0.0.1:4321/sse");
        assert_eq!(outcome.ides[1].name, "IDE");
        assert_eq!(outcome.ides[1].url, "ws://127.0.0.1:4322");
    }

    #[test]
    fn detect_ides_type_error_returns_partial_list() {
        // First lockfile valid; second has a non-array workspaceFolders ->
        // JS TypeError -> caught -> partial list returned.
        let fixture = DetectFixture::new(win_env());
        let outcome = fixture.run(
            false,
            vec![
                lockfile(1.0, json!(["C:\\work"])),
                lockfile(2.0, json!("C:\\work")),
                lockfile(3.0, json!(["C:\\work"])),
            ],
        );
        assert!(outcome.caught_type_error);
        assert_eq!(outcome.ides.len(), 1);
        assert_eq!(outcome.ides[0].port, 1.0);
    }

    #[test]
    fn detect_ides_non_string_element_is_a_type_error() {
        let fixture = DetectFixture::new(win_env());
        let outcome = fixture.run(false, vec![lockfile(1.0, json!([123]))]);
        assert!(outcome.caught_type_error);
        assert!(outcome.ides.is_empty());
    }

    #[test]
    fn detect_ides_windows_drive_letter_is_case_insensitive() {
        let mut env = win_env();
        env.cwd_original = "C:\\Users\\x\\proj".to_string();
        env.cwd_host = "C:\\Users\\x\\proj".to_string();
        let fixture = DetectFixture::new(env);
        let info = lockfile(1.0, json!(["c:\\Users\\x"]));
        let outcome = fixture.run(false, vec![info]);
        assert_eq!(outcome.ides.len(), 1, "lowercase drive should match");
    }

    // ------------------------------------------------------------------
    // findAvailableIDE
    // ------------------------------------------------------------------

    #[test]
    fn find_available_ide_returns_single_and_times_out_on_many() {
        let mut state = IdeSearchState::new();
        let mut cleaned = 0usize;
        let mut cleanup = || cleaned += 1;

        let mut detect_one = || {
            vec![DetectedIdeInfo {
                url: "http://127.0.0.1:1/sse".into(),
                name: "IDE".into(),
                workspace_folders: json!([]),
                port: 1.0,
                is_valid: true,
                auth_token: None,
                ide_running_in_windows: false,
            }]
        };
        let now = || 0.0;
        let mut sleep = |_: u64, _: &IdeSearchHandle| {};
        let found =
            state.find_available_ide(&mut cleanup, &mut detect_one, &|| false, &now, &mut sleep);
        assert!(found.is_some());
        assert_eq!(cleaned, 1);

        // Zero matches: the clock advances past 30s and the search ends.
        let mut state = IdeSearchState::new();
        let mut cleanup = || {};
        let mut detect_none = || Vec::new();
        let clock = RefCell::new(0.0);
        let now = || {
            let value = *clock.borrow();
            clock.replace(value + 1000.0);
            value
        };
        let mut sleep = |_: u64, _: &IdeSearchHandle| {};
        let found =
            state.find_available_ide(&mut cleanup, &mut detect_none, &|| false, &now, &mut sleep);
        assert!(found.is_none());
    }

    #[test]
    fn find_available_ide_abort_during_sleep_returns_none() {
        let mut state = IdeSearchState::new();
        let mut cleanup = || {};
        let mut detect_two = || {
            vec![
                DetectedIdeInfo {
                    url: "u".into(),
                    name: "a".into(),
                    workspace_folders: json!([]),
                    port: 1.0,
                    is_valid: true,
                    auth_token: None,
                    ide_running_in_windows: false,
                },
                DetectedIdeInfo {
                    url: "u".into(),
                    name: "b".into(),
                    workspace_folders: json!([]),
                    port: 2.0,
                    is_valid: true,
                    auth_token: None,
                    ide_running_in_windows: false,
                },
            ]
        };
        let now = || 0.0;
        let mut sleep = |_: u64, handle: &IdeSearchHandle| handle.abort();
        let found =
            state.find_available_ide(&mut cleanup, &mut detect_two, &|| false, &now, &mut sleep);
        assert!(found.is_none());
    }

    // ------------------------------------------------------------------
    // detectRunningIDEs
    // ------------------------------------------------------------------

    #[test]
    fn detect_running_ides_windows_is_case_insensitive() {
        let shell = FakeShell::with(&[(
            TASKLIST_WINDOWS_DETECT_COMMAND,
            ExecResult::ok("CURSOR.EXE\r\nstudio64.exe\r\n"),
        )]);
        let ides = detect_running_ides_impl(&shell);
        assert_eq!(ides, vec![IdeType::Cursor, IdeType::Androidstudio]);
    }

    #[test]
    fn running_ides_cache_roundtrip() {
        let shell = FakeShell::with(&[(
            TASKLIST_WINDOWS_DETECT_COMMAND,
            ExecResult::ok("cursor.exe\n"),
        )]);
        let mut cache = RunningIdesCache::new();
        let first = cache.detect_running_ides_cached(&shell);
        let second = cache.detect_running_ides_cached(&shell);
        assert_eq!(first, second);
        assert_eq!(shell.calls.borrow().len(), 1);
        cache.reset();
        let _ = cache.detect_running_ides_cached(&shell);
        assert_eq!(shell.calls.borrow().len(), 2);
    }

    // ------------------------------------------------------------------
    // VS Code command + version helpers
    // ------------------------------------------------------------------

    #[test]
    fn get_vscode_ide_command_windows_suffix_and_unknown() {
        assert_eq!(get_vscode_ide_command("vscode"), Some("code.cmd".into()));
        assert_eq!(get_vscode_ide_command("cursor"), Some("cursor.cmd".into()));
        assert_eq!(get_vscode_ide_command("intellij"), None);
    }
    #[test]
    fn get_installed_vscode_extension_version_parses_lines() {
        let env = win_env();
        let runner = FakeRunner::with(&[(
            "code.cmd",
            ExecResult::ok("foo@1.0.0\nanthropic.claude-code@2.5.1\n"),
        )]);
        assert_eq!(
            get_installed_vscode_extension_version("code.cmd", &env, &runner),
            Some("2.5.1".into())
        );

        let runner = FakeRunner::with(&[("code.cmd", ExecResult::ok("anthropic.claude-code\n"))]);
        assert_eq!(
            get_installed_vscode_extension_version("code.cmd", &env, &runner),
            None
        );

        let runner = FakeRunner::with(&[("code.cmd", ExecResult::ok("anthropic.claude-code@\n"))]);
        assert_eq!(
            get_installed_vscode_extension_version("code.cmd", &env, &runner),
            None
        );
    }

    #[test]
    fn installed_probes_check_code_and_stdout() {
        let runner = FakeRunner::with(&[
            ("cursor", ExecResult::ok("1.0.0")),
            ("windsurf", ExecResult::fail(1, "no")),
            ("code", ExecResult::ok("Visual Studio Code 1.99\nextra")),
        ]);
        assert!(is_cursor_installed(&runner));
        assert!(!is_windsurf_installed(&runner));
        assert!(is_vscode_installed(&runner));

        let not_code = FakeRunner::with(&[("code", ExecResult::ok("VSCodium"))]);
        assert!(!is_vscode_installed(&not_code));
    }

    // ------------------------------------------------------------------
    // install flows
    // ------------------------------------------------------------------

    fn install_env() -> IdeEnv {
        let mut env = win_env();
        env.claude_code_version = "2.0.0".into();
        env
    }

    #[test]
    fn maybe_install_sets_diff_tool_and_reports_version() {
        let env = install_env();
        let runner = FakeRunner::with(&[("code.cmd", ExecResult::ok(""))]);
        let fs = FakeFs::default();
        let http = FakeHttp::default();
        let sleeper = FakeSleeper::default();
        let mut config = FakeConfig::default();
        let mut events: Vec<String> = Vec::new();
        let mut record = |name: &str| events.push(name.to_string());

        let status = maybe_install_ide_extension(
            "vscode",
            &env,
            &runner,
            &fs,
            &http,
            &sleeper,
            0.0,
            &mut config,
            &mut record,
        );
        assert!(status.installed);
        assert_eq!(status.installed_version, Some("2.0.0".into()));
        assert_eq!(events, vec!["tengu_ext_installed"]);
        assert!(*config.saved.borrow());
    }

    #[test]
    fn install_skips_when_installed_version_is_current() {
        let env = install_env();
        let runner =
            FakeRunner::with(&[("code.cmd", ExecResult::ok("anthropic.claude-code@9.9.9\n"))]);
        let fs = FakeFs::default();
        let http = FakeHttp::default();
        let sleeper = FakeSleeper::default();
        let result = install_ide_extension("vscode", &env, &runner, &fs, &http, &sleeper, 0.0);
        assert_eq!(result, Ok(Some("9.9.9".into())));
        // Only the --list-extensions probe ran; no install invocation.
        assert_eq!(runner.call_count(), 1);
        assert!(sleeper.sleeps.borrow().is_empty());
    }

    #[test]
    fn install_runs_when_version_older_and_reports_app_version() {
        let env = install_env();
        let runner =
            FakeRunner::with(&[("code.cmd", ExecResult::ok("anthropic.claude-code@1.0.0\n"))]);
        let fs = FakeFs::default();
        let http = FakeHttp::default();
        let sleeper = FakeSleeper::default();
        // The install invocation reuses the same "code" response (stdout text
        // is irrelevant when the exit code is 0).
        let result = install_ide_extension("vscode", &env, &runner, &fs, &http, &sleeper, 0.0);
        assert_eq!(result, Ok(Some("2.0.0".into())));
        assert_eq!(runner.call_count(), 2);
        assert_eq!(sleeper.sleeps.borrow().as_slice(), &[500]);
    }

    #[test]
    fn install_failure_produces_legacy_error_text() {
        let env = install_env();
        let runner = FakeRunner::default();
        runner.by_program.borrow_mut().insert(
            "code.cmd".into(),
            ExecResult {
                code: 3,
                stdout: String::new(),
                stderr: "boom".into(),
                error: "spawn error".into(),
            },
        );
        // The probe call sees code 3 with empty stdout, so the installed version is
        // unknown and the install invocation runs and fails the same way.
        let fs = FakeFs::default();
        let http = FakeHttp::default();
        let sleeper = FakeSleeper::default();
        let result = install_ide_extension("vscode", &env, &runner, &fs, &http, &sleeper, 0.0);
        assert_eq!(result, Err("3: spawn error boom".into()));
    }

    #[test]
    fn install_jetbrains_returns_null_status() {
        let env = install_env();
        let runner = FakeRunner::default();
        let fs = FakeFs::default();
        let http = FakeHttp::default();
        let sleeper = FakeSleeper::default();
        let mut config = FakeConfig::default();
        let mut events: Vec<String> = Vec::new();
        let mut record = |name: &str| events.push(name.to_string());
        let status = maybe_install_ide_extension(
            "intellij",
            &env,
            &runner,
            &fs,
            &http,
            &sleeper,
            0.0,
            &mut config,
            &mut record,
        );
        // Legacy: installIDEExtension returns null without throwing, so the
        // wrapper still reports installed:true with a null version.
        assert!(status.installed);
        assert_eq!(status.installed_version, None);
        assert_eq!(events, vec!["tengu_ext_installed"]);
    }

    #[test]
    fn artifactory_flow_reads_npmrc_and_installs_vsix() {
        let env = install_env();
        let runner = FakeRunner::with(&[("code.cmd", ExecResult::ok(""))]);
        let fs = FakeFs::default();
        fs.file(
            "C:\\home\\.npmrc",
            "//artifactory.infra.ant.dev/artifactory/api/npm/npm-all/:_authToken=sec\n",
        );
        let http = FakeHttp::default();
        http.text.borrow_mut().insert(
            "https://artifactory.infra.ant.dev/artifactory/armorcode-claude-code-internal/claude-vscode-releases/stable".into(),
            Ok("1.4.2\n".into()),
        );
        let sleeper = FakeSleeper::default();
        let version =
            install_from_artifactory("code.cmd", &env, &runner, &fs, &http, &sleeper, 1234.0);
        assert_eq!(version, Ok("1.4.2".into()));
        assert_eq!(http.downloads.borrow().len(), 1);
        // The temp vsix is cleaned up afterwards.
        let unlinked = fs.unlinked.borrow();
        assert!(
            unlinked
                .iter()
                .any(|p| p.contains("claude-code-1.4.2-1234.vsix"))
        );
    }

    #[test]
    fn artifactory_errors_match_legacy_texts() {
        let env = install_env();
        let runner = FakeRunner::default();
        let fs = FakeFs::default();
        let http = FakeHttp::default();
        let sleeper = FakeSleeper::default();

        // Missing ~/.npmrc.
        let missing =
            install_from_artifactory("code.cmd", &env, &runner, &fs, &http, &sleeper, 0.0);
        assert!(missing.is_err());
        assert!(
            missing
                .unwrap_err()
                .starts_with("Failed to read npm authentication: Error: ")
        );

        // Present but no token line.
        fs.file("C:\\home\\.npmrc", "registry=https://example.com\n");
        let no_token =
            install_from_artifactory("code.cmd", &env, &runner, &fs, &http, &sleeper, 0.0);
        assert_eq!(
            no_token,
            Err("No artifactory auth token found in ~/.npmrc".into())
        );

        // Axios-shaped fetch error is wrapped with the legacy prefix.
        fs.file(
            "C:\\home\\.npmrc",
            "//artifactory.infra.ant.dev/artifactory/api/npm/npm-all/:_authToken=sec\n",
        );
        let fetch_err =
            install_from_artifactory("code.cmd", &env, &runner, &fs, &http, &sleeper, 0.0);
        assert_eq!(
            fetch_err,
            Err("Failed to fetch extension version from artifactory: no route".into())
        );
    }

    #[test]
    fn artifactory_rejects_traversing_version_and_control_bearing_tokens() {
        assert!(!valid_artifactory_version("../../outside"));
        assert!(!valid_artifactory_version(".."));
        assert!(!valid_artifactory_version("1.2.3\nX-Injected: yes"));
        assert!(valid_artifactory_version("1.4.2-beta.1+build_7"));
        assert!(!valid_artifactory_token("sec\r\nX-Injected: yes"));

        let env = install_env();
        let runner = FakeRunner::default();
        let fs = FakeFs::default();
        fs.file(
            "C:\\home\\.npmrc",
            "//artifactory.infra.ant.dev/artifactory/api/npm/npm-all/:_authToken=sec\n",
        );
        let http = FakeHttp::default();
        http.text.borrow_mut().insert(
            "https://artifactory.infra.ant.dev/artifactory/armorcode-claude-code-internal/claude-vscode-releases/stable".into(),
            Ok("../../outside".into()),
        );
        let sleeper = FakeSleeper::default();
        assert_eq!(
            install_from_artifactory("code.cmd", &env, &runner, &fs, &http, &sleeper, 0.0),
            Err("Invalid version returned by artifactory".into())
        );
        assert!(
            http.downloads.borrow().is_empty(),
            "the download URL is never built from an invalid version"
        );
        assert!(runner.calls.borrow().is_empty());
    }

    #[test]
    fn is_ide_extension_installed_paths() {
        let env = install_env();
        let fs = FakeFs::default();
        let runner =
            FakeRunner::with(&[("code.cmd", ExecResult::ok("anthropic.claude-code@2.0.0\n"))]);
        assert!(is_ide_extension_installed(
            "vscode",
            &env,
            &runner,
            &fs,
            &|_| false
        ));

        let empty = FakeRunner::with(&[("code.cmd", ExecResult::ok(""))]);
        assert!(!is_ide_extension_installed(
            "vscode",
            &env,
            &empty,
            &fs,
            &|_| false
        ));
        // A JetBrains IDE delegates to the plugin cache.
        assert!(is_ide_extension_installed(
            "pycharm",
            &env,
            &runner,
            &fs,
            &|ide| ide == "pycharm"
        ));
        assert!(!is_ide_extension_installed(
            "pycharm",
            &env,
            &runner,
            &fs,
            &|_| false
        ));
    }

    #[test]
    fn extension_id_follows_user_type() {
        let mut env = install_env();
        assert_eq!(extension_id(&env), "anthropic.claude-code");
        env.user_type_ant = true;
        assert_eq!(extension_id(&env), "anthropic.claude-code-internal");
    }

    // ------------------------------------------------------------------
    // MCP-client helpers / initialize flow
    // ------------------------------------------------------------------

    fn client(name: &str, connected: bool, config: Option<McpClientConfigView>) -> McpClientView {
        McpClientView {
            name: name.to_string(),
            is_connected: connected,
            config,
        }
    }

    #[test]
    fn diff_feature_and_connected_client_guards() {
        let clients = vec![
            client("other", true, None),
            client("ide", false, None),
            client("ide", true, None),
        ];
        assert!(has_access_to_ide_extension_diff_feature(&clients));
        let found = get_connected_ide_client(Some(&clients)).unwrap();
        assert_eq!(found.name, "ide");
        assert!(found.is_connected);
        assert!(get_connected_ide_client(None).is_none());
        assert!(get_connected_ide_client(Some(&clients[..2])).is_none());
        assert!(!has_access_to_ide_extension_diff_feature(&[]));
    }

    #[test]
    fn ide_client_name_variants() {
        let terminals = TerminalsEnv {
            terminal: Some("vscode".into()),
            terminal_dynamic: Some("vscode".into()),
            force_code_terminal: false,
        };

        let sse = client(
            "ide",
            true,
            Some(McpClientConfigView::SseIde {
                ide_name: Some("Cursor".into()),
            }),
        );
        assert_eq!(
            get_ide_client_name(Some(&sse), &terminals, true),
            Some("Cursor".into())
        );

        let ws_no_name = client(
            "ide",
            true,
            Some(McpClientConfigView::WsIde { ide_name: None }),
        );
        assert_eq!(
            get_ide_client_name(Some(&ws_no_name), &terminals, true),
            None
        );

        let other_config = client("ide", true, Some(McpClientConfigView::Other));
        assert_eq!(
            get_ide_client_name(Some(&other_config), &terminals, true),
            Some("VS Code".into())
        );

        let no_config = client("ide", true, None);
        assert_eq!(
            get_ide_client_name(Some(&no_config), &terminals, true),
            Some("VS Code".into())
        );

        let unsupported = TerminalsEnv::default();
        assert_eq!(
            get_ide_client_name(Some(&no_config), &unsupported, true),
            None
        );

        let clients = vec![client("other", true, None), sse.clone()];
        assert_eq!(
            get_connected_ide_name(&clients, &unsupported, true),
            Some("Cursor".into())
        );
    }

    #[test]
    fn notification_pair_and_close_open_diffs() {
        let (method, params) = ide_connected_notification(4242);
        assert_eq!(method, "ide_connected");
        assert_eq!(params, json!({"pid": 4242}));

        let mut rpc = FakeRpc {
            calls: RefCell::default(),
            result: Some(Err("transport exploded".into())),
        };
        let ide_client = client("ide", true, None);
        // Never panics; the error is swallowed like the legacy catch.
        close_open_diffs(&mut rpc, &ide_client);
        assert_eq!(rpc.calls.borrow().len(), 1);
        assert_eq!(rpc.calls.borrow()[0].0, "closeAllDiffTabs");
        assert_eq!(rpc.calls.borrow()[0].1, json!({}));
    }

    #[test]
    fn auto_install_gates() {
        assert!(should_auto_install_extension(None, None));
        assert!(should_auto_install_extension(Some("0"), Some(true)));
        assert!(!should_auto_install_extension(None, Some(false)));
        assert!(!should_auto_install_extension(Some("true"), None));
        assert!(!should_auto_install_extension(Some("ON"), Some(true)));
    }

    #[test]
    fn select_install_ide_type_nullish_and_branching() {
        let terminals = TerminalsEnv {
            terminal: Some("cursor".into()),
            terminal_dynamic: None,
            force_code_terminal: false,
        };
        assert_eq!(
            select_install_ide_type(Some("pycharm"), &terminals),
            Some("pycharm".into())
        );
        assert_eq!(
            select_install_ide_type(None, &terminals),
            Some("cursor".into())
        );
        // '' is kept by ?? and only filtered by the truthiness gate.
        assert_eq!(
            select_install_ide_type(Some(""), &terminals),
            Some("".into())
        );

        assert_eq!(ide_install_branch(Some("vscode")), IdeInstallBranch::Vscode);
        assert_eq!(
            ide_install_branch(Some("pycharm")),
            IdeInstallBranch::Jetbrains
        );
        assert_eq!(ide_install_branch(Some("")), IdeInstallBranch::None);
        assert_eq!(ide_install_branch(Some("unknown")), IdeInstallBranch::None);
        assert_eq!(ide_install_branch(None), IdeInstallBranch::None);
    }

    #[test]
    fn vscode_followups_ordering() {
        let installed = IdeExtensionInstallationStatus {
            installed: true,
            error: None,
            installed_version: Some("2.0.0".into()),
            ide_type: "vscode".into(),
        };
        let actions = vscode_install_followups(false, &installed, false);
        assert_eq!(
            actions,
            vec![
                IdeIntegrationAction::InstallationComplete(installed.clone()),
                IdeIntegrationAction::SearchAgain,
                IdeIntegrationAction::ShowOnboarding,
            ]
        );
        // Already installed: no onboarding even when the dialog was never shown.
        let actions = vscode_install_followups(true, &installed, false);
        assert_eq!(
            actions,
            vec![
                IdeIntegrationAction::InstallationComplete(installed.clone()),
                IdeIntegrationAction::SearchAgain,
            ]
        );
        // Failed install: only the completion callback.
        let failed = install_status_from_error(Some("kaboom"), "vscode");
        let actions = vscode_install_followups(false, &failed, false);
        assert_eq!(
            actions,
            vec![IdeIntegrationAction::InstallationComplete(failed)]
        );
    }

    #[test]
    fn install_status_from_error_uses_fallback_text() {
        let status = install_status_from_error(None, "vscode");
        assert_eq!(status.error.as_deref(), Some("Installation failed"));
        let status = install_status_from_error(Some(""), "vscode");
        assert_eq!(status.error.as_deref(), Some("Installation failed"));
        let status = install_status_from_error(Some("real message"), "vscode");
        assert_eq!(status.error.as_deref(), Some("real message"));
        assert!(!status.installed);
    }

    #[test]
    fn jetbrains_followups() {
        assert_eq!(
            jetbrains_install_followups(true, false),
            vec![IdeIntegrationAction::ShowOnboarding]
        );
        assert!(jetbrains_install_followups(true, true).is_empty());
        assert!(jetbrains_install_followups(false, false).is_empty());
    }

    // ------------------------------------------------------------------
    // Background-poll decision (Round 12 Lane 4)
    // ------------------------------------------------------------------

    #[test]
    fn hint_probe_gate_matches_use_ide_status_indicator() {
        // The happy arm: external terminal, no IDE connection yet, no
        // JetBrains info, hint never shown -> legacy arms the 3s timeout.
        assert!(should_probe_ide_for_hint(false, false, None, false, 0));
        // Remote mode suppresses everything (`getIsRemoteMode()` early return).
        assert!(!should_probe_ide_for_hint(true, false, None, false, 0));
        // A supported terminal suppresses (auto-connect handles it instead).
        assert!(!should_probe_ide_for_hint(false, true, None, false, 0));
        // Any non-null IDE status suppresses (`ideStatus !== null`).
        assert!(!should_probe_ide_for_hint(
            false,
            false,
            Some("connected"),
            false,
            0
        ));
        assert!(!should_probe_ide_for_hint(
            false,
            false,
            Some("disconnected"),
            false,
            0
        ));
        // JetBrains info suppresses (its own notification exists).
        assert!(!should_probe_ide_for_hint(false, false, None, true, 0));
        // MAX_IDE_HINT_SHOW_COUNT = 5: the 5th hint is the last one shown.
        assert!(should_probe_ide_for_hint(false, false, None, false, 4));
        assert!(!should_probe_ide_for_hint(false, false, None, false, 5));
        assert!(!should_probe_ide_for_hint(false, false, None, false, 99));
    }

    #[test]
    fn hint_name_suppression_matches_temp2() {
        assert_eq!(
            ide_hint_name(Some("VS Code"), false),
            Some("VS Code".to_owned())
        );
        // Already shown in this mount -> no second hint.
        assert_eq!(ide_hint_name(Some("VS Code"), true), None);
        // `infos[0]?.name` absent -> no hint.
        assert_eq!(ide_hint_name(None, false), None);
        // Empty string is falsy in JS -> suppressed.
        assert_eq!(ide_hint_name(Some(""), false), None);
    }

    #[test]
    fn hint_decision_is_reachable_only_from_tests_until_transport_lands() {
        // The decision above must not be callable from production TUI code:
        // wiring it into `run_tui` before an `sse-ide`/`ws-ide` transport
        // exists would detect IDEs the CLI cannot connect to.
        let tty = include_str!("tty.rs");
        let start = tty.find("fn run_tui(").expect("run_tui is gone");
        let end = tty[start..]
            .find("fn is_model_picker_command(")
            .expect("end anchor is gone");
        let body = &tty[start..start + end];
        assert!(
            !body.contains("should_probe_ide_for_hint")
                && !body.contains("ide_hint_name")
                && !body.contains("discover_ide_locks"),
            "the TUI loop must not probe for IDEs while it has no IDE transport"
        );
    }

    /// `RealTcpConnectProbe` is the ONLY production implementation of the
    /// `checkIdeConnection` seam (`src/utils/ide.ts:402-433`): a successful TCP
    /// connect is true, a refused port is false, and an out-of-range port is
    /// false without a dial. Every other IDE test injects a fake probe, so
    /// without this test the shipped `/ide` connection check (`commands.rs`)
    /// and the stale-lockfile cleanup could both be wired to a probe that never
    /// connects.
    #[test]
    fn real_tcp_probe_accepts_a_listener_and_rejects_a_closed_port() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = f64::from(listener.local_addr().unwrap().port());
        let accept = std::thread::spawn(move || {
            let _ = listener.accept();
        });
        let probe = RealTcpConnectProbe;
        assert!(
            probe.can_connect("127.0.0.1", port, 500),
            "a bound loopback listener must be reachable"
        );
        accept.join().unwrap();

        assert!(
            !probe.can_connect("127.0.0.1", port, 200),
            "the port must be closed once the listener is dropped"
        );
        for invalid in [f64::NAN, -1.0, 65_536.0, f64::INFINITY] {
            assert!(
                !probe.can_connect("127.0.0.1", invalid, 10),
                "port {invalid} is outside 0..=65535"
            );
        }
    }

    /// `checkIdeConnection(host, port[, timeout])` forwards the caller's
    /// timeout unchanged (legacy defaults to 500 ms at the call site, not in
    /// the probe) and preserves a negative answer. Driven through the trait so
    /// the test does not depend on a real socket's timing.
    #[test]
    fn check_ide_connection_forwards_the_timeout_and_the_answer() {
        struct Recorder {
            seen: std::cell::Cell<Option<(String, f64, u64)>>,
            answer: bool,
        }
        impl TcpConnectProbe for Recorder {
            fn can_connect(&self, host: &str, port: f64, timeout_ms: u64) -> bool {
                self.seen.set(Some((host.to_owned(), port, timeout_ms)));
                self.answer
            }
        }
        let recorder = Recorder {
            seen: std::cell::Cell::new(None),
            answer: true,
        };
        assert!(check_ide_connection("127.0.0.1", 12_345.0, 750, &recorder));
        assert_eq!(
            recorder.seen.take(),
            Some(("127.0.0.1".to_owned(), 12_345.0, 750))
        );

        let refused = Recorder {
            seen: std::cell::Cell::new(None),
            answer: false,
        };
        assert!(!check_ide_connection("127.0.0.1", 12_345.0, 500, &refused));
        assert_eq!(
            refused.seen.take(),
            Some(("127.0.0.1".to_owned(), 12_345.0, 500))
        );
    }
    // ------------------------------------------------------------------
    // terminal detection chain (`src/utils/env.ts:143-242`)
    // ------------------------------------------------------------------

    /// `detectTerminal()` as an env lookup, so the ordering can be pinned.
    fn terminal_for(pairs: &[(&str, &str)]) -> Option<String> {
        detect_terminal_env_with(&|name: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_string())
        })
        .terminal
    }

    /// `env.ts:189-191` — `TERM_PROGRAM` is returned verbatim once the
    /// higher-priority arms miss. On Windows this is the arm that matters,
    /// and it is what feeds `getTerminalIdeType()`.
    #[test]
    fn terminal_detection_returns_term_program_verbatim() {
        assert_eq!(
            terminal_for(&[("TERM_PROGRAM", "vscode")]),
            Some("vscode".to_string())
        );
        // A name that is not in `supportedIdeConfigs` still flows through
        // `detectTerminal`; it is `get_terminal_ide_type` that rejects it.
        assert_eq!(
            terminal_for(&[("TERM_PROGRAM", "Apple_Terminal")]),
            Some("Apple_Terminal".to_string())
        );
        assert_eq!(terminal_for(&[]), None);
    }

    /// `env.ts:144-154` — `CURSOR_TRACE_ID` and the `VSCODE_GIT_ASKPASS_MAIN`
    /// substrings are checked **before** `TERM_PROGRAM`, because
    /// Cursor/Windsurf/antigravity report `TERM_PROGRAM=vscode` under WSL.
    /// Ordering this wrong would report plain `vscode` for a Cursor terminal.
    #[test]
    fn terminal_detection_prefers_askpass_over_term_program() {
        assert_eq!(
            terminal_for(&[("CURSOR_TRACE_ID", "1"), ("TERM_PROGRAM", "vscode")]),
            Some("cursor".to_string()),
            "CURSOR_TRACE_ID (env.ts:144) wins over TERM_PROGRAM (env.ts:189)"
        );
        assert_eq!(
            terminal_for(&[
                ("VSCODE_GIT_ASKPASS_MAIN", "/usr/share/cursor/cursor"),
                ("TERM_PROGRAM", "vscode"),
            ]),
            Some("cursor".to_string())
        );
        assert_eq!(
            terminal_for(&[
                ("VSCODE_GIT_ASKPASS_MAIN", "/opt/windsurf/windsurf"),
                ("TERM_PROGRAM", "vscode"),
            ]),
            Some("windsurf".to_string())
        );
        assert_eq!(
            terminal_for(&[
                ("VSCODE_GIT_ASKPASS_MAIN", "/opt/antigravity/antigravity"),
                ("TERM_PROGRAM", "vscode"),
            ]),
            Some("antigravity".to_string())
        );
        // An askpass path matching none of the three falls through to the
        // bundle/TERM_PROGRAM tail rather than yielding `None`.
        assert_eq!(
            terminal_for(&[
                ("VSCODE_GIT_ASKPASS_MAIN", "/usr/share/code/code"),
                ("TERM_PROGRAM", "vscode"),
            ]),
            Some("vscode".to_string())
        );
    }

    /// `env.ts:155-169` — the `__CFBundleIdentifier` arm, with `jetbrains`
    /// ordered before `androidstudio` and the exact Google Studio bundle id
    /// taking its own branch.
    #[test]
    fn terminal_detection_reads_the_bundle_identifier() {
        assert_eq!(
            terminal_for(&[
                ("__CFBundleIdentifier", "com.jetbrains.pycharm"),
                ("TERM_PROGRAM", "Apple_Terminal"),
            ]),
            Some("pycharm".to_string())
        );
        assert_eq!(
            terminal_for(&[
                ("__CFBundleIdentifier", "com.google.android.studio"),
                ("TERM_PROGRAM", "Apple_Terminal"),
            ]),
            Some("androidstudio".to_string())
        );
        // `vscodium` is its own key (`env.ts:156`), not part of the list.
        assert_eq!(
            terminal_for(&[("__CFBundleIdentifier", "com.vscodium")]),
            Some("codium".to_string())
        );
        // Desktop Visual Studio (`env.ts:166-169`) is not VS Code.
        assert_eq!(
            terminal_for(&[("VisualStudioVersion", "17.0"), ("TERM_PROGRAM", "vscode"),]),
            Some("visualstudio".to_string())
        );
    }

    /// `env.ts:180-187` — `TERM` is consulted before `TERM_PROGRAM`, so a
    /// `TERM=kitty` + `TERM_PROGRAM=vscode` terminal reports the terminal.
    #[test]
    fn terminal_detection_reads_term_before_term_program() {
        assert_eq!(
            terminal_for(&[("TERM", "xterm-kitty"), ("TERM_PROGRAM", "vscode")]),
            Some("kitty".to_string())
        );
        assert_eq!(
            terminal_for(&[("TERM", "xterm-ghostty"), ("TERM_PROGRAM", "vscode")]),
            Some("ghostty".to_string())
        );
    }

    /// `env.ts:172-178` + `envDynamic.ts:114-129` — the JedieTerm arm returns
    /// `pycharm` for BOTH `terminal` and `terminal_dynamic`, and
    /// `getTerminalIdeType()` then reports `pycharm` because it is a
    /// JetBrains key in `supportedIdeConfigs`.
    #[test]
    fn terminal_detection_jetbrains_emulator_is_pycharm_end_to_end() {
        let env = detect_terminal_env_with(&|name: &str| {
            if name == "TERMINAL_EMULATOR" {
                Some("JetBrains-JediTerm".to_string())
            } else {
                None
            }
        });
        assert_eq!(env.terminal.as_deref(), Some("pycharm"));
        assert_eq!(env.terminal_dynamic.as_deref(), Some("pycharm"));
        assert!(is_supported_jetbrains_terminal(&env));
        assert_eq!(get_terminal_ide_type(&env), Some("pycharm".to_string()));
    }

    /// `getTerminalIdeType()` returns `env.terminal` even when only
    /// `FORCE_CODE_TERMINAL` opened the gate, and returns `None` when nothing
    /// opened it (`ide.ts:287-292`).
    #[test]
    fn terminal_ide_type_gate_matches_legacy() {
        let done = detect_terminal_env_with(&|name: &str| {
            if name == "TERM_PROGRAM" {
                Some("vscode".to_string())
            } else {
                None
            }
        });
        assert_eq!(get_terminal_ide_type(&done), Some("vscode".to_string()));

        let forced = detect_terminal_env_with(&|name: &str| {
            if name == "FORCE_CODE_TERMINAL" {
                Some("1".to_string())
            } else {
                None
            }
        });
        assert!(is_supported_terminal(&forced));
        assert_eq!(
            get_terminal_ide_type(&forced),
            None,
            "FORCE_CODE_TERMINAL opens the gate but supplies no terminal name (ide.ts:288-291)"
        );

        let idle = detect_terminal_env_with(&|_: &str| None);
        assert!(!is_supported_terminal(&idle));
        assert_eq!(get_terminal_ide_type(&idle), None);
    }

    // ------------------------------------------------------------------
    // JetBrains plugin detection, production binding
    // (`src/utils/jetbrains.ts` via `isIDEExtensionInstalled`, `ide.ts:873-875`)
    // ------------------------------------------------------------------

    /// `jetbrains_plugin_installed_from_env` binds `buildCommonPluginDirectoryPaths`
    /// (`jetbrains.ts:29-88`) to the real env. On Windows the three base dirs
    /// are `%APPDATA%\JetBrains`, `%LOCALAPPDATA%\JetBrains`, `%APPDATA`
    /// (`jetbrains.ts:54-63`), and the plugin counts as installed only when
    /// `<IDE dir>\plugins\claude-code-jetbrains-plugin` exists
    /// (`jetbrains.ts:114-117`, `:134-148`).
    #[test]
    fn jetbrains_plugin_installed_from_env_uses_appdata_and_the_plugins_dir() {
        let mut env = win_env();
        env.node_platform = "win32";
        env.home_dir = "C:\\Users\\u".to_string();
        env.appdata = Some("D:\\Roam".to_string());
        env.localappdata = Some("D:\\Local".to_string());

        let fs = FakeFs::default();
        fs.dir("D:\\Roam\\JetBrains", &[("PyCharm2024.1", true, false)]);
        fs.mtimes.borrow_mut().insert(
            "D:\\Roam\\JetBrains\\PyCharm2024.1\\plugins".to_string(),
            1.0,
        );

        // The `plugins` dir exists but the plugin directory does not.
        assert!(!jetbrains_plugin_installed_from_env("pycharm", &env, &fs));

        fs.mtimes.borrow_mut().insert(
            "D:\\Roam\\JetBrains\\PyCharm2024.1\\plugins\\claude-code-jetbrains-plugin".to_string(),
            1.0,
        );
        assert!(jetbrains_plugin_installed_from_env("pycharm", &env, &fs));

        // A non-JetBrains name has no directory patterns, so the scan is empty
        // (`jetbrains.ts:32-35`) even though the fs holds a matching tree.
        assert!(!jetbrains_plugin_installed_from_env("vscode", &env, &fs));

        // APPDATA/LOCALAPPDATA falling back to `%USERPROFILE%\AppData\...`
        // (`jetbrains.ts:37-39`).
        let mut fallback = env.clone();
        fallback.appdata = None;
        fallback.localappdata = None;
        let fallback_fs = FakeFs::default();
        fallback_fs.dir(
            "C:\\Users\\u\\AppData\\Roaming\\JetBrains",
            &[("PyCharm2024.2", true, false)],
        );
        // `<dir>\plugins` must exist for the IDE directory to be found at
        // all (`jetbrains.ts:114-117`), then the plugin inside it.
        fallback_fs.mtimes.borrow_mut().insert(
            "C:\\Users\\u\\AppData\\Roaming\\JetBrains\\PyCharm2024.2\\plugins".to_string(),
            1.0,
        );
        fallback_fs.mtimes.borrow_mut().insert(
            "C:\\Users\\u\\AppData\\Roaming\\JetBrains\\PyCharm2024.2\\plugins\\claude-code-jetbrains-plugin"
                .to_string(),
            1.0,
        );
        assert!(jetbrains_plugin_installed_from_env(
            "pycharm",
            &fallback,
            &fallback_fs
        ));
    }

    /// `isJetBrainsPluginInstalledCached` (`jetbrains.ts:171-180`): the second
    /// call with `force_refresh: false` must not touch the fs, and
    /// `force_refresh: true` must re-probe. A `FakeFs` is a fixed snapshot, so
    /// the probe count is what proves the memoization.
    #[test]
    fn jetbrains_plugin_cache_from_env_short_circuits_the_scan() {
        use std::cell::Cell;
        struct CountingFs {
            inner: FakeFs,
            scans: Cell<usize>,
        }
        impl IdeFsProbe for CountingFs {
            fn readdir(&self, path: &str) -> Result<Vec<DirEntryInfo>, FsError> {
                self.scans.set(self.scans.get() + 1);
                self.inner.readdir(path)
            }
            fn stat_mtime_ms(&self, path: &str) -> Result<f64, FsError> {
                self.inner.stat_mtime_ms(path)
            }
            fn read_file(&self, path: &str) -> Result<String, FsError> {
                self.inner.read_file(path)
            }
            fn unlink(&self, path: &str) -> Result<(), FsError> {
                self.inner.unlink(path)
            }
        }

        let mut env = win_env();
        env.node_platform = "win32";
        env.home_dir = "C:\\Users\\u".to_string();
        env.appdata = Some("D:\\Roam".to_string());
        env.localappdata = Some("D:\\Local".to_string());

        let fs = CountingFs {
            inner: FakeFs::default(),
            scans: Cell::new(0),
        };
        fs.inner
            .dir("D:\\Roam\\JetBrains", &[("PyCharm2024.1", true, false)]);
        fs.inner.mtimes.borrow_mut().insert(
            "D:\\Roam\\JetBrains\\PyCharm2024.1\\plugins".to_string(),
            1.0,
        );

        let mut cache = JetBrainsPluginCache::new();
        // First call scans: three base dirs, one of which reads.
        assert!(!jetbrains_plugin_installed_cached_from_env(
            &mut cache, "pycharm", false, &env, &fs
        ));
        let after_first = fs.scans.get();
        assert!(
            after_first > 0,
            "the first lookup must reach the filesystem"
        );

        // Cached: no further reads.
        assert!(!jetbrains_plugin_installed_cached_from_env(
            &mut cache, "pycharm", false, &env, &fs
        ));
        assert_eq!(
            fs.scans.get(),
            after_first,
            "a non-forced hit must not re-scan (jetbrains.ts:157-161)"
        );

        // Forced: re-scans.
        assert!(!jetbrains_plugin_installed_cached_from_env(
            &mut cache, "pycharm", true, &env, &fs
        ));
        assert!(
            fs.scans.get() > after_first,
            "force_refresh must re-scan (jetbrains.ts:175-179)"
        );
    }

    /// `isIDEExtensionInstalled` (`ide.ts:852-877`) routes a JetBrains IDE to
    /// the plugin scan; the wiring is what makes that reachable from the
    /// production gate rather than only from a hand-built closure.
    #[test]
    fn is_ide_extension_installed_reaches_the_jetbrains_scan() {
        let mut env = win_env();
        env.node_platform = "win32";
        env.home_dir = "C:\\Users\\u".to_string();
        env.appdata = Some("D:\\Roam".to_string());
        env.localappdata = Some("D:\\Local".to_string());

        let fs = FakeFs::default();
        fs.dir("D:\\Roam\\JetBrains", &[("PyCharm2024.1", true, false)]);
        fs.mtimes.borrow_mut().insert(
            "D:\\Roam\\JetBrains\\PyCharm2024.1\\plugins".to_string(),
            1.0,
        );

        let runner = FakeRunner::default();
        // `is_ide_extension_installed` takes the probe as `&dyn Fn`, so the
        // memo has to be interior-mutable rather than a captured `&mut`.
        // That is the seam's shape, not a test convenience: legacy's cache is a
        // module-level mutable object that every call site mutates in place
        // (`ide.ts:876-880` + `jetbrains.ts:147-160`).
        let cache = std::cell::RefCell::new(JetBrainsPluginCache::new());

        // Not installed yet.
        assert!(!is_ide_extension_installed(
            "pycharm",
            &env,
            &runner,
            &fs,
            &|name: &str| jetbrains_plugin_installed_cached_from_env(
                &mut cache.borrow_mut(),
                name,
                false,
                &env,
                &fs
            ),
        ));

        fs.mtimes.borrow_mut().insert(
            "D:\\Roam\\JetBrains\\PyCharm2024.1\\plugins\\claude-code-jetbrains-plugin".to_string(),
            1.0,
        );
        // A fresh memo: the point is that the *second* call re-scans the
        // directory, not that it reuses the first call's miss.
        cache.replace(JetBrainsPluginCache::new());
        assert!(is_ide_extension_installed(
            "pycharm",
            &env,
            &runner,
            &fs,
            &|name: &str| jetbrains_plugin_installed_cached_from_env(
                &mut cache.borrow_mut(),
                name,
                false,
                &env,
                &fs
            ),
        ));
        // The JetBrains arm shells out to nothing (`ide.ts:873-875`).
        assert_eq!(runner.call_count(), 0);
    }

    // ------------------------------------------------------------------
    // host-IP detection (`ide.ts:1353-1390`)
    // ------------------------------------------------------------------

    fn wsl_env() -> IdeEnv {
        let mut env = win_env();
        env.platform_wsl = true;
        env.wsl_distro_name = Some("Ubuntu".to_string());
        // The local (WSL) side: posix paths.
        env.host_windows = false;
        env.cwd_host = "/home/u/work".to_string();
        env.cwd_original = "/home/u/work".to_string();
        env
    }

    /// `ide.ts:1359-1361` — off WSL, or with a non-Windows IDE, the answer is
    /// loopback and the route lookup never runs. This is the only reachable
    /// arm on a native Windows host, and the test pins that no shell command
    /// is issued there.
    #[test]
    fn detect_host_ip_is_loopback_off_wsl_or_for_a_local_ide() {
        // Native Windows host.
        let env = win_env();
        let shell = FakeShell::default();
        let tcp = FakeTcp::default();
        assert_eq!(
            detect_host_ip(true, 5000.0, &env, &shell, &tcp),
            "127.0.0.1"
        );
        assert!(
            shell.calls.borrow().is_empty(),
            "no `ip route` shell-out on a native Windows host (ide.ts:1359-1361)"
        );

        // WSL host but the IDE runs inside WSL.
        let env = wsl_env();
        let shell = FakeShell::default();
        assert_eq!(
            detect_host_ip(false, 5000.0, &env, &shell, &tcp),
            "127.0.0.1"
        );
        assert!(
            shell.calls.borrow().is_empty(),
            "a WSL-local IDE uses loopback (ide.ts:1359)"
        );
    }

    /// `ide.ts:1362-1384` — WSL + Windows IDE: the gateway from
    /// `ip route show | grep -i default` is used **only if** the port answers
    /// on it; otherwise loopback. Returning the gateway unconditionally would
    /// point the MCP client at a dead host.
    #[test]
    fn detect_host_ip_uses_the_gateway_only_when_the_port_answers() {
        let env = wsl_env();
        let shell = FakeShell::with(&[(
            "ip route show | grep -i default",
            ExecResult::ok("default via 172.29.240.1 dev eth0 proto kernel\n"),
        )]);

        // Port answers on the gateway -> gateway.
        let mut reachable = FakeTcp::default();
        reachable.open.push(("172.29.240.1".to_string(), 5000.0));
        assert_eq!(
            detect_host_ip(true, 5000.0, &env, &shell, &reachable),
            "172.29.240.1"
        );
        assert_eq!(
            reachable.calls.borrow()[0],
            ("172.29.240.1".to_string(), 5000.0, 500),
            "the gateway check uses checkIdeConnection's 500ms default (ide.ts:405)"
        );

        // Port dead on the gateway -> loopback fallback.
        let dead = FakeTcp::default();
        assert_eq!(
            detect_host_ip(true, 5000.0, &env, &shell, &dead),
            "127.0.0.1",
            "unreachable gateway falls back (ide.ts:1386-1387)"
        );
    }

    /// `ide.ts:1355-1357` — `CLAUDE_CODE_IDE_HOST_OVERRIDE` wins outright,
    /// before any platform or route logic.
    #[test]
    fn detect_host_ip_override_wins_over_the_gateway() {
        let mut env = wsl_env();
        env.ide_host_override = Some("10.1.2.3".to_string());
        let shell = FakeShell::with(&[(
            "ip route show | grep -i default",
            ExecResult::ok("default via 172.29.240.1 dev eth0\n"),
        )]);
        let mut tcp = FakeTcp::default();
        tcp.open.push(("172.29.240.1".to_string(), 5000.0));
        assert_eq!(detect_host_ip(true, 5000.0, &env, &shell, &tcp), "10.1.2.3");
        assert!(shell.calls.borrow().is_empty());
        assert!(tcp.calls.borrow().is_empty());

        // Empty string is falsy in legacy (`if (process.env....)`), so it does
        // NOT count as an override.
        let mut blank = wsl_env();
        blank.ide_host_override = Some(String::new());
        assert_eq!(
            detect_host_ip(false, 5000.0, &blank, &shell, &tcp),
            "127.0.0.1"
        );
    }

    // ------------------------------------------------------------------
    // WSL legs of detectIDEs / cleanup (`ide.ts:465-515`, `:710-735`)
    // ------------------------------------------------------------------

    /// `ide.ts:710-735` — with a Windows-side IDE under WSL, the distro must
    /// match and the `wslpath -u` conversion is what makes the workspace
    /// folder comparable to the local cwd. Without this leg a
    /// `\\wsl$\Ubuntu\home\u\work` folder can never contain `/home/u/work`,
    /// so every Windows-IDE lockfile would look invalid.
    #[test]
    fn detect_ides_wsl_converts_a_windows_workspace_path() {
        let mut env = wsl_env();
        env.cwd_original = "/home/u/work".to_string();
        env.cwd_host = "/home/u/work".to_string();

        let mut fixture = DetectFixture::new(env.clone());
        // wslpath -u turns the UNC path into the local path the cwd lives on.
        fixture.runner = FakeRunner::with(&[("wslpath", ExecResult::ok("/home/u/work\n"))]);
        let mut info = lockfile(7000.0, json!(["\\\\wsl$\\Ubuntu\\home\\u\\work"]));
        info.as_mut().unwrap().running_in_windows = true;

        let outcome = fixture.run(false, vec![info.clone()]);
        assert_eq!(
            outcome.ides.len(),
            1,
            "the converted path contains the cwd (ide.ts:730-735)"
        );
        assert_eq!(outcome.ides[0].port, 7000.0);
        assert_eq!(
            fixture.runner.call_count(),
            1,
            "`wslpath -u` is invoked exactly once (ide.ts:731-734)"
        );

        // Same path without `runningInWindows`: the WSL leg is skipped, so no
        // conversion happens and the UNC path does not contain the cwd.
        let mut fixture = DetectFixture::new(env);
        fixture.runner = FakeRunner::with(&[("wslpath", ExecResult::ok("/home/u/work\n"))]);
        let mut local_info = lockfile(7001.0, json!(["\\\\wsl$\\Ubuntu\\home\\u\\work"]));
        local_info.as_mut().unwrap().running_in_windows = false;
        assert!(fixture.run(false, vec![local_info]).ides.is_empty());
        assert_eq!(
            fixture.runner.call_count(),
            0,
            "the WSL leg is gated on runningInWindows (ide.ts:711-714)"
        );
    }

    /// `ide.ts:716-718` — a UNC path naming a *different* distro is rejected
    /// before any conversion is attempted.
    #[test]
    fn detect_ides_wsl_rejects_a_foreign_distro_before_converting() {
        let mut env = wsl_env();
        env.cwd_original = "/home/u/work".to_string();
        env.cwd_host = "/home/u/work".to_string();

        let mut fixture = DetectFixture::new(env);
        fixture.runner = FakeRunner::with(&[("wslpath", ExecResult::ok("/home/u/work\n"))]);
        let mut info = lockfile(7002.0, json!(["\\\\wsl$\\Debian\\home\\u\\work"]));
        info.as_mut().unwrap().running_in_windows = true;

        let outcome = fixture.run(false, vec![info]);
        assert!(
            outcome.ides.is_empty(),
            "a Debian UNC path cannot match an Ubuntu host (ide.ts:716-718)"
        );
        assert_eq!(
            fixture.runner.call_count(),
            0,
            "the distro gate returns before `wslpath` runs (ide.ts:716-718)"
        );
    }

    /// `ide.ts:465-503` — `getIdeLockfilesPaths` is exactly one path off WSL,
    /// and adds the Windows profile plus the `/mnt/c/Users` scan on WSL.
    #[test]
    fn ide_lockfile_paths_adds_the_windows_sources_only_on_wsl() {
        // Native Windows host: one path, no fs or runner traffic.
        let env = win_env();
        let fs = FakeFs::default();
        let runner = FakeRunner::default();
        let mut log = |_: &str| {};
        assert_eq!(
            get_ide_lockfiles_paths(&env, &fs, &runner, &mut log),
            vec!["C:\\home\\.doge\\ide".to_string()]
        );
        assert_eq!(runner.call_count(), 0);

        // WSL host: home/ide, then $USERPROFILE via wslpath, then one entry
        // per non-system user under /mnt/c/Users.
        let mut env = wsl_env();
        env.claude_config_home_dir = "/home/u/.doge".to_string();
        env.userprofile = Some("C:\\Users\\u".to_string());
        let fs = FakeFs::default();
        fs.dir(
            "/mnt/c/Users",
            &[
                ("u", true, false),
                ("Public", true, false),
                ("Default", true, false),
                ("desktop.ini", false, false),
                ("linkuser", true, true),
            ],
        );
        let runner = FakeRunner::with(&[("wslpath", ExecResult::ok("/mnt/c/Users/u\n"))]);
        let paths = get_ide_lockfiles_paths(&env, &fs, &runner, &mut log);
        assert_eq!(
            paths,
            vec![
                "/home/u/.doge/ide".to_string(),
                "/mnt/c/Users/u/.claude/ide".to_string(),
                "/mnt/c/Users/u/.claude/ide".to_string(),
                "/mnt/c/Users/linkuser/.claude/ide".to_string(),
            ],
            "system profiles are skipped and symlinks are kept (ide.ts:487-503)"
        );
    }

    /// `ide.ts:546-561` — a dead pid removes the lockfile off WSL, but on WSL
    /// the pid is unreliable (the IDE is a Windows process) so the port must
    /// also be dead. Deleting on the pid alone would drop a live integration.
    #[test]
    fn cleanup_on_wsl_requires_the_port_to_be_dead_before_unlinking() {
        fn setup() -> (FakeFs, FakeProcess) {
            let fs = FakeFs::default();
            fs.dir("C:\\home\\.doge\\ide", &[("5000.lock", false, false)]);
            fs.file(
                "C:\\home\\.doge\\ide\\5000.lock",
                "{\"pid\":4242,\"workspaceFolders\":[\"C:\\\\work\"]}",
            );
            fs.mtimes
                .borrow_mut()
                .insert("C:\\home\\.doge\\ide\\5000.lock".to_string(), 1.0);
            (fs, FakeProcess { running: vec![] })
        }

        // Off WSL: dead pid is enough, the port is never probed.
        let mut env = win_env();
        env.claude_config_home_dir = "C:\\home\\.doge".to_string();
        let (fs, process) = setup();
        let runner = FakeRunner::default();
        let shell = FakeShell::default();
        let connector = FakeTcp::default();
        let mut log = |_: &str| {};
        cleanup_stale_ide_lockfiles(&env, &fs, &runner, &shell, &process, &connector, &mut log);
        assert_eq!(
            fs.unlinked.borrow().as_slice(),
            &["C:\\home\\.doge\\ide\\5000.lock"]
        );
        assert!(connector.calls.borrow().is_empty());

        // WSL + port still answering: the lockfile is KEPT.
        env.platform_wsl = true;
        let (fs, process) = setup();
        let mut connector = FakeTcp::default();
        connector.open.push(("127.0.0.1".to_string(), 5000.0));
        cleanup_stale_ide_lockfiles(&env, &fs, &runner, &shell, &process, &connector, &mut log);
        assert!(
            fs.unlinked.borrow().is_empty(),
            "a dead pid with a live port must survive on WSL (ide.ts:549-560)"
        );
        assert_eq!(connector.calls.borrow().len(), 1);
        assert_eq!(connector.calls.borrow()[0].2, 500);

        // WSL + port dead: deleted.
        let (fs, process) = setup();
        let connector = FakeTcp::default();
        cleanup_stale_ide_lockfiles(&env, &fs, &runner, &shell, &process, &connector, &mut log);
        assert_eq!(
            fs.unlinked.borrow().as_slice(),
            &["C:\\home\\.doge\\ide\\5000.lock"]
        );
    }

    #[test]
    fn jetbrains_plugin_directories_match_legacy_per_platform() {
        assert_eq!(
            jetbrains_ide_dir_patterns("PyCharm").to_vec(),
            vec!["PyCharm"]
        );
        assert_eq!(
            jetbrains_ide_dir_patterns("intellij").to_vec(),
            vec!["IntelliJIdea", "IdeaIC"]
        );
        assert!(jetbrains_ide_dir_patterns("vscode").is_empty());

        assert!(
            jetbrains_plugin_directory_paths("vscode", "win32", "C:\\Users\\u", None, None)
                .is_empty()
        );
        assert_eq!(
            jetbrains_plugin_directory_paths(
                "pycharm",
                "win32",
                "C:\\Users\\u",
                Some("D:\\Roam"),
                Some("D:\\Local")
            ),
            vec!["D:\\Roam\\JetBrains", "D:\\Local\\JetBrains", "D:\\Roam"]
        );
        assert_eq!(
            jetbrains_plugin_directory_paths("androidstudio", "win32", "C:\\Users\\u", None, None),
            vec![
                "C:\\Users\\u\\AppData\\Roaming\\JetBrains",
                "C:\\Users\\u\\AppData\\Local\\JetBrains",
                "C:\\Users\\u\\AppData\\Roaming",
                "C:\\Users\\u\\AppData\\Local\\Google",
            ]
        );
        assert_eq!(
            jetbrains_plugin_directory_paths("pycharm", "darwin", "/Users/u", None, None),
            vec![
                "/Users/u/Library/Application Support/JetBrains",
                "/Users/u/Library/Application Support",
            ]
        );
        assert_eq!(
            jetbrains_plugin_directory_paths("intellij", "linux", "/home/u", None, None),
            vec![
                "/home/u/.config/JetBrains",
                "/home/u/.local/share/JetBrains",
                "/home/u/.IntelliJIdea",
                "/home/u/.IdeaIC",
            ]
        );
        assert_eq!(
            jetbrains_plugin_directory_paths("androidstudio", "linux", "/home/u", None, None),
            vec![
                "/home/u/.config/JetBrains",
                "/home/u/.local/share/JetBrains",
                "/home/u/.AndroidStudio",
                "/home/u/.config/Google",
            ]
        );
        assert!(
            jetbrains_plugin_directory_paths("pycharm", "freebsd", "/home/u", None, None)
                .is_empty()
        );
    }

    #[test]
    fn jetbrains_plugin_detection_uses_prefixes_and_the_plugins_dir() {
        let fs = FakeFs::default();
        fs.dir(
            "C:\\Roam\\JetBrains",
            &[
                ("PyCharm2024.1", true, false),
                ("PyCharmOther", false, false),
                ("IdeaIC2024", false, true),
            ],
        );
        fs.dir("C:\\Local\\JetBrains", &[("PyCharm2024.2", true, false)]);
        fs.mtimes.borrow_mut().insert(
            "C:\\Roam\\JetBrains\\PyCharm2024.1\\plugins".to_string(),
            1.0,
        );
        fs.mtimes.borrow_mut().insert(
            "C:\\Local\\JetBrains\\PyCharm2024.2\\plugins".to_string(),
            2.0,
        );
        let dirs = vec![
            "C:\\Roam\\JetBrains".to_string(),
            "C:\\Local\\JetBrains".to_string(),
            "C:\\Missing".to_string(),
        ];
        assert_eq!(
            detect_jetbrains_plugin_directories("pycharm", &dirs, "win32", &fs),
            vec![
                "C:\\Roam\\JetBrains\\PyCharm2024.1\\plugins",
                "C:\\Local\\JetBrains\\PyCharm2024.2\\plugins",
            ]
        );
        assert!(!is_jetbrains_plugin_installed(
            "pycharm", &dirs, "win32", &fs
        ));
        fs.mtimes.borrow_mut().insert(
            "C:\\Roam\\JetBrains\\PyCharm2024.1\\plugins\\claude-code-jetbrains-plugin".to_string(),
            1.0,
        );
        assert!(is_jetbrains_plugin_installed(
            "pycharm", &dirs, "win32", &fs
        ));

        let linux = FakeFs::default();
        linux.dir(
            "/home/u/.config/JetBrains",
            &[("PyCharm2024.1", true, false)],
        );
        assert_eq!(
            detect_jetbrains_plugin_directories(
                "pycharm",
                &["/home/u/.config/JetBrains".to_string()],
                "linux",
                &linux
            ),
            vec!["/home/u/.config/JetBrains/PyCharm2024.1"]
        );
    }

    #[test]
    fn jetbrains_plugin_cache_reuses_until_forced() {
        let calls = std::cell::Cell::new(0);
        let probe = |_name: &str| {
            calls.set(calls.get() + 1);
            calls.get() > 1
        };
        let mut cache = JetBrainsPluginCache::new();
        assert!(!cache.is_installed("pycharm", false, &probe));
        assert!(!cache.is_installed("pycharm", false, &probe));
        assert_eq!(calls.get(), 1);
        assert!(cache.is_installed("pycharm", true, &probe));
        assert_eq!(calls.get(), 2);
        assert!(cache.is_installed("pycharm", false, &probe));
        assert_eq!(calls.get(), 2);
        cache.clear();
        assert!(cache.is_installed("pycharm", false, &probe));
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn wsl_path_conversion_matches_legacy() {
        assert!(check_wsl_distro_match(
            "\\\\wsl.localhost\\Ubuntu\\home\\u",
            "Ubuntu"
        ));
        assert!(check_wsl_distro_match(
            "\\\\wsl$\\Ubuntu\\home\\u",
            "Ubuntu"
        ));
        assert!(!check_wsl_distro_match(
            "\\\\wsl$\\Debian\\home\\u",
            "Ubuntu"
        ));
        assert!(check_wsl_distro_match("\\\\wsl$\\", "Ubuntu"));

        let runner = FakeRunner::with(&[("wslpath", ExecResult::ok("/mnt/c/Users/u\n"))]);
        let converter = WindowsToWslConverter::new(Some("Ubuntu"));
        assert_eq!(
            converter.to_local_path("C:\\Users\\u", &runner),
            "/mnt/c/Users/u"
        );
        assert_eq!(runner.call_count(), 1);
        assert_eq!(
            runner.calls.borrow()[0],
            (
                "wslpath".to_string(),
                vec!["-u".to_string(), "C:\\Users\\u".to_string()]
            )
        );

        let other = FakeRunner::with(&[("wslpath", ExecResult::ok("/mnt/d/x"))]);
        assert_eq!(
            converter.to_local_path("\\\\wsl$\\Debian\\home\\u", &other),
            "\\\\wsl$\\Debian\\home\\u"
        );
        assert_eq!(other.call_count(), 0);

        let failing = FakeRunner::default();
        let bare = WindowsToWslConverter::new(None);
        assert_eq!(
            bare.to_local_path("C:\\Users\\u", &failing),
            "/mnt/c/Users/u"
        );
        assert_eq!(bare.to_local_path("D:/x/y", &failing), "/mnt/d/x/y");
        assert_eq!(
            bare.to_local_path("relative\\path", &failing),
            "relative/path"
        );
        assert_eq!(bare.to_local_path("", &failing), "");
        assert_eq!(
            bare.to_local_path(
                "C:\\Users\\u",
                &FakeRunner::with(&[(
                    "wslpath",
                    ExecResult {
                        code: 0,
                        stdout: "/mnt/c/Users/u".to_string(),
                        stderr: String::new(),
                        error: "spawn failed".to_string(),
                    },
                )])
            ),
            "/mnt/c/Users/u"
        );

        let to_ide_runner =
            FakeRunner::with(&[("wslpath", ExecResult::ok("C:\\Users\\u\\a.txt\n"))]);
        assert_eq!(
            bare.to_ide_path("/home/u/a.txt", &to_ide_runner),
            "C:\\Users\\u\\a.txt"
        );
        assert_eq!(bare.to_ide_path("/home/u/a.txt", &failing), "/home/u/a.txt");
        assert_eq!(bare.to_ide_path("", &failing), "");
    }
}

/// The IDE-caller half of the port: selection context, diagnostics subscription
/// and diff open. Kept apart from the hashing/lockfile tests above so the
/// production bindings and their fakes read as one story.
#[cfg(test)]
mod ide_caller_tests {
    use super::*;
    use serde_json::json;
    use std::collections::VecDeque;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn client() -> McpClientView {
        ide_client_view("ide")
    }

    fn dialog_content(payload: Value) -> Value {
        json!([{ "type": "text", "text": payload.to_string() }])
    }

    #[derive(Default)]
    struct RecordingRpc {
        calls: Vec<(String, Value)>,
        responses: VecDeque<Result<Value, String>>,
    }

    impl RecordingRpc {
        fn with(responses: Vec<Result<Value, String>>) -> Self {
            Self {
                calls: Vec::new(),
                responses: responses.into(),
            }
        }
    }

    impl IdeRpc for RecordingRpc {
        fn call_ide_rpc(
            &mut self,
            method: &str,
            params: Value,
            _client: &McpClientView,
        ) -> Result<Value, String> {
            self.calls.push((method.to_owned(), params));
            self.responses
                .pop_front()
                .unwrap_or(Ok(Value::Array(Vec::new())))
        }
    }

    // -- selection context --------------------------------------------------

    #[test]
    fn selection_changed_uses_legacy_line_count_rule() {
        let params = json!({
            "selection": {
                "start": { "line": 4, "character": 2 },
                "end": { "line": 7, "character": 9 }
            },
            "text": "let x = 1;",
            "filePath": r"C:\work\src\a.rs"
        });
        let selection = parse_selection_changed(&params).expect("selection");
        assert_eq!(selection.line_start, Some(4.0));
        assert_eq!(selection.line_count, 4.0);
        assert_eq!(selection.line_end(), Some(7.0));
        assert_eq!(selection.text.as_deref(), Some("let x = 1;"));
        assert_eq!(selection.file_path.as_deref(), Some(r"C:\work\src\a.rs"));

        // "If on the first character of the line, do not count the line"
        // (`useIdeSelection.ts:97-99`).
        let end_at_zero = json!({
            "selection": {
                "start": { "line": 1, "character": 0 },
                "end": { "line": 4, "character": 0 }
            }
        });
        let selection = parse_selection_changed(&end_at_zero).expect("selection");
        assert_eq!(selection.line_count, 3.0);
        assert_eq!(selection.text, None);

        // The `selection: null` spelling calls the handler with no range, which
        // returns without updating -- an empty selection never clears the old
        // one (`useIdeSelection.ts:124-138`).
        assert_eq!(
            parse_selection_changed(&json!({ "selection": null, "text": "" })),
            None
        );

        // A whole JSON-RPC notification works through the same parser.
        let notification = json!({
            "jsonrpc": "2.0",
            "method": "selection_changed",
            "params": {
                "selection": {
                    "start": { "line": 0, "character": 0 },
                    "end": { "line": 0, "character": 5 }
                },
                "text": "abc"
            }
        });
        let selection = selection_from_notification(&notification).expect("selection");
        assert_eq!(selection.line_count, 1.0);
        assert_eq!(selection.line_end(), Some(0.0));
    }

    #[test]
    fn selected_lines_attachment_matches_legacy_gates_and_shape() {
        let cwd = std::path::Path::new(r"C:\work");
        let selection = IdeSelection {
            line_count: 2.0,
            line_start: Some(10.0),
            text: Some("let a = 1;\nlet b = 2;".to_owned()),
            file_path: Some(r"C:\work\src\a.rs".to_owned()),
        };
        let attachment = selected_lines_attachment(&selection, Some("VS Code"), false, cwd, true)
            .expect("selected lines");
        match attachment {
            crate::attachments::Attachment::SelectedLinesInIde {
                ide_name,
                line_start,
                line_end,
                filename,
                content,
                display_path,
            } => {
                assert_eq!(ide_name, "VS Code");
                assert_eq!(line_start, 10);
                assert_eq!(line_end, 11);
                assert_eq!(filename, r"C:\work\src\a.rs");
                assert_eq!(content, "let a = 1;\nlet b = 2;");
                assert_eq!(display_path, r"src\a.rs");
            }
            other => panic!("unexpected attachment: {other:?}"),
        }

        // `if (!ideName || lineStart === undefined || !text || !filePath) return []`
        // (`attachments.ts:1618-1626`).
        assert!(selected_lines_attachment(&selection, None, false, cwd, true).is_none());
        assert!(selected_lines_attachment(&selection, Some(""), false, cwd, true).is_none());
        let no_text = IdeSelection {
            text: Some(String::new()),
            ..selection.clone()
        };
        assert!(selected_lines_attachment(&no_text, Some("VS Code"), false, cwd, true).is_none());
        let no_start = IdeSelection {
            line_start: None,
            ..selection.clone()
        };
        assert!(selected_lines_attachment(&no_start, Some("VS Code"), false, cwd, true).is_none());
        // The read-deny gate is checked after the field gates.
        assert!(selected_lines_attachment(&selection, Some("VS Code"), true, cwd, true).is_none());
    }

    #[test]
    fn opened_file_attachment_is_the_no_text_arm() {
        let opened = IdeSelection {
            line_count: 0.0,
            line_start: None,
            text: None,
            file_path: Some(r"C:\work\src\a.rs".to_owned()),
        };
        match opened_file_attachment(&opened, false).expect("opened") {
            crate::attachments::Attachment::OpenedFileInIde { filename } => {
                assert_eq!(filename, r"C:\work\src\a.rs");
            }
            other => panic!("unexpected attachment: {other:?}"),
        }
        // `if (!filePath || ideSelection.text) return []` -- an empty string is
        // falsy in JS, a non-empty one suppresses the attachment.
        let empty_text = IdeSelection {
            text: Some(String::new()),
            ..opened.clone()
        };
        assert!(opened_file_attachment(&empty_text, false).is_some());
        let with_text = IdeSelection {
            text: Some("selected".to_owned()),
            ..opened.clone()
        };
        assert!(opened_file_attachment(&with_text, false).is_none());
        assert!(opened_file_attachment(&opened, true).is_none());

        // `getSelectedLinesFromIDE` needs `lineStart` to have a start at all, so
        // the selection carries one; with it, the text arm exists and the
        // opened-file arm is suppressed by the same non-empty text.
        let both = main_thread_ide_attachments(
            &IdeSelection {
                line_start: Some(3.0),
                line_count: 1.0,
                text: Some("selected".to_owned()),
                ..opened.clone()
            },
            Some("VS Code"),
            false,
            std::path::Path::new(r"C:\work"),
            true,
        );
        assert_eq!(
            both.len(),
            1,
            "non-empty text suppresses the opened-file arm"
        );
        assert!(
            matches!(
                &both[0],
                crate::attachments::Attachment::SelectedLinesInIde { .. }
            ),
            "the surviving arm is the selection, not the opened file: {both:?}"
        );
    }

    // -- diagnostics subscription ------------------------------------------

    fn diagnostic(message: &str) -> Value {
        json!({
            "message": message,
            "severity": "Error",
            "range": {
                "start": { "line": 0, "character": 0 },
                "end": { "line": 0, "character": 3 }
            },
            "source": "rust-analyzer"
        })
    }

    #[test]
    fn diagnostic_tracker_snapshots_and_reports_only_new_diagnostics() {
        let baseline = json!([{
            "uri": "file://C:/work/src/a.rs",
            "diagnostics": [diagnostic("old")]
        }]);
        let after_edit = json!([{
            "uri": "file://C:/work/src/a.rs",
            "diagnostics": [diagnostic("old"), diagnostic("new")]
        }]);
        let mut rpc = RecordingRpc::with(vec![
            Ok(dialog_content(baseline)),
            Ok(dialog_content(after_edit.clone())),
            Ok(dialog_content(after_edit)),
        ]);
        let mut tracker = IdeDiagnosticTracker::new();
        tracker.before_file_edited(&mut rpc, &client(), "C:/work/src/a.rs", 1_000.0, true);
        assert!(tracker.has_baseline("C:/work/src/a.rs", true));
        assert_eq!(rpc.calls[0].0, "getDiagnostics");
        assert_eq!(rpc.calls[0].1, json!({ "uri": "file://C:/work/src/a.rs" }));

        let new = tracker.get_new_diagnostics(&mut rpc, &client(), true);
        assert_eq!(new.len(), 1);
        assert_eq!(new[0].uri, "file://C:/work/src/a.rs");
        assert_eq!(
            new[0]
                .diagnostics
                .iter()
                .map(|diagnostic| diagnostic.message.as_str())
                .collect::<Vec<_>>(),
            vec!["new"]
        );
        // The second drain sees the advanced baseline: nothing is new.
        let again = tracker.get_new_diagnostics(&mut rpc, &client(), true);
        assert!(again.is_empty());
        assert_eq!(rpc.calls[1].0, "getDiagnostics");
        assert_eq!(rpc.calls[1].1, json!({}));
    }

    #[test]
    fn diagnostic_tracker_ignores_a_mismatched_uri_and_failed_rpc() {
        let mismatched = json!([{
            "uri": "file://C:/work/src/b.rs",
            "diagnostics": [diagnostic("other file")]
        }]);
        let mut rpc = RecordingRpc::with(vec![
            Ok(dialog_content(mismatched)),
            Err("IDE disconnected".to_owned()),
        ]);
        let mut tracker = IdeDiagnosticTracker::new();
        tracker.before_file_edited(&mut rpc, &client(), "C:/work/src/a.rs", 1.0, true);
        assert_eq!(
            tracker.baseline_len(),
            0,
            "a path mismatch records no baseline (diagnosticTracking.ts:169-176)"
        );
        // A failed `getDiagnostics` is legacy's catch: empty, not an error.
        assert!(
            tracker
                .get_new_diagnostics(&mut rpc, &client(), true)
                .is_empty()
        );
    }

    #[test]
    fn diagnostic_parse_takes_the_first_text_block() {
        let files = json!([{ "uri": "file:///a.rs", "diagnostics": [] }]);
        assert_eq!(
            parse_diagnostic_result(&dialog_content(files.clone())).len(),
            1
        );
        assert!(parse_diagnostic_result(&json!([])).is_empty());
        assert!(parse_diagnostic_result(&json!(files)).is_empty());
        assert!(
            parse_diagnostic_result(&json!([{ "type": "text", "text": "not json" }])).is_empty()
        );
    }

    // -- diff open ----------------------------------------------------------

    #[test]
    fn open_diff_sends_the_legacy_payload_and_classifies_results() {
        let request = OpenDiffRequest {
            old_file_path: r"C:\work\src\a.rs".to_owned(),
            new_file_path: r"C:\work\src\a.rs".to_owned(),
            new_file_contents: "fn main() {}\n".to_owned(),
            tab_name: "[Claude Code] a.rs (abc123)".to_owned(),
        };
        let mut rpc = RecordingRpc::with(vec![
            Ok(json!([
                { "type": "text", "text": "FILE_SAVED" },
                { "type": "text", "text": "saved contents" }
            ])),
            Ok(json!([{ "type": "text", "text": "TAB_CLOSED" }])),
            Ok(json!([{ "type": "text", "text": "DIFF_REJECTED" }])),
            Ok(json!([{ "type": "text", "text": "UNKNOWN" }])),
        ]);
        assert_eq!(
            open_diff(&mut rpc, &client(), &request),
            Ok(OpenDiffOutcome::FileSaved("saved contents".to_owned()))
        );
        assert_eq!(rpc.calls[0], ("openDiff".to_owned(), request.params()));
        assert_eq!(
            open_diff(&mut rpc, &client(), &request),
            Ok(OpenDiffOutcome::TabClosed)
        );
        assert_eq!(
            open_diff(&mut rpc, &client(), &request),
            Ok(OpenDiffOutcome::Rejected)
        );
        assert_eq!(
            open_diff(&mut rpc, &client(), &request),
            Err("Not accepted".to_owned())
        );

        close_ide_tab(&mut rpc, &client(), "tab-1");
        let (method, params) = rpc.calls.last().expect("close_tab");
        assert_eq!(method, "close_tab");
        assert_eq!(params, &json!({ "tab_name": "tab-1" }));
    }

    // -- loopback fake IDE server ------------------------------------------

    /// A JSON-line client for the fake server below. It implements [`IdeRpc`]
    /// exactly like the production adapters do -- method + params out, `content`
    /// back -- so the request the server receives is the one
    /// [`IdeDiagnosticTracker::ensure_file_opened`] actually builds.
    struct LoopbackRpc {
        stream: TcpStream,
        reader: BufReader<TcpStream>,
    }

    impl LoopbackRpc {
        fn connect(address: std::net::SocketAddr) -> Result<Self, String> {
            let stream = TcpStream::connect(address).map_err(|error| error.to_string())?;
            let reader = BufReader::new(stream.try_clone().map_err(|error| error.to_string())?);
            Ok(Self { stream, reader })
        }
    }

    impl IdeRpc for LoopbackRpc {
        fn call_ide_rpc(
            &mut self,
            method: &str,
            params: Value,
            _client: &McpClientView,
        ) -> Result<Value, String> {
            let request = json!({ "method": method, "params": params });
            self.stream
                .write_all(format!("{request}\n").as_bytes())
                .map_err(|error| error.to_string())?;
            let mut line = String::new();
            self.reader
                .read_line(&mut line)
                .map_err(|error| error.to_string())?;
            let reply: Value =
                serde_json::from_str(line.trim()).map_err(|error| error.to_string())?;
            Ok(reply.get("content").cloned().unwrap_or(Value::Null))
        }
    }

    fn enabled_gate() -> AutoConnectIdeInputs<'static> {
        AutoConnectIdeInputs {
            auto_connect_ide_setting: false,
            auto_connect_ide_flag: true,
            supported_terminal: false,
            claude_code_sse_port: None,
            ide_to_install: None,
            auto_connect_env: None,
        }
    }

    fn disabled_gate() -> AutoConnectIdeInputs<'static> {
        AutoConnectIdeInputs {
            auto_connect_ide_flag: false,
            ..enabled_gate()
        }
    }

    #[test]
    fn loopback_fake_ide_receives_the_open_file_selection_request() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake IDE");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("read request");
            let request: Value = serde_json::from_str(line.trim()).expect("request json");
            stream
                .write_all(b"{\"content\":[{\"type\":\"text\",\"text\":\"[]\"}]}\n")
                .expect("reply");
            request
        });

        let mut rpc = open_ide_session(&enabled_gate(), || LoopbackRpc::connect(address))
            .expect("gate open")
            .expect("connected");
        let mut tracker = IdeDiagnosticTracker::new();
        tracker.ensure_file_opened(&mut rpc, &client(), "file://C:/work/src/a.rs");
        drop(rpc);

        let request = server.join().expect("server thread");
        assert_eq!(request["method"], "openFile");
        assert_eq!(
            request["params"],
            json!({
                "filePath": "file://C:/work/src/a.rs",
                "preview": false,
                "startText": "",
                "endText": "",
                "selectToEndOfLine": false,
                "makeFrontmost": false,
            })
        );
    }

    #[test]
    fn disabled_gate_opens_no_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let address = listener.local_addr().expect("address");
        let attempted = Arc::new(AtomicBool::new(false));
        let attempt = Arc::clone(&attempted);
        let result = open_ide_session(&disabled_gate(), || {
            attempt.store(true, Ordering::SeqCst);
            LoopbackRpc::connect(address)
        });
        assert!(matches!(result, Ok(None)));
        assert!(
            !attempted.load(Ordering::SeqCst),
            "the connect closure must not run when the auto-connect gate is closed"
        );
        match listener.accept() {
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Ok(_) => panic!("a connection reached the IDE port with the gate closed"),
            Err(error) => panic!("unexpected accept error: {error}"),
        }
    }

    /// [`open_ide_session_from_env`] is the production wrapper `main.rs` uses:
    /// the `--ide` flag alone opens it, and the detection closure is the only
    /// place a socket can be opened.
    #[test]
    fn open_ide_session_from_env_runs_detection_when_the_gate_is_open() {
        if !should_auto_connect_ide_from_env(true) {
            return;
        }
        let mut ran = 0;
        let open = open_ide_session_from_env(true, || {
            ran += 1;
            Some(1u8)
        });
        assert_eq!(open, Some(1));
        assert_eq!(ran, 1);
    }
}
