//! Voice STT keyterms (`src/services/voiceKeyterms.ts`).
//!
//! Domain vocabulary hints (Deepgram "keywords") so the STT engine recognises
//! coding terminology, the project name and branch words it would otherwise
//! mishear. Legacy's `getVoiceKeyterms()` is called with no recent-files set
//! on the push-to-talk path (`useVoice.ts:405,1010`); the recent-files arm is
//! ported anyway so the selection/order rules stay pinned in one place.
//!
//! Selection is byte-for-byte legacy's: a `Set` seeded with the global terms,
//! then the project-root basename as ONE term (2 < len <= 50), then the branch
//! split into words, then recent-file stem words until the set reaches
//! [`MAX_KEYTERMS`]; insertion order is preserved and the result is truncated
//! to the cap. "len" is JS `.length`, i.e. UTF-16 code units.

/// `GLOBAL_KEYTERMS` (`voiceKeyterms.ts:13-31`), in order. "Claude" and
/// "Anthropic" are server-side base keyterms and stay out of this list.
pub const GLOBAL_KEYTERMS: [&str; 14] = [
    "MCP",
    "symlink",
    "grep",
    "regex",
    "localhost",
    "codebase",
    "TypeScript",
    "JSON",
    "OAuth",
    "webhook",
    "gRPC",
    "dotfiles",
    "subagent",
    "worktree",
];

/// `MAX_KEYTERMS` (`voiceKeyterms.ts:55`).
pub const MAX_KEYTERMS: usize = 50;

/// JS `.length` counts UTF-16 code units, not chars or bytes.
fn js_len(value: &str) -> usize {
    value.encode_utf16().count()
}

/// The JS `\s` class (`[\f\n\r\t\v\u0020\u00a0\u1680\u2000-\u200a\u2028\u2029
/// \u202f\u205f\u3000\ufeff]`), which differs from [`char::is_whitespace`] at
/// the margins (e.g. `\u0085` vs `\ufeff`).
fn is_js_space(ch: char) -> bool {
    matches!(
        ch,
        '\u{0009}'
            | '\u{000a}'
            | '\u{000b}'
            | '\u{000c}'
            | '\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `splitIdentifier` (`voiceKeyterms.ts:40-46`): insert a space at every
/// lowercase→uppercase boundary (`/([a-z])([A-Z])/g`, ASCII-only classes),
/// split on `[-_./\s]+`, trim, keep words of 3..=20 UTF-16 units.
pub fn split_identifier(name: &str) -> Vec<String> {
    let mut spaced = String::with_capacity(name.len());
    let mut previous: Option<char> = None;
    for ch in name.chars() {
        if previous.is_some_and(|p| p.is_ascii_lowercase()) && ch.is_ascii_uppercase() {
            spaced.push(' ');
        }
        spaced.push(ch);
        previous = Some(ch);
    }
    spaced
        .split(|ch: char| matches!(ch, '-' | '_' | '.' | '/') || is_js_space(ch))
        .map(str::trim)
        .filter(|word| js_len(word) > 2 && js_len(word) <= 20)
        .map(str::to_owned)
        .collect()
}

/// Node's `path.basename` for the win32 flavour this Windows-only build runs
/// under: both separators, trailing separators stripped. Drive-root inputs
/// (`C:\`) yield `""`, as Node does.
fn base_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['/', '\\']);
    match trimmed.rfind(['/', '\\']) {
        Some(index) => &trimmed[index + 1..],
        None => trimmed,
    }
}

/// `fileNameWords` (`voiceKeyterms.ts:48-51`): basename minus the LAST
/// extension (`/\.[^.]+$/` — a dot with at least one non-dot char after it),
/// then [`split_identifier`]. `.gitignore` loses its whole name; `foo.` keeps
/// the trailing dot (which then splits away).
pub(crate) fn file_name_words(file_path: &str) -> Vec<String> {
    let base = base_name(file_path);
    let stem = match base.rfind('.') {
        Some(index) if index + 1 < base.len() => &base[..index],
        _ => base,
    };
    split_identifier(stem)
}

/// The pure core of `getVoiceKeyterms` (`voiceKeyterms.ts:63-106`).
///
/// `project_root` stands in for `getProjectRoot()` (empty/absent adds nothing,
/// matching legacy's truthy check and its swallow of an uninitialised state);
/// `branch` for `getBranch()`; `recent_files` for the `ReadonlySet<string>`
/// argument — a slice in insertion order, deduplicated by the caller the way
/// a `Set` already is. The recent-files loop stops BEFORE a file once the set
/// has reached the cap, but a single file may overshoot; the final truncate
/// is legacy's `.slice(0, MAX_KEYTERMS)`.
pub fn build_keyterms(
    project_root: Option<&str>,
    branch: Option<&str>,
    recent_files: Option<&[String]>,
) -> Vec<String> {
    let mut terms: Vec<String> = GLOBAL_KEYTERMS
        .iter()
        .map(|term| (*term).to_owned())
        .collect();
    fn add(terms: &mut Vec<String>, word: String) {
        if !terms.contains(&word) {
            terms.push(word);
        }
    }
    if let Some(root) = project_root {
        let name = base_name(root);
        if js_len(name) > 2 && js_len(name) <= 50 {
            add(&mut terms, name.to_owned());
        }
    }
    if let Some(branch) = branch {
        for word in split_identifier(branch) {
            add(&mut terms, word);
        }
    }
    if let Some(files) = recent_files {
        for file_path in files {
            if terms.len() >= MAX_KEYTERMS {
                break;
            }
            for word in file_name_words(file_path) {
                add(&mut terms, word);
            }
        }
    }
    terms.truncate(MAX_KEYTERMS);
    terms
}

/// `getVoiceKeyterms()` for the session worker: project root and branch from
/// the current directory.
///
/// Restoration tradeoffs, both value-identical to legacy in the common case:
/// * legacy's `getProjectRoot()` is the startup cwd kept stable across
///   mid-session worktree switches (`bootstrap/state.ts:504-513`); this port
///   has no such global, so the process cwd stands in.
/// * legacy's `getBranch()` reads a watcher cache; `crate::git_state::
///   get_branch` reads `.git/HEAD` directly (no subprocess), returning
///   `"HEAD"` outside a repository — which legacy also adds as a term.
pub fn collect(recent_files: Option<&[String]>) -> Vec<String> {
    let cwd = std::env::current_dir().ok();
    let project_root = cwd.as_ref().map(|path| path.to_string_lossy().into_owned());
    let branch = cwd.as_ref().map(|path| crate::git_state::get_branch(path));
    build_keyterms(project_root.as_deref(), branch.as_deref(), recent_files)
}
