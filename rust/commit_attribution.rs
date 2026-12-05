//! Port of the PURE core of `src/utils/commitAttribution.ts`.
//!
//! This is the file-modification *accounting* module — it counts characters
//! Claude contributed per file so a commit can state a percentage. It is NOT
//! `src/utils/attribution.ts` (ported in `attribution.rs`), which builds the
//! user-visible `Co-Authored-By` text; `attribution.rs:7-8` names this module as
//! the unported distinction.
//!
//! Every function in the PURE core below is pure. Each external fact legacy
//! reads implicitly (`getFsImplementation().realpathSync` `:253`,
//! `getAttributionRepoRoot()` `:83`, `Date.now()` `:408/:466/:503`,
//! `randomUUID()` `:958`, `process.env.CLAUDE_CODE_ENTRYPOINT` `:229`,
//! `getCanonicalName` `:238`) arrives as an explicit parameter. No async.
//!
//! The `## Provisional process-global tracker` section at the bottom is the
//! exception, and deliberately so: it is the holder that gives this module a
//! real production caller (`Edit`/`Write` in `rust/tools/file_tools.rs`). The
//! pure API above is unchanged; the slot merely threads state through it. Legacy
//! is not pure at this layer either — it parks the state in `AppState`
//! (`src/state/AppStateStore.ts:511`), seeded at `src/main.tsx:2999`, and its
//! trackers are fire-and-forget writes. The honest long-term home for the slot
//! is that session/registry state, not a module static; see `set_tracker`.
//!
//!
//! ## Load-bearing behavioural note
//!
//! Legacy counts **UTF-16 code units**, not code points and not UTF-8 bytes:
//! JS `.length`. `'🤖'.length === 2` (confirmed against the oracle, whose
//! contribution for that content is 2), and `'café'.length === 4`. Every length
//! and prefix/suffix comparison below is done on `u16` code units. A port using
//! `str::len()` (UTF-8 bytes) or `chars().count()` (code points) silently
//! miscounts every non-ASCII edit while passing any ASCII test.
//!
//! Expected vectors were produced by driving the real legacy exports under bun
//! (`.tmp-laneS-probe/golden.mjs`, `.tmp-laneS-probe/math.mjs`) and transcribed
//! into the tests, so no probe file is a runtime test dependency.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

/// `INTERNAL_MODEL_REPOS` (`src/utils/commitAttribution.ts:30-75`) — 44
/// entries, 22 repos each listed in SSH (`github.com:org/repo`) and HTTPS
/// (`github.com/org/repo`) form, in the literal's order.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const INTERNAL_MODEL_REPOS: [&str; 44] = [
    "github.com:anthropics/claude-cli-internal",
    "github.com/anthropics/claude-cli-internal",
    "github.com:anthropics/anthropic",
    "github.com/anthropics/anthropic",
    "github.com:anthropics/apps",
    "github.com/anthropics/apps",
    "github.com:anthropics/casino",
    "github.com/anthropics/casino",
    "github.com:anthropics/dbt",
    "github.com/anthropics/dbt",
    "github.com:anthropics/dotfiles",
    "github.com/anthropics/dotfiles",
    "github.com:anthropics/terraform-config",
    "github.com/anthropics/terraform-config",
    "github.com:anthropics/hex-export",
    "github.com/anthropics/hex-export",
    "github.com:anthropics/feedback-v2",
    "github.com/anthropics/feedback-v2",
    "github.com:anthropics/labs",
    "github.com/anthropics/labs",
    "github.com:anthropics/argo-rollouts",
    "github.com/anthropics/argo-rollouts",
    "github.com:anthropics/starling-configs",
    "github.com/anthropics/starling-configs",
    "github.com:anthropics/ts-tools",
    "github.com/anthropics/ts-tools",
    "github.com:anthropics/ts-capsules",
    "github.com/anthropics/ts-capsules",
    "github.com:anthropics/feldspar-testing",
    "github.com/anthropics/feldspar-testing",
    "github.com:anthropics/trellis",
    "github.com/anthropics/trellis",
    "github.com:anthropics/claude-for-hiring",
    "github.com/anthropics/claude-for-hiring",
    "github.com:anthropics/forge-web",
    "github.com/anthropics/forge-web",
    "github.com:anthropics/infra-manifests",
    "github.com/anthropics/infra-manifests",
    "github.com:anthropics/mycro_manifests",
    "github.com/anthropics/mycro_manifests",
    "github.com:anthropics/mycro_configs",
    "github.com/anthropics/mycro_configs",
    "github.com:anthropics/mobile-apps",
    "github.com/anthropics/mobile-apps",
];

/// The pure decision inside `isInternalModelRepo()`
/// (`src/utils/commitAttribution.ts:126`):
/// `INTERNAL_MODEL_REPOS.some(repo => remoteUrl.includes(repo))`.
///
/// Substring, not path-segment, matching — a URL that merely *contains* an
/// allowlisted string passes (pinned by
/// `allowlist_membership_matches_legacy_substring_semantics`). That is why the
/// comment at `:24-28` calls this a leak-risk control and not a security
/// boundary. The memoized async wrapper at `:114-129` is a gap; see [`gaps`].
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn remote_url_matches_allowlist(remote_url: &str) -> bool {
    // :126
    INTERNAL_MODEL_REPOS
        .iter()
        .any(|repo| remote_url.contains(repo))
}

/// Repo classification (`src/utils/commitAttribution.ts:89-92`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum RepoClass {
    /// `'internal'` — remote matched the allowlist (`:127`).
    Internal,
    /// `'external'` — a remote exists but is not allowlisted (`:127`).
    External,
    /// `'none'` — no remote URL (`:122-124`).
    None,
    /// `null` at `:92` — the async check has not run yet.
    Unclassified,
}

/// `getRepoClassCached()` (`src/utils/commitAttribution.ts:98-100`). Legacy
/// reads the module-level `repoClassCache`; here that cache belongs to the
/// caller and is passed in.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_repo_class_cached(cached: RepoClass) -> Option<RepoClass> {
    // :99
    match cached {
        RepoClass::Unclassified => None,
        other => Some(other),
    }
}

/// `isInternalModelRepoCached()` (`src/utils/commitAttribution.ts:106-108`).
///
/// Only `'internal'` is true; every other state — including not-yet-run — is
/// false, the "safe default: don't leak" the doc comment at `:104` describes.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_internal_model_repo_cached(cached: RepoClass) -> bool {
    // :107
    cached == RepoClass::Internal
}

/// `sanitizeSurfaceKey()` (`src/utils/commitAttribution.ts:135-147`).
///
/// Splits on the **last** `/` (`lastIndexOf`, `:137`), so only the trailing
/// segment is sanitized: `"x/opus-4-6/haiku-3-5"` ->
/// `"x/opus-4-6/claude-haiku-3-5"`. No `/` returns the input unchanged
/// (`:138-140`). The model-name mapping itself is
/// `crate::attribution::sanitize_model_name` (`:154-168`), already ported.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn sanitize_surface_key(surface_key: &str) -> String {
    let slash_index = match surface_key.rfind('/') {
        Some(i) => i,
        None => return surface_key.to_owned(),
    };
    // byte indices are safe: '/' is ASCII, so both halves are str boundaries
    let surface = &surface_key[..slash_index];
    let model = &surface_key[slash_index + 1..];
    // :144-146
    let sanitized_model = crate::attribution::sanitize_model_name(model);
    format!("{surface}/{sanitized_model}")
}

/// `buildSurfaceKey()` (`src/utils/commitAttribution.ts:237-239`).
///
/// Legacy computes `${surface}/${getCanonicalName(model)}`. `getCanonicalName`
/// (`src/utils/model/model.ts:339-343`, `resolveOverriddenModel` +
/// `firstPartyNameToCanonical`) is unported, so the canonical short name is a
/// parameter — the same handling `attribution.rs:477` uses for it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn build_surface_key(surface: &str, canonical_model: &str) -> String {
    // :238
    format!("{surface}/{canonical_model}")
}

/// `computeContentHash()` (`src/utils/commitAttribution.ts:244-246`) —
/// SHA-256, lowercase hex. Node encodes the JS string as UTF-8 before hashing,
/// so the byte sequences agree.
pub fn compute_content_hash(content: &str) -> String {
    // :245
    let digest = Sha256::digest(content.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest.iter() {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn is_absolute_path_string(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with('/')
        || path.starts_with('\\')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// Snapshot keys normally come from [`normalize_file_path`], which makes
/// in-repo paths relative. An absolute key therefore means a file outside the
/// repository, i.e. a user path. Keep the entry's identity stable for restore
/// without persisting the path itself.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn snapshot_path_key(path: &str) -> String {
    if !is_absolute_path_string(path) {
        return path.to_owned();
    }
    let digest = Sha256::digest(path.as_bytes());
    let mut out = String::from("[REDACTED_PATH]/");
    for byte in &digest[..8] {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// `path.sep` on Windows (`src/utils/commitAttribution.ts:3`).
pub const SEP_WIN: char = '\\';
/// `path.sep` on POSIX.
pub const SEP_POSIX: char = '/';

/// Injected stand-in for `fs.realpathSync` (`src/utils/commitAttribution.ts:253`);
/// `None` models the `catch` blocks at `:267-269` and `:273-275`, which keep
/// the un-resolved path. The caller owns the syscall — this module never
/// touches the disk.
pub type Realpath<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Is `file_path` absolute, covering the shapes `normalizeFilePath` can
/// observe? Win32: a drive root (`X:\`, `X:/`) or a UNC leading `\\`; POSIX: a
/// leading `/`. Node also rejects drive-relative `E:file.ts`, which the oracle
/// confirms is returned unchanged.
fn is_absolute(file_path: &str, sep: char) -> bool {
    // :256
    if sep == SEP_POSIX {
        return file_path.starts_with('/');
    }
    let chars: Vec<char> = file_path.chars().collect();
    if chars.len() >= 3 && chars[0].is_ascii_alphabetic() && chars[1] == ':' {
        return chars[2] == '\\' || chars[2] == '/';
    }
    chars.len() >= 2 && chars[0] == '\\' && chars[1] == '\\'
}

fn starts_with_sep(path: &str, prefix: &str, sep: char) -> bool {
    // :278 — `resolvedPath.startsWith(resolvedCwd + sep)`
    match path.strip_prefix(prefix) {
        Some(rest) => rest.starts_with(sep),
        None => false,
    }
}

/// Split `p` into its root prefix (returned with the original spelling) and
/// its cleaned segment list, the way Node's win32/posix `normalize` does:
/// empty segments and `.` vanish, `..` pops. A `..` that would escape a *root*
/// is dropped (Node cannot go above `/` or `C:\`); in a relative path it is
/// kept, as Node does.
fn split_root(p: &str, sep: char) -> (String, Vec<&str>) {
    let chars: Vec<char> = p.chars().collect();
    let mut idx = 0usize;
    let mut prefix = String::new();
    let mut rooted = false;

    if sep == SEP_WIN && chars.len() >= 2 && chars[0] == '\\' && chars[1] == '\\' {
        // UNC
        prefix.push_str("\\\\");
        idx = 2;
        rooted = true;
    } else if sep == SEP_WIN
        && chars.len() >= 2
        && chars[0].is_ascii_alphabetic()
        && chars[1] == ':'
    {
        prefix.push(chars[0]);
        prefix.push(':');
        idx = 2;
        rooted = true;
        if chars.get(2).is_some_and(|c| *c == '\\' || *c == '/') {
            // the root keeps its separator: 'E:\' + 'a' === 'E:\a'
            prefix.push('\\');
            idx = 3;
        }
    } else if p.starts_with('/') {
        prefix.push('/');
        idx = 1;
        rooted = true;
    }

    let mut out: Vec<&str> = Vec::new();
    for seg in p[idx.min(p.len())..].split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                if let Some(last) = out.last() {
                    if *last != ".." {
                        out.pop();
                        continue;
                    }
                }
                if !rooted {
                    out.push(seg);
                }
            }
            s => out.push(s),
        }
    }
    (prefix, out)
}

/// Node's `path.relative(from, to)` (`:282`, `:287`), lexical and non-UNC-only
/// beyond the two roots: `normalizeFilePath` calls it only once `to` has been
/// shown to start with `from`. Segments are compared after `.`/`..` folding,
/// which is why `ROOT\a\..\b.ts` yields `b.ts` and `ROOT\..\outside.ts`
/// yields `../outside.ts` (both oracle-confirmed).
fn node_relative(from: &str, to: &str, sep: char) -> String {
    let (from_prefix, from_segs) = split_root(from, sep);
    let (to_prefix, to_segs) = split_root(to, sep);
    if !from_prefix.eq_ignore_ascii_case(&to_prefix) {
        // Node returns the absolute `to` when the roots differ.
        return to.to_owned();
    }
    let common = from_segs
        .iter()
        .zip(to_segs.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let mut parts: Vec<&str> = Vec::new();
    for _ in common..from_segs.len() {
        parts.push("..");
    }
    parts.extend(to_segs[common..].iter().copied());
    parts.join(&sep.to_string())
}

/// `normalizeFilePath()` (`src/utils/commitAttribution.ts:252-291`).
///
/// `cwd` is `getAttributionRepoRoot()` (`:254`, a gap — see [`gaps`]), `sep` is
/// `path.sep`, `realpath` is `fs.realpathSync`.
///
/// Quirks, all observed from the real function and pinned in
/// `normalize_file_path_windows_vectors`:
/// - A **relative** path is returned verbatim (`:256-258`) — no join, no clean.
///   So `./a.ts` and `a.ts` are *distinct* keys in `fileStates` for one file,
///   and a later `..` sequence is never collapsed.
/// - Prefix comparison is **case-sensitive** (`startsWith` at `:278`), so on
///   Windows a differently-cased root is not normalized even though the
///   filesystem resolves it.
/// - On Windows the test at `:278` uses `sep`, so a forward-slash absolute path
///   under the root misses it and is returned verbatim at `:290`.
/// - The root itself normalizes to `""` (`:279` allows equality).
pub fn normalize_file_path(
    file_path: &str,
    cwd: &str,
    sep: char,
    realpath: Realpath<'_>,
) -> String {
    // :256-258
    if !is_absolute(file_path, sep) {
        return file_path.to_owned();
    }

    // :262-275
    let resolved_path = realpath(file_path).unwrap_or_else(|| file_path.to_owned());
    let resolved_cwd = realpath(cwd).unwrap_or_else(|| cwd.to_owned());

    // :277-283
    if starts_with_sep(&resolved_path, &resolved_cwd, sep) || resolved_path == resolved_cwd {
        let rel = node_relative(&resolved_cwd, &resolved_path, sep);
        return rel.replace(sep, "/");
    }

    // :285-288 — fallback, no symlink resolution
    if starts_with_sep(file_path, cwd, sep) || file_path == cwd {
        let rel = node_relative(cwd, file_path, sep);
        return rel.replace(sep, "/");
    }

    // :290
    file_path.to_owned()
}

/// Node's `path.normalize` for the shapes reachable here: fold `.`/`..`,
/// preserve the root prefix's spelling, and preserve a single trailing
/// separator if the input had one. A `..` that would escape a root is dropped
/// (`E:\repo\..\..\x` -> `E:\x`), which is what the oracle returns.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn node_normalize(p: &str, sep: char) -> String {
    let (prefix, segs) = split_root(p, sep);
    let trailing = {
        let last = p.chars().last();
        !segs.is_empty() && matches!(last, Some('/') | Some('\\'))
    };
    let body = segs.join(&sep.to_string());
    if body.is_empty() {
        // the root alone (or a path that collapsed entirely)
        if prefix.is_empty() {
            return String::new();
        }
        return prefix.trim_end_matches(['/', '\\']).to_owned();
    }
    if trailing {
        format!("{prefix}{body}{sep}")
    } else {
        format!("{prefix}{body}")
    }
}

/// `expandFilePath()` (`src/utils/commitAttribution.ts:296-301`).
///
/// `join(getAttributionRepoRoot(), filePath)`. Node's `join` normalizes, so the
/// result folds `..` and can even leave the root: with the oracle's cwd,
/// `'deep/../b.ts'` -> `<ROOT>\b.ts`, `'../../out.ts'` -> `E:\out.ts`, `'a/'`
/// -> `<ROOT>\a\` (trailing separator kept), `''` -> `<ROOT>`. All four are
/// pinned in `expand_file_path_vectors`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn expand_file_path(file_path: &str, cwd: &str, sep: char) -> String {
    // :297-299
    if is_absolute(file_path, sep) {
        return file_path.to_owned();
    }
    // :300 — join(cwd, filePath), then normalize
    let joined = if file_path.is_empty() {
        cwd.to_owned()
    } else if cwd.is_empty() {
        file_path.to_owned()
    } else {
        format!("{cwd}{sep}{file_path}")
    };
    node_normalize(&joined, sep)
}

/// `FileAttributionState` (`src/types/logs.ts:198-202`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FileAttributionState {
    /// `contentHash` — SHA-256 hex, or `""` for a deletion (`:464`, `:511`).
    pub content_hash: String,
    /// `claudeContribution` — accumulated UTF-16 code units credited to Claude.
    pub claude_contribution: i64,
    /// `mtime` in ms. Legacy's default is `Date.now()`; injected here.
    pub mtime: i64,
}

/// The `sessionBaselines` value shape (`src/utils/commitAttribution.ts:177`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Baseline {
    /// `contentHash`.
    pub content_hash: String,
    /// `mtime`.
    pub mtime: i64,
}

/// `AttributionState` (`src/utils/commitAttribution.ts:173-192`).
///
/// `Map` becomes `BTreeMap`: legacy's iteration order only reaches JSON (via
/// `stateToSnapshotMessage`), which is key-ordered here for deterministic
/// equality. `calculateCommitAttribution` — the one function that reads these
/// maps, now ported below — looks entries up BY KEY and never iterates
/// `fileStates`/`sessionBaselines` into its output, so the ordering choice
/// remains unobservable to it as well. Verified against the live TypeScript in
/// `rust_matches_the_captured_corpus_over_every_row`.
///
/// `Serialize`/`Deserialize` exist for one reason: the corpus replay in
/// `mod aggregate_tests` reads the rows in
/// `tests/golden/commit_attribution_oracle.jsonl` and feeds them to the real
/// aggregator, so a row's `states` array must round-trip into this type without a
/// hand-written parser that could drift from the struct. The JSON spelling is
/// legacy's own camelCase (`stateToSnapshotMessage` writes `fileStates` at
/// `:886`), so the rename is not an invention of this port.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttributionState {
    /// `fileStates` (`:175`), keyed by normalized relative path.
    pub file_states: BTreeMap<String, FileAttributionState>,
    /// `sessionBaselines` (`:177`).
    pub session_baselines: BTreeMap<String, Baseline>,
    /// `surface` (`:179`).
    pub surface: String,
    /// `startingHeadSha` (`:181`).
    pub starting_head_sha: Option<String>,
    /// `promptCount` (`:183`).
    pub prompt_count: i64,
    /// `promptCountAtLastCommit` (`:185`).
    pub prompt_count_at_last_commit: i64,
    /// `permissionPromptCount` (`:187`).
    pub permission_prompt_count: i64,
    /// `permissionPromptCountAtLastCommit` (`:188`).
    pub permission_prompt_count_at_last_commit: i64,
    /// `escapeCount` (`:190`).
    pub escape_count: i64,
    /// `escapeCountAtLastCommit` (`:191`).
    pub escape_count_at_last_commit: i64,
}

impl Default for AttributionState {
    /// The zero-everything shape of `createEmptyAttributionState()` (`:306`),
    /// with the empty surface that [`AttributionState::create_empty`] fills.
    fn default() -> Self {
        Self {
            file_states: BTreeMap::new(),
            session_baselines: BTreeMap::new(),
            surface: String::new(),
            starting_head_sha: None,
            prompt_count: 0,
            prompt_count_at_last_commit: 0,
            permission_prompt_count: 0,
            permission_prompt_count_at_last_commit: 0,
            escape_count: 0,
            escape_count_at_last_commit: 0,
        }
    }
}

impl AttributionState {
    /// `createEmptyAttributionState()`
    /// (`src/utils/commitAttribution.ts:306-319`).
    ///
    /// `surface` replaces `getClientSurface()` (`:310`), which is
    /// `process.env.CLAUDE_CODE_ENTRYPOINT ?? 'cli'` (`:229-231`). Oracle-
    /// verified: unset -> `"cli"`, but `""` -> `""` and `"0"` -> `"0"` — the `??`
    /// only replaces an *absent* env var, so an empty value is a real surface.
    pub fn create_empty(surface: &str) -> Self {
        // :307-318
        Self {
            surface: surface.to_owned(),
            ..Default::default()
        }
    }
}

/// `createEmptyAttributionState()`
/// (`src/utils/commitAttribution.ts:306-319`) — the zero-argument form, which
/// reads its `surface` from `getClientSurface()` (`:229-231`, ported as
/// [`client_surface_from_env`]) exactly as legacy does at `:310`.
///
/// Every other field is the literal at `:307-318`: two empty `Map`s (empty
/// `BTreeMap`s here), `startingHeadSha: null`, and six `0` counters.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn create_empty_attribution_state() -> AttributionState {
    AttributionState::create_empty(&client_surface_from_env())
}

/// UTF-16 code-unit length — what `s.length` reports in JS.
fn u16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `s[i]` for a JS string. `None` past the end models JS's `undefined`, which
/// compares unequal to everything — the loop bound already prevents it.
fn u16_at(units: &[u16], i: usize) -> Option<u16> {
    units.get(i).copied()
}

/// `computeFileModificationState()`
/// (`src/utils/commitAttribution.ts:325-380`) — the character arithmetic.
///
/// `path_key` is the already-normalized key: legacy re-derives it at `:332`
/// inside this function and uses it only for the `existing` lookup at `:368`,
/// so hoisting it out is equivalent (and keeps the injected `realpath` call to
/// one). `mtime` replaces the `Date.now()` default at `:408`.
///
/// The changed-region math (`:343-364`) is a common-prefix scan and a
/// common-suffix scan that cannot overlap, because the suffix loop is bounded
/// by `minLen - prefixEnd` (`:356`). Contribution is
/// `max(oldChangedLen, newChangedLen)` (`:364`). The empty-content branch
/// (`:338-341`) short-circuits all of it: a wipe credits the OLD length, a
/// creation credits the NEW length.
///
/// Returns `None` only to model legacy's `catch` at `:376-378`, which fires when
/// `normalizeFilePath` or the hash throws. Nothing in this port can throw, so
/// in practice the value is always `Some`; the `Option` keeps the caller's
/// "return the state unchanged" path (`:418-420`) honest.
pub fn compute_file_modification_state(
    existing_file_states: &BTreeMap<String, FileAttributionState>,
    path_key: &str,
    old_content: &str,
    new_content: &str,
    mtime: i64,
) -> Option<FileAttributionState> {
    let old_len = u16_len(old_content);
    let new_len = u16_len(new_content);

    let claude_contribution: i64 = if old_content.is_empty() || new_content.is_empty() {
        // :338-341
        if old_content.is_empty() {
            new_len as i64
        } else {
            old_len as i64
        }
    } else {
        let min_len = old_len.min(new_len);
        let old_units: Vec<u16> = old_content.encode_utf16().collect();
        let new_units: Vec<u16> = new_content.encode_utf16().collect();

        // :347-353
        let mut prefix_end = 0usize;
        while prefix_end < min_len
            && u16_at(&old_units, prefix_end) == u16_at(&new_units, prefix_end)
        {
            prefix_end += 1;
        }

        // :354-361
        let mut suffix_len = 0usize;
        while suffix_len < min_len - prefix_end
            && u16_at(&old_units, old_len - 1 - suffix_len)
                == u16_at(&new_units, new_len - 1 - suffix_len)
        {
            suffix_len += 1;
        }

        // :362-364
        let old_changed_len = old_len - prefix_end - suffix_len;
        let new_changed_len = new_len - prefix_end - suffix_len;
        old_changed_len.max(new_changed_len) as i64
    };

    // :368-369 — contributions ACCUMULATE: re-tracking the same edit twice
    // counts it twice. No dedup, no idempotence (pinned by
    // `contribution_accumulates_without_dedup`).
    let existing_contribution = existing_file_states
        .get(path_key)
        .map(|s| s.claude_contribution)
        .unwrap_or(0);

    // :371-375
    Some(FileAttributionState {
        content_hash: compute_content_hash(new_content),
        claude_contribution: existing_contribution + claude_contribution,
        mtime,
    })
}

/// The injected facts the tracking functions need to normalize paths.
#[derive(Clone, Copy)]
pub struct TrackContext<'a> {
    /// `getAttributionRepoRoot()` (`:83-86`, a gap — see [`gaps`]).
    pub cwd: &'a str,
    /// `path.sep`.
    pub sep: char,
    /// `fs.realpathSync`, `None` where it throws.
    pub realpath: Realpath<'a>,
}

/// `trackFileModification()` (`src/utils/commitAttribution.ts:402-433`).
///
/// Legacy's `_userModified` parameter (`:407`) is never read in the body, so it
/// is absent rather than carried as dead weight. `mtime` replaces the
/// `Date.now()` default (`:408`). The `logForDebugging` sink at `:425-427` is
/// dropped: this module is pure, and logging is an effect.
pub fn track_file_modification(
    state: &AttributionState,
    ctx: &TrackContext<'_>,
    file_path: &str,
    old_content: &str,
    new_content: &str,
    mtime: i64,
) -> AttributionState {
    // :410
    let normalized_path = normalize_file_path(file_path, ctx.cwd, ctx.sep, ctx.realpath);
    // :411-420
    let new_file_state = match compute_file_modification_state(
        &state.file_states,
        &normalized_path,
        old_content,
        new_content,
        mtime,
    ) {
        Some(s) => s,
        None => return state.clone(),
    };

    // :422-423
    let mut file_states = state.file_states.clone();
    file_states.insert(normalized_path, new_file_state);

    // :429-432 — `{...state, fileStates}`
    AttributionState {
        file_states,
        ..state.clone()
    }
}

/// `trackFileCreation()` (`src/utils/commitAttribution.ts:439-447`) — exact
/// delegation to a modification from `""` (`:446`).
pub fn track_file_creation(
    state: &AttributionState,
    ctx: &TrackContext<'_>,
    file_path: &str,
    content: &str,
    mtime: i64,
) -> AttributionState {
    // :446
    track_file_modification(state, ctx, file_path, "", content, mtime)
}

/// `trackFileDeletion()` (`src/utils/commitAttribution.ts:453-480`).
///
/// Not the delegation it resembles: the hash is forced to `""` (`:464`) instead
/// of `hash(oldContent)`, and the credit is the OLD length (`:461`, `:465`).
///
/// Signature widening, disclosed: legacy takes **no** mtime parameter and calls
/// `Date.now()` itself (`:466`), so it cannot be driven deterministically. The
/// port accepts the caller's clock rather than fake it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn track_file_deletion(
    state: &AttributionState,
    ctx: &TrackContext<'_>,
    file_path: &str,
    old_content: &str,
    mtime: i64,
) -> AttributionState {
    // :458-461
    let normalized_path = normalize_file_path(file_path, ctx.cwd, ctx.sep, ctx.realpath);
    let existing_contribution = state
        .file_states
        .get(&normalized_path)
        .map(|s| s.claude_contribution)
        .unwrap_or(0);
    let deleted_chars = u16_len(old_content) as i64;

    // :463-467
    let new_file_state = FileAttributionState {
        content_hash: String::new(),
        claude_contribution: existing_contribution + deleted_chars,
        mtime,
    };

    // :469-470
    let mut file_states = state.file_states.clone();
    file_states.insert(normalized_path, new_file_state);

    AttributionState {
        file_states,
        ..state.clone()
    }
}

/// One entry of `trackBulkFileChanges()`'s `changes` array
/// (`src/utils/commitAttribution.ts:491-497`).
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct BulkChange<'a> {
    /// `path` (`:492`).
    pub path: &'a str,
    /// `type` (`:493`).
    pub kind: BulkChangeKind,
    /// `oldContent` (`:494`).
    pub old_content: &'a str,
    /// `newContent` (`:495`).
    pub new_content: &'a str,
    /// `mtime` (`:496`); `None` is legacy's `change.mtime ?? Date.now()`
    /// (`:503`), resolved by the `now` argument.
    pub mtime: Option<i64>,
}

/// The `type` union at `src/utils/commitAttribution.ts:493`. `'created'` and
/// `'modified'` share the same branch (`:519`); only `'deleted'` diverges
/// (`:504`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum BulkChangeKind {
    /// `'modified'`
    Modified,
    /// `'created'`
    Created,
    /// `'deleted'`
    Deleted,
}

/// `trackBulkFileChanges()` (`src/utils/commitAttribution.ts:489-542`).
///
/// The point is ONE map copy (`:500`) mutated in place (`:510`, `:529`) rather
/// than `trackFileModification`'s copy-per-file, which the comment at
/// `:485-487` says avoids O(n²) on huge diffs. It is only an optimisation, not
/// different arithmetic: each later change still sees the accumulated earlier
/// contribution, which is what the single-file sequence does too (both add, so
/// a modified-then-deleted pair sums either way — pinned by
/// `bulk_changes_match_the_oracle_batches`).
///
/// `now` replaces `Date.now()` for entries whose `mtime` is absent (`:503`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn track_bulk_file_changes(
    state: &AttributionState,
    ctx: &TrackContext<'_>,
    changes: &[BulkChange<'_>],
    now: i64,
) -> AttributionState {
    // :500
    let mut file_states = state.file_states.clone();

    for change in changes {
        // :503
        let mtime = change.mtime.unwrap_or(now);
        let normalized_path = normalize_file_path(change.path, ctx.cwd, ctx.sep, ctx.realpath);
        match change.kind {
            // :504-518
            BulkChangeKind::Deleted => {
                let existing_contribution = file_states
                    .get(&normalized_path)
                    .map(|s| s.claude_contribution)
                    .unwrap_or(0);
                let deleted_chars = u16_len(change.old_content) as i64;
                file_states.insert(
                    normalized_path,
                    FileAttributionState {
                        content_hash: String::new(),
                        claude_contribution: existing_contribution + deleted_chars,
                        mtime,
                    },
                );
            }
            // :519-535 — 'modified' and 'created'
            BulkChangeKind::Modified | BulkChangeKind::Created => {
                // Legacy normalizes TWICE here (`:520-526` inside
                // computeFileModificationState at `:332`, and again for the key
                // at `:528`) on the same input. Collapsed to one call. The two
                // could disagree only if `realpathSync` returned different
                // values between them, which is a real (if unlikely) TOCTOU in
                // the original, not a behaviour to reproduce.
                if let Some(new_file_state) = compute_file_modification_state(
                    &file_states,
                    &normalized_path,
                    change.old_content,
                    change.new_content,
                    mtime,
                ) {
                    file_states.insert(normalized_path, new_file_state);
                }
            }
        }
    }

    // :538-541
    AttributionState {
        file_states,
        ..state.clone()
    }
}

/// `AttributionSnapshotMessage` (`src/types/logs.ts:208-219`).
///
/// The counters are OPTIONAL on the wire (`?` at `:213-218`) even though
/// `stateToSnapshotMessage` always writes them;
/// `restoreAttributionStateFromSnapshots` relies on that with `?? 0`
/// (`:920-926`). Modelled as required here because the Rust reader that would
/// encounter a legacy transcript does not exist yet — see [`gaps`].
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttributionSnapshotMessage {
    /// `type`, always `'attribution-snapshot'` (`:883`).
    #[serde(rename = "type")]
    pub kind: String,
    /// `messageId` (`:884`) — a UUID in legacy (`randomUUID()` at `:958`).
    pub message_id: String,
    /// `surface` (`:885`).
    pub surface: String,
    /// `fileStates` (`:886`) — the Map flattened to a plain object (`:876-880`).
    pub file_states: BTreeMap<String, FileAttributionState>,
    /// `promptCount` (`:887`).
    pub prompt_count: i64,
    /// `promptCountAtLastCommit` (`:888`).
    pub prompt_count_at_last_commit: i64,
    /// `permissionPromptCount` (`:889`).
    pub permission_prompt_count: i64,
    /// `permissionPromptCountAtLastCommit` (`:890`).
    pub permission_prompt_count_at_last_commit: i64,
    /// `escapeCount` (`:891`).
    pub escape_count: i64,
    /// `escapeCountAtLastCommit` (`:892`).
    pub escape_count_at_last_commit: i64,
}

/// The key order legacy's object literal emits
/// (`src/utils/commitAttribution.ts:882-893`), recorded so a serializer that
/// writes map order can be checked against `JSON.stringify` output and not
/// merely against parsed equality. Oracle-confirmed list.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SNAPSHOT_FIELD_ORDER: [&str; 10] = [
    "type",
    "messageId",
    "surface",
    "fileStates",
    "promptCount",
    "promptCountAtLastCommit",
    "permissionPromptCount",
    "permissionPromptCountAtLastCommit",
    "escapeCount",
    "escapeCountAtLastCommit",
];

/// `stateToSnapshotMessage()` (`src/utils/commitAttribution.ts:872-894`).
///
/// `message_id` replaces `randomUUID()`; see [`increment_prompt_count`] for the
/// only production caller.
///
/// Shape gap, deliberate and faithful: neither `sessionBaselines` nor
/// `startingHeadSha` appears in the snapshot (`:882-893` lists neither), so
/// save/restore loses them — pinned by
/// `snapshot_round_trip_drops_baselines_and_head_sha`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn state_to_snapshot_message(
    state: &AttributionState,
    message_id: &str,
) -> AttributionSnapshotMessage {
    // :876-880 — Map to plain object
    let file_states = state
        .file_states
        .iter()
        .map(|(path, file_state)| (snapshot_path_key(path), file_state.clone()))
        .collect();
    // :882-893
    AttributionSnapshotMessage {
        kind: "attribution-snapshot".to_owned(),
        message_id: message_id.to_owned(),
        surface: state.surface.clone(),
        file_states,
        prompt_count: state.prompt_count,
        prompt_count_at_last_commit: state.prompt_count_at_last_commit,
        permission_prompt_count: state.permission_prompt_count,
        permission_prompt_count_at_last_commit: state.permission_prompt_count_at_last_commit,
        escape_count: state.escape_count,
        escape_count_at_last_commit: state.escape_count_at_last_commit,
    }
}

/// `restoreAttributionStateFromSnapshots()`
/// (`src/utils/commitAttribution.ts:899-929`).
///
/// Only the LAST snapshot is read (`:909`): these are full-state dumps, not
/// deltas, and the comment at `:904-908` records that SUMMING across snapshots
/// caused quadratic growth on restore (837 snapshots x 280 files -> 1.15
/// quadrillion chars for a 5KB file). Quirk preserved rather than "fixed": a
/// path present only in an earlier snapshot is **dropped**, because `fileStates`
/// is rebuilt from the last dump alone (`:915-917`) with no merge.
///
/// `default_surface` replaces `getClientSurface()` inside
/// `createEmptyAttributionState()` (`:902`), which is what an EMPTY snapshot
/// list returns (`:910-912`) — so in that case the surface is the environment's
/// current entrypoint, not any snapshot's.
pub fn restore_attribution_state_from_snapshots(
    snapshots: &[AttributionSnapshotMessage],
    default_surface: &str,
) -> AttributionState {
    // :902
    let mut state = AttributionState::create_empty(default_surface);

    // :909-912
    let Some(last_snapshot) = snapshots.last() else {
        return state;
    };

    // :914-917
    state.surface = last_snapshot.surface.clone();
    for (path, file_state) in &last_snapshot.file_states {
        state.file_states.insert(path.clone(), file_state.clone());
    }

    // :919-926
    state.prompt_count = last_snapshot.prompt_count;
    state.prompt_count_at_last_commit = last_snapshot.prompt_count_at_last_commit;
    state.permission_prompt_count = last_snapshot.permission_prompt_count;
    state.permission_prompt_count_at_last_commit =
        last_snapshot.permission_prompt_count_at_last_commit;
    state.escape_count = last_snapshot.escape_count;
    state.escape_count_at_last_commit = last_snapshot.escape_count_at_last_commit;

    state
}

/// `attributionRestoreStateFromLog()`
/// (`src/utils/commitAttribution.ts:934-940`).
///
/// Legacy's shape is `(snapshots, onUpdateState) -> void`: it computes the
/// state and pushes it into app state through the callback (its only caller is
/// `src/utils/sessionRestore.ts:116`). The setter IS the effect, so the port
/// returns the value instead; a caller wanting the legacy shape wraps this in
/// one line.
pub fn attribution_restore_state_from_log(
    snapshots: &[AttributionSnapshotMessage],
    default_surface: &str,
) -> AttributionState {
    // :938
    restore_attribution_state_from_snapshots(snapshots, default_surface)
}

/// `incrementPromptCount()` (`src/utils/commitAttribution.ts:950-961`).
///
/// Returns the new state AND the snapshot legacy would hand to `saveSnapshot`
/// (`:959`) — persisting it is an effect and stays with the caller.
/// `message_id` replaces `randomUUID()` (`:958`).
///
/// Ordering worth knowing: the snapshot is built from the ALREADY incremented
/// state (`:954-957` then `:958`), so a restored `promptCount` counts the prompt
/// that is just starting.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn increment_prompt_count(
    attribution: &AttributionState,
    message_id: &str,
) -> (AttributionState, AttributionSnapshotMessage) {
    // :954-957
    let new_attribution = AttributionState {
        prompt_count: attribution.prompt_count + 1,
        ..attribution.clone()
    };
    // :958
    let snapshot = state_to_snapshot_message(&new_attribution, message_id);
    // :960
    (new_attribution, snapshot)
}

/// The machinery this module needs from outside itself, item by item.
///
/// WARNING about this list: its header once read "NOT ported" and that is no
/// longer true of most of it, so do not treat an entry here as a gap without
/// grepping for it. `getAttributionRepoRoot`, `getGitDiffSize`, `isFileDeleted`,
/// `getStagedFiles`, `isGitTransientState` and `stateToSnapshotMessage` are all
/// DEFINED below, and `calculateCommitAttribution`/`isGeneratedFile` were ported
/// in this file's `## The aggregator` section. What each entry does still record
/// is whether it has a production CALLER, which is the question that actually
/// matters; the accurate oracle for that is `cargo check --bin codeness` without
/// `--tests`, whose never-used warnings are deliberately left in place.
///
/// - `getAttributionRepoRoot()` (`:83-86`) — needs `getCwd()`
///   (`src/utils/cwd.js`, AsyncLocalStorage agent-worktree overrides) and
///   `findGitRoot()` (`src/utils/git.js`, walks the disk) with
///   `getOriginalCwd()` (`src/bootstrap/state.js`) as fallback. Modeled
///   throughout as the `cwd` parameter.
/// - `isInternalModelRepo()` (`:114-129`) — the `sequential()` memoization plus
///   `getRemoteUrlForDir()` (`src/utils/git/gitFilesystem.js`, spawns git). The
///   decision is ported as [`remote_url_matches_allowlist`]; the cache is
///   modeled by [`RepoClass`].
/// - `getFileMtime()` (`:387-396`) — PORTED as [`get_file_mtime`] for the
///   `Edit`/`Write` call site. Legacy uses `fs/promises.stat()` and
///   `Date.now()` on failure; here the stat is synchronous (the caller has
///   already written the file) and the clock is injected.
/// - `stateToSnapshotMessage()` (`:872-894`) — still unported, so nothing ever
///   writes an attribution snapshot to a transcript. The pure reader
///   [`restore_attribution_state_from_snapshots`] therefore has no Rust writer.
/// - `calculateCommitAttribution()` (`:548-743`) — the aggregator. Needs
///   `getSessionId()`, `isGeneratedFile()` (`src/utils/generatedFiles.js`), a
///   `stat()` per staged file, `isFileDeleted()` and `getGitDiffSize()` (both
///   spawn git), and a `Promise.all`. **PORTED below** as
///   [`calculate_commit_attribution`] (with the arithmetic split out as
///   [`aggregate_commit_attribution`] so the four reads can be injected), and
///   `isGeneratedFile` itself ported as [`is_generated_file`] — its only legacy
///   consumer is the `:620` call inside this function. Every rule listed below is
///   implemented and pinned by `mod aggregate_tests` plus the 34-row live-legacy
///   corpus in `tests/golden/commit_attribution_oracle.jsonl`:
///   earliest-baseline-wins (`:586-590`), contribution summing across merged
///   states (`:602-613`), `Math.round` percentages (`:679`, `:717`), the
///   `diffSize > 0 ? diffSize : 100` floor for an untracked deletion (`:647`),
///   `diffSize > 0 ? diffSize : stats.size` for an untracked modification
///   (`:663`), `Math.max(0, …)` clamping (`:675-676`), the Map-or-plain-object
///   serialization tolerance (`:575-601`), and the `states[0]!.surface` choice
///   that ignores every later state's surface (`:629`). What is still unported is
///   the CALLER: `getPRAttributionData` (`attribution.ts:185-211`), which needs
///   the transcript-derived `promptCount`/`memoryAccessCount` that no Rust
///   function produces yet — see `.lane/next-site.md` and the note on
///   [`AttributionError`].
/// - `getGitDiffSize()` (`:751-788`) — spawns `git diff --cached --stat`
///   (5s timeout), parses `(insertions + deletions) * 40` from the summary
///   line. Pure given stdout; not ported for the same reason.
/// - `isFileDeleted()` (`:793-812`) — spawns `git diff --cached
///   --name-status`, tests `startsWith('D\t')`.
/// - `getStagedFiles()` (`:817-835`) — spawns `git diff --cached --name-only`.
/// - `isGitTransientState()` (`:843-867`) — `resolveGitDir()` plus `stat()` of
///   `rebase-merge`, `rebase-apply`, `MERGE_HEAD`, `CHERRY_PICK_HEAD`,
///   `BISECT_LOG`.
/// - Every `logForDebugging` / `logError` sink (`:377`, `:425`, `:472`, `:516`,
///   `:531`, `:831`) — dropped, being effects.
#[allow(dead_code)]
pub mod gaps {}

// ---------------------------------------------------------------------------
// Effecting core: attribution repo root and git inspection
// ---------------------------------------------------------------------------

/// `getAttributionRepoRoot()` (`src/utils/commitAttribution.ts:83-86`) —
/// literally `findGitRoot(getCwd()) ?? getOriginalCwd()`.
///
/// Git-root discovery is the already-ported [`crate::teleport::find_git_root`]
/// (`rust/teleport.rs:981`, which is `src/utils/git.ts:27-97`). `current_dir`
/// replaces `getCwd()` (`src/utils/cwd.js`, which honours the per-agent
/// AsyncLocalStorage worktree override), and `original_cwd` replaces
/// `getOriginalCwd()` (`src/bootstrap/state.ts:500-502`); both arrive as
/// parameters because this module takes its globals by argument. The comment at
/// `:78-82` states the purpose: resolving the root handles the `cd subdir` case
/// so keys stay repo-relative.
///
/// Two deviations, both inherited and disclosed:
/// - legacy memoizes `findGitRoot` in an LRU of 50 (`src/utils/git.ts:27-97`,
///   `:97-110`), so a directory whose `.git` appears or disappears mid-session
///   keeps its first answer; there is no cache here.
/// - legacy returns `current.normalize('NFC')` (`src/utils/git.ts:48`, `:71`);
///   `find_git_root` does not NFC-normalize.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_attribution_repo_root(current_dir: &str, original_cwd: &str) -> String {
    // :85
    match crate::teleport::find_git_root(std::path::Path::new(current_dir)) {
        Some(root) => root.to_string_lossy().into_owned(),
        None => original_cwd.to_owned(),
    }
}

/// What one `execFileNoThrowWithCwd` (`src/utils/execFileNoThrow.ts:89-150`)
/// call resolved to. Legacy always resolves — the wrapper converts every spawn
/// failure into `{stdout: '', stderr: '', code: 1}` (`:145-148`) and every
/// non-zero exit into `{stdout, stderr, code}` with the output preserved
/// (`preserveOutputOnError` defaults to `true`, `:95`, and none of the callers
/// below override it). So `code` is the only failure signal, and there is no
/// error channel to model.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
struct GitOutput {
    stdout: String,
    code: i32,
}

/// Spawn `git <args>` in `cwd` with a hard wall-clock limit, mirroring the
/// `{cwd, timeout: 5000}` every caller here passes.
///
/// The pipe is drained on a helper thread so a large `--stat`/`--name-only`
/// listing cannot deadlock the spawn (legacy's execa reads the streams
/// concurrently); on timeout the child is killed and reported as `code: 1` with
/// empty stdout, which is what execa's `timeout` + `reject: false` path yields
/// for these callers (`result.exitCode ?? 1`, `src/utils/execFileNoThrow.ts:124`)
/// and what every consumer below treats as "return the default".
///
/// `git` is looked up on `PATH` by the OS, the same effective behaviour as
/// legacy's memoized `gitExe()` (`src/utils/git.ts:212-216`,
/// `whichSync('git') || 'git'`); the env is inherited, as it is when legacy
/// passes `env: undefined`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn git_in_cwd(cwd: &str, args: &[&str], timeout: std::time::Duration) -> GitOutput {
    let child = std::process::Command::new("git")
        .current_dir(cwd)
        .args(args)
        .stdout(std::process::Stdio::piped())
        // Legacy does not read stderr and execa captures it; piping (not
        // inheriting) keeps a git warning from landing in the user's TUI.
        .stderr(std::process::Stdio::null())
        .stdin(std::process::Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        // :145-148 — the spawn itself failed.
        return GitOutput {
            stdout: String::new(),
            code: 1,
        };
    };
    let Some(pipe) = child.stdout.take() else {
        let _ = child.kill();
        return GitOutput {
            stdout: String::new(),
            code: 1,
        };
    };
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut handle = pipe;
        // A short read error is legacy's `result.stdout || ''` at `:126`.
        let _ = handle.read_to_end(&mut buf);
        buf
    });

    let deadline = std::time::Instant::now() + timeout;
    // Assigned on the only path that reaches the read below (the `Ok(Some)`
    // arm); every other exit from here is an early `return`.
    let exit_code;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                // `result.exitCode ?? 1` (`:124`): a signal-killed child reports
                // no exit code and is therefore reported as 1, which every
                // caller here reads as "return the default".
                exit_code = status.code().unwrap_or(1);
                break;
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    return GitOutput {
                        stdout: String::new(),
                        code: 1,
                    };
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = reader.join();
                return GitOutput {
                    stdout: String::new(),
                    code: 1,
                };
            }
        }
    }
    let bytes = match reader.join() {
        Ok(bytes) => bytes,
        Err(_) => Vec::new(),
    };
    // execa decodes with utf8; a lossy decode is the closest Rust equivalent
    // and only differs on output git would not itself produce as invalid UTF-8.
    GitOutput {
        stdout: String::from_utf8_lossy(&bytes).into_owned(),
        code: exit_code,
    }
}

/// The 5s limit every function in this file passes to git (`:759`, `:800`,
/// `:824`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(5000);

/// `getStagedFiles()` (`src/utils/commitAttribution.ts:817-835`) —
/// `git diff --cached --name-only` in the repo root.
///
/// `cwd` replaces `getAttributionRepoRoot()` (`:818`). The failure mode is the
/// contract: a non-zero exit or empty stdout is `[]` (`:827-834`), and the
/// `catch` at `:830-832` only feeds `logError` (an effect, dropped) before
/// falling through to the same `[]`. An empty staging area therefore stays
/// empty — never a plausible guess.
///
/// `split('\n').filter(Boolean)` (`:828`) drops the trailing empty field and
/// any blank line, so git's CRLF-free path listing maps one entry per line. The
/// quirk that a *filename containing a newline* is split into two bogus entries
/// is legacy's and is preserved rather than fixed.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_staged_files(cwd: &str) -> Vec<String> {
    // :821-825
    let result = git_in_cwd(cwd, &["diff", "--cached", "--name-only"], GIT_TIMEOUT);
    // :827-829
    if result.code == 0 && !result.stdout.is_empty() {
        return result
            .stdout
            .split('\n')
            .filter(|line| !line.is_empty())
            .map(|line| line.to_owned())
            .collect();
    }
    // :834
    Vec::new()
}

/// `isFileDeleted()` (`src/utils/commitAttribution.ts:793-812`) —
/// `git diff --cached --name-status -- <path>`, then
/// `stdout.trim().startsWith('D\t')` (`:805`).
///
/// The `D\t` prefix is checked on the TRIMMED output, so the status letter of
/// the FIRST entry decides: a staged rename (`R100\told\tnew`) or modification
/// (`M\tfile`) is not a deletion, and neither is a multi-file answer whose first
/// line is anything else. Every failure path (`:803` non-zero or empty, `:807`
/// the swallowed `catch`) returns `false` — `false` is the default, not an
/// error.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_file_deleted(cwd: &str, file_path: &str) -> bool {
    // :797-801 — argv is exactly legacy's, with the path after `--`.
    let result = git_in_cwd(
        cwd,
        &["diff", "--cached", "--name-status", "--", file_path],
        GIT_TIMEOUT,
    );
    // :803-806
    if result.code == 0 && !result.stdout.is_empty() {
        return crate::sandbox::js_trim(&result.stdout).starts_with("D\t");
    }
    // :811
    false
}

/// `getGitDiffSize()` (`src/utils/commitAttribution.ts:751-788`) —
/// `git diff --cached --stat -- <path>`, then `(insertions + deletions) * 40`
/// from the summary line.
///
/// The `* 40` at `:780` is legacy's own approximation ("~40 chars average",
/// `:777`), and it is the value the aggregator at `:647`/`:663` compares against
/// zero — so it is ported as an exact integer rule, not reinterpreted as lines.
///
/// Only lines containing `file changed` or `files changed` are parsed
/// (`:773`); the per-file `" a.txt | 3 +++"` lines contribute nothing, and a
/// summary line whose regex misses yield `0` (`:778-779`). Everything else —
/// non-zero exit, empty stdout, the swallowed `catch` — is `0` (`:762-764`,
/// `:785-787`), which is why callers distinguish "no diff" from "diff of size N"
/// themselves.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_git_diff_size(cwd: &str, file_path: &str) -> i64 {
    // :756-760
    let result = git_in_cwd(
        cwd,
        &["diff", "--cached", "--stat", "--", file_path],
        GIT_TIMEOUT,
    );
    // :762-764
    if result.code != 0 || result.stdout.is_empty() {
        return 0;
    }
    // :768-769
    let mut total_changes: i64 = 0;
    for line in result.stdout.split('\n').filter(|l| !l.is_empty()) {
        // :772-773
        if !line.contains("file changed") && !line.contains("files changed") {
            continue;
        }
        // :774-780 — `(\d+) insertions?` / `(\d+) deletions?`, first match wins.
        let insertions = js_match_digits_space_word(line, "insertion").unwrap_or(0);
        let deletions = js_match_digits_space_word(line, "deletion").unwrap_or(0);
        total_changes += (insertions + deletions) * 40;
    }
    // :784 — note that no summary line at all is `0`, not an error.
    total_changes
}

/// JS's `/(\d+) <word>/` (used for `insertions?` and `deletions?` at
/// `src/utils/commitAttribution.ts:774-775`): the LEFTMOST position from which
/// one-or-more ASCII digits, then exactly one space, then `word`, all match —
/// returning the digit run. `None` is a regex miss, which the caller turns
/// into `0` (`:778-779`).
///
/// The backtracking is real and matters: on git's
/// `"1 file changed, 3 insertions(+), 2 deletions(-)"` both words have their
/// digits immediately before them, but a line like `"12 34 insertions"` matches
/// at `34`, not `12`, because the run starting at `12` cannot reach the word
/// (the regex needs digits-space-word with one space). Since `\d+` always
/// consumes the whole run to its end, a shorter backtrack can only be followed
/// by a digit rather than the required space, so testing the full run at each
/// start position is the whole rule.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn js_match_digits_space_word(line: &str, word: &str) -> Option<i64> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let mut end = i;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        // Greedy `\d+` then the literal ' ' then the word.
        if bytes.get(end) == Some(&b' ') && line[end + 1..].starts_with(word) {
            // parseInt(match[1], 10) — leading zeros are fine, and a digit run
            // too wide for i64 saturates rather than becoming a spurious 0.
            let mut value: i64 = 0;
            for b in &bytes[i..end] {
                value = value.saturating_mul(10).saturating_add(i64::from(b - b'0'));
            }
            return Some(value);
        }
        // No start inside this digit run can match (see the doc above).
        i = end;
    }
    None
}

/// Node's `join(dir, name)` for exactly one separator: duplicate separators at
/// the seam are collapsed, so `join("C:\\", ".git")` is `C:\.git` and
/// `join("C:\a\", ".git")` is `C:\a\.git`. Handing these to the Windows APIs
/// un-collapsed (`C:\a\\.git`) usually works but is precisely the path-spelling
/// class that has silently changed behaviour in this repo, so the collapse is
/// done here rather than trusted to the OS.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn join_under(dir: &str, sep: char, name: &str) -> String {
    let trimmed = dir.trim_end_matches([sep, if sep == '\\' { '/' } else { '\\' }]);
    if trimmed.is_empty() {
        // `join('', '.git')` in Node is `/.git` — the separator survives.
        return format!("{sep}{name}");
    }
    format!("{trimmed}{sep}{name}")
}

/// `resolveGitDir()` (`src/utils/git/gitFilesystem.ts:40-76`) — the actual
/// `.git` DIRECTORY for a repo, following the worktree/submodule indirection.
///
/// `start_path` replaces the `resolve(startPath ?? getCwd())` at `:43`. Returns
/// `None` for `null` (`:51`, `:74`). The `resolveGitDirCache` Map at `:28` is
/// not ported (see the disclosure on [`get_attribution_repo_root`]); the only
/// observable difference is that a `.git` layout changed mid-session is seen
/// here immediately, where legacy would keep answering from its cache.
///
/// The control flow at `:56-71` is worth reading twice, because the fall-through
/// is load-bearing: `.git` being a FILE whose content does not start with
/// `gitdir:` returns `<root>/.git` ITSELF (`:70`), not `null` — legacy only
/// bails to `null` when the stat throws (`:72-75`) or there is no git root.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn resolve_git_dir(start_path: &str, sep: char) -> Option<String> {
    // :49 — findGitRoot already resolves lexically; teleport's
    // `lexical_absolute` covers `resolve(startPath)` at `:43`.
    let root = crate::teleport::find_git_root(std::path::Path::new(start_path))?;
    let root = root.to_string_lossy().into_owned();
    // :55
    let git_path = format!("{root}{sep}.git");
    let meta = std::fs::metadata(&git_path).ok()?;
    if meta.is_file() {
        // :58-67 — worktree/submodule pointer file.
        let Ok(content) = std::fs::read_to_string(&git_path) else {
            // A read throw is NOT caught by legacy's `try` either — legacy's
            // `stat` succeeded, so only the stat is guarded there; but a failed
            // read cannot produce a directory, so `null` is the only honest
            // answer and legacy would have propagated the rejection.
            return None;
        };
        // :61 — `.trim()` then the `gitdir:` prefix test, then `.trim()` again.
        let trimmed = crate::sandbox::js_trim(&content);
        if let Some(raw_dir) = trimmed.strip_prefix("gitdir:") {
            // :63-66 — resolve(root, rawDir.trim()). Deliberately NOT
            // `expand_file_path`: that port keeps an absolute input verbatim
            // (legacy `:297-299`) because `expandFilePath` never normalizes,
            // whereas Node's `resolve()` DOES normalize its absolute argument.
            let raw = crate::sandbox::js_trim(raw_dir);
            let joined = if is_absolute(raw, sep) {
                raw.to_owned()
            } else if raw.is_empty() {
                root.clone()
            } else {
                format!("{root}{sep}{raw}")
            };
            return Some(node_normalize(&joined, sep));
        }
    }
    // :70-71 — regular repo, and the file-without-a-gitdir-pointer case too.
    Some(git_path)
}

/// `isGitTransientState()` (`src/utils/commitAttribution.ts:843-867`) — are we
/// mid rebase / merge / cherry-pick / bisect?
///
/// `cwd` replaces `getAttributionRepoRoot()` (`:844`) and `sep` is
/// `path.sep` for the `join(gitDir, indicator)` at `:858`. The indicator list at
/// `:847-853` is the whole contract: `rebase-merge`, `rebase-apply`,
/// `MERGE_HEAD`, `CHERRY_PICK_HEAD`, `BISECT_LOG`, tested by `stat` (so a
/// DIRECTORY counts, which matters for the two `rebase-*` entries, and a plain
/// existence check would too).
///
/// No git is spawned — legacy never asks git here, it reads `.git` directly, so
/// a repo with a hand-written `.git/MERGE_HEAD` reads as transient exactly as it
/// does under legacy. `resolveGitDir` returning `null` short-circuits to `false`
/// (`:845`), and every `stat` failure is swallowed to `false` (`:859-862`);
/// there is no error path at all.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_git_transient_state(cwd: &str, sep: char) -> bool {
    // :844-845
    let Some(git_dir) = resolve_git_dir(cwd, sep) else {
        return false;
    };
    // :847-866 — legacy runs the five stats concurrently; order is
    // unobservable, so this is a sequential any-pass.
    const INDICATORS: [&str; 5] = [
        "rebase-merge",
        "rebase-apply",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "BISECT_LOG",
    ];
    INDICATORS.iter().any(|indicator| {
        // :858 — only `stat()` succeeding counts; legacy reads no content and
        // makes no kind check.
        std::fs::metadata(format!("{git_dir}{sep}{indicator}")).is_ok()
    })
}

// ---------------------------------------------------------------------------
// Provisional process-global tracker
// ---------------------------------------------------------------------------

/// What the tracking helpers need from the caller, held in one place so a tool
/// call site does not have to thread five facts through.
///
/// Every field replaces a legacy global read, and each stays injectable so a
/// test can drive the whole path without touching the process env or the disk
/// beyond its own tempdir.
#[derive(Debug, Clone)]
pub struct Tracker {
    /// The state the pure functions thread through — legacy's
    /// `AppState.attribution` (`src/state/AppStateStore.ts:511`).
    pub state: AttributionState,
    /// `getAttributionRepoRoot()` (`src/utils/commitAttribution.ts:83-86`).
    ///
    /// DEVIATION, disclosed: legacy resolves `getCwd()` through
    /// `findGitRoot(cwd) ?? getOriginalCwd()`. Git-root discovery is part of the
    /// unported effecting half, so the default here is the *process* cwd; an
    /// Edit made from a git subdirectory therefore keys differently than it
    /// would under legacy. Callers that know the repo root install it explicitly.
    pub cwd: String,
    /// `path.sep` (`:278`, `:282`).
    pub sep: char,
}

impl Tracker {
    /// A fresh tracker for `surface`, mirroring
    /// `createEmptyAttributionState()` (`:306`) plus the injected repo root.
    pub fn new(surface: &str, cwd: &str, sep: char) -> Self {
        Self {
            state: AttributionState::create_empty(surface),
            cwd: cwd.to_owned(),
            sep,
        }
    }
}

/// The slot. `Mutex` is not a concurrency design here — it is only what Rust
/// requires to mutate a `static` without `unsafe`; nothing is spawned and no
/// lock is held across an await (this module has no async).
static TRACKER_SLOT: OnceLock<Mutex<Option<Tracker>>> = OnceLock::new();

fn tracker_slot() -> &'static Mutex<Option<Tracker>> {
    TRACKER_SLOT.get_or_init(|| Mutex::new(None))
}

/// Install (or replace, with `None` to clear) the session's tracker, returning
/// what was there before. Used by the session wiring and by tests; the
/// recording path also self-installs a default so a tool call can never lose
/// data merely because nothing wired it up first.
#[allow(dead_code)] // the session owner lands in a follow-up commit
pub fn set_tracker(tracker: Option<Tracker>) -> Option<Tracker> {
    let mut slot = tracker_slot().lock().unwrap_or_else(|e| e.into_inner());
    std::mem::replace(&mut *slot, tracker)
}

/// Read the current tracker out of the slot.
#[allow(dead_code)] // see `set_tracker`
pub fn tracker() -> Option<Tracker> {
    tracker_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// `getClientSurface()` (`:229-231`) — `process.env.CLAUDE_CODE_ENTRYPOINT ??
/// 'cli'`. The `??` only substitutes for an *absent* variable, so an empty
/// value is a real surface (`""` -> `""`), which the oracle pinned; `env::var`'s
/// `Err`/`Ok("")` split reproduces that exactly.
fn client_surface_from_env() -> String {
    std::env::var("CLAUDE_CODE_ENTRYPOINT").unwrap_or_else(|_| "cli".to_owned())
}

/// `path.sep` for this platform. `pub` so the `file_tools` call site and its
/// tests build a tracker without re-deciding the separator.
pub const fn platform_sep() -> char {
    if cfg!(windows) { '\\' } else { '/' }
}

/// Current wall clock in ms since the epoch, replacing legacy's `Date.now()`.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Drop a Windows verbatim (`\\?\…`, `\\.\…`) prefix, restoring the spelling
/// Node's `fs.realpathSync` / `path` functions use.
///
/// Rust's `fs::canonicalize` — which `Workspace::resolve_file` calls — yields
/// `\\?\D:\x\y.rs`, a form that (a) never equals the repo-root prefix, so
/// `normalize_file_path` would return it verbatim at `:290` and every key would
/// be an absolute junk string, and (b) has no `realpath` counterpart in legacy.
/// Stripping is the minimum needed to keep keys in legacy's space; on
/// non-Windows paths, and on any path that simply does not carry the prefix,
/// this returns the input unchanged. `\\?\UNC\server\share\a` becomes
/// `\\server\share\a`, Node's own spelling for the same share.
pub fn strip_verbatim(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        return rest.to_owned();
    }
    if let Some(rest) = path.strip_prefix(r"\\.\") {
        return rest.to_owned();
    }
    path.to_owned()
}

/// `getFileMtime()` (`src/utils/commitAttribution.ts:387-396`).
///
/// Legacy performs real I/O here: `stat(expandFilePath(normalizeFilePath(p)))`
/// and takes `mtimeMs`, falling back to `Date.now()` when the stat throws. This
/// does the same `stat`, so an mtime is never invented; `now_ms` is the injected
/// stand-in for `Date.now()` on the failure path only.
pub fn get_file_mtime(path: &str, now_ms: i64) -> i64 {
    // :391-392
    if let Ok(meta) = std::fs::metadata(path) {
        if let Ok(then) = meta.modified() {
            if let Ok(d) = then.duration_since(UNIX_EPOCH) {
                return d.as_millis() as i64;
            }
        }
    }
    // :394
    now_ms
}

/// Record one Claude-authored change, taking the state from the slot and
/// writing the result back. `prior` is `None` for a file that did not exist,
/// which routes to [`track_file_creation`] exactly as legacy's separate entry
/// point does; `Some(old)` routes to [`track_file_modification`].
///
/// `realpath` is injected as `None` ("throws"): production must not feed
/// `normalize_file_path` the result of `std::fs::canonicalize`, which on Windows
/// is a `\\?\`-prefixed path legacy's `fs.realpathSync` never yields — using it
/// would silently change every map key. The faithful realpath port belongs with
/// the unported effecting half.
///
/// Returns the stored per-file state, or `None` if no tracker is installed
/// (which cannot happen through this function: it self-installs a default).
fn record_through_slot(
    file_path: &str,
    prior: Option<&str>,
    new_content: &str,
    mtime: i64,
) -> Option<FileAttributionState> {
    let mut slot = tracker_slot().lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        // Mirror `main.tsx:2999` / `AppStateStore.ts:511`, which seed a fresh
        // state at session start. Self-installing keeps a tool call from
        // silently recording nothing.
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        *slot = Some(Tracker::new(
            &client_surface_from_env(),
            &cwd,
            platform_sep(),
        ));
    }
    let tracker = slot.as_mut()?;

    let none_realpath = |_p: &str| -> Option<String> { None };
    let ctx = TrackContext {
        cwd: &tracker.cwd,
        sep: tracker.sep,
        realpath: &none_realpath,
    };

    let updated = match prior {
        Some(old_content) => track_file_modification(
            &tracker.state,
            &ctx,
            file_path,
            old_content,
            new_content,
            mtime,
        ),
        None => track_file_creation(&tracker.state, &ctx, file_path, new_content, mtime),
    };
    let key = normalize_file_path(file_path, &tracker.cwd, tracker.sep, &none_realpath);
    let stored = updated.file_states.get(&key).cloned();
    tracker.state = updated;
    stored
}

/// `trackFileModification` (`:402`) reached through the slot: "Called after
/// Edit/Write tool completes" (`:400`).
pub fn record_file_modification(
    file_path: &str,
    old_content: &str,
    new_content: &str,
    mtime: i64,
) -> Option<FileAttributionState> {
    record_through_slot(file_path, Some(old_content), new_content, mtime)
}

/// `trackFileCreation` (`:439`) reached through the slot.
pub fn record_file_creation(
    file_path: &str,
    content: &str,
    mtime: i64,
) -> Option<FileAttributionState> {
    record_through_slot(file_path, None, content, mtime)
}

/// The slot is process-global, so every test that drives it — here **and** in
/// `rust/tools/file_tools.rs`, which reaches it through the real `Edit`/`Write`
/// path — must hold this lock (its own, not the slot's) or the assertions race.
/// Lives at module scope rather than inside `mod tests` precisely so the
/// `file_tools` tests can take the same lock; one private test module cannot
/// see another's.
#[cfg(test)]
static TRACKER_TEST_GUARD: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub fn lock_tracker_for_tests() -> std::sync::MutexGuard<'static, ()> {
    TRACKER_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// The aggregator: `calculateCommitAttribution()`
// ---------------------------------------------------------------------------

/// The four facts legacy reads per staged file, each through a different seam.
///
/// Held as closures rather than as a pre-computed table because legacy's calls
/// are ORDERED and CONDITIONAL: `getGitDiffSize()` runs only in the untracked
/// deletion arm (`:646`) and the baseline arm (`:662`), never for a tracked file
/// (`:656-659`), and `stat()` is never reached for a deleted file (`:635-648`
/// precedes `:654`). Pre-computing all four per file would spawn git for files
/// legacy leaves alone, so the seams stay lazy and the aggregator decides when
/// to pull them.
#[derive(Clone)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct FactReader<'a> {
    /// `isGeneratedFile(file)` (`src/utils/generatedFiles.ts:85`), consulted
    /// first (`:620`) — before the `states[0]!` read at `:629`, which is why an
    /// all-generated staging area never throws on an empty state list.
    pub is_generated: std::rc::Rc<dyn Fn(&str) -> bool + 'a>,
    /// `isFileDeleted(file)` (`:635`) — `git diff --cached --name-status`.
    pub is_deleted: std::rc::Rc<dyn Fn(&str) -> bool + 'a>,
    /// `stat(join(cwd, file))` (`:654`) reduced to `size`, the only field read.
    /// `None` models a throwing `stat` (absent file, or a join that escaped the
    /// repo), which drops the file from the output entirely (`:668-671`).
    pub file_size: std::rc::Rc<dyn Fn(&str) -> Option<i64> + 'a>,
    /// `getGitDiffSize(file)` (`:646`, `:662`) — `(insertions + deletions) * 40`.
    pub diff_size: std::rc::Rc<dyn Fn(&str) -> i64 + 'a>,
}

/// `FileAttribution` (`src/utils/commitAttribution.ts:207-212`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct FileAttribution {
    pub claude_chars: i64,
    pub human_chars: i64,
    /// `percent` — `Math.round(clause/total*100)`, `0` when the total is zero
    /// (`:679`).
    pub percent: u32,
    /// `surface` — always `states[0].surface`, for every file, whatever state
    /// actually tracked it (`:629`, `:687`).
    pub surface: String,
}

/// `AttributionSummary` (`src/utils/commitAttribution.ts:197-202`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct AttributionSummary {
    pub claude_percent: u32,
    pub claude_chars: i64,
    pub human_chars: i64,
    /// `surfaces` (`:201`) — `Array.from(new Set(...))` over EVERY state
    /// (`:557`, `:571`, `:736`): first-seen order, deduplicated, and independent
    /// of whether that state contributed any file. An ordered `Vec` precisely
    /// because a sorted map would change this array.
    pub surfaces: Vec<String>,
}

/// One entry of `surfaceBreakdown` (`src/utils/commitAttribution.ts:720-723`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SurfaceCount {
    pub claude_chars: i64,
    pub percent: u32,
}

/// `AttributionData` (`src/utils/commitAttribution.ts:217-224`) — the object
/// legacy writes to git notes and that `attribution.ts:351` reads
/// `summary.claudePercent` from.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct AttributionData {
    /// `version`, literal `1` (`:731`).
    pub version: u32,
    pub summary: AttributionSummary,
    /// `files` (`:220`). DEVIATION, disclosed: legacy's `Record` keeps
    /// first-insertion key order, a `BTreeMap` sorts. Only JSON key order is
    /// affected, and every consumer here parses it as an object — the same
    /// choice the module documents for `AttributionState::file_states` at
    /// `:423-426`, which this port is the first function to make observable.
    pub files: BTreeMap<String, FileAttribution>,
    pub surface_breakdown: BTreeMap<String, SurfaceCount>,
    /// `excludedGenerated` (`:223`) — the staged paths skipped as generated, in
    /// staging order, WITH duplicates: the `push` at `:697` has no dedup, unlike
    /// the merged maps.
    pub excluded_generated: Vec<String>,
    /// `sessions` (`:224`) — always exactly one element, the CURRENT session id
    /// (`:741` passes `[sessionId]`, never a per-state id), replacing
    /// `getSessionId()` (`src/bootstrap/state.ts:431`).
    pub sessions: Vec<String>,
}

/// The key order legacy's literal at `src/utils/commitAttribution.ts:730-742`
/// emits. Measured from the live export (`.lane/probe/cattr.mjs`: identical on
/// all 18 runs). Recorded for the reason [`SNAPSHOT_FIELD_ORDER`] is — so a
/// serializer can be checked for order and not merely for parsed equality.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const ATTRIBUTION_DATA_FIELD_ORDER: [&str; 6] = [
    "version",
    "summary",
    "files",
    "surfaceBreakdown",
    "excludedGenerated",
    "sessions",
];

/// Why the aggregator can refuse to produce data.
///
/// Exactly one arm, modelling `states[0]!.surface` (`:629`). Under bun that is a
/// real `TypeError: undefined is not an object (evaluating 'states[0].surface')`
/// thrown inside the `Promise.all` mapper, so it rejects the whole call —
/// measured for `states: [], staged: ['a.txt']` and for
/// `['package-lock.json', 'a.txt']`, and notably NOT raised for
/// `['package-lock.json']` alone, because the generated check at `:620` returns
/// before line 629. There is no `catch` in `calculateCommitAttribution`, so it
/// reaches its caller, where `getPRAttributionData` swallows it into `null`
/// (`attribution.ts:207-210`) and the PR text falls back to the default.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum AttributionError {
    /// `states` is empty while at least one staged file is not generated.
    NoAttributionStates,
}

/// JS `Math.round` is already ported as [`crate::auto_dream::math_round`] (half
/// toward +infinity, pinned at `auto_dream.rs:1696-1705`), and every percentage
/// in the aggregator goes through it — so 12.5 becomes 13, which the live legacy
/// confirmed (`claudeChars: 1` against `humanChars: 7` → `claudePercent: 13`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn js_round_percent(value: f64) -> u32 {
    let rounded = crate::auto_dream::math_round(value);
    // Inputs are clamped non-negative and the caller guards the zero total, so
    // the fraction is in [0,1] and the product in [0,100]. Saturating rather than
    // `as`-casting keeps a pathological value from wrapping.
    if rounded <= 0 {
        0
    } else if rounded >= i64::from(u32::MAX) {
        u32::MAX
    } else {
        rounded as u32
    }
}

/// `calculateCommitAttribution(states, stagedFiles)`
/// (`src/utils/commitAttribution.ts:548-743`) — the pure half, with the four
/// per-file reads injected through [`FactReader`].
///
/// `session_id` replaces `getSessionId()` (`:553`). Everything else is the
/// function's own merging and arithmetic. Rules reproduced verbatim, each with
/// the line that makes it true:
/// - earliest baseline wins; a later state cannot overwrite it (`:586-590`);
/// - contributions SUM across states while `contentHash`/`mtime` come from the
///   LAST state carrying the path (`:605-609` spreads `fileState` and overrides
///   only `claudeContribution`);
/// - a file's key is the STAGED string, used raw — there is no `normalizeFilePath`
///   call anywhere in this function, so `sub\inner.txt` and `./a.txt` never match
///   the forward-slash keys git reports (both measured: contribution ignored);
/// - a TRACKED file gets `humanChars = 0` unconditionally, even when it also has
///   a baseline and a real diff (`:656-659`);
/// - an untracked DELETE floors at 100 chars (`:647`); an untracked MODIFY floors
///   at the file's size (`:663`). The two floors differ;
/// - a `stat()` failure DROPS the file from the output (`:668-671`), which is how
///   a staged path that escapes the repo disappears;
/// - per-file, summary and per-surface percentages are each `Math.round` of that
///   pair, all against the same zero-guard (`:679`, `:717`, `:726`);
/// - a duplicate staged path is counted TWICE in the totals and the surface
///   breakdown while occupying one `files` key (`:701` assigns by key,
///   `:708-712` sums per result) — measured: two entries of 10 gave
///   `claudeChars: 20` with a single 10-char file entry;
/// - `surfaceCounts` accumulates `claudeChars` only, never human chars
///   (`:711-712`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn aggregate_commit_attribution(
    states: &[AttributionState],
    staged_files: &[String],
    session_id: &str,
    facts: &FactReader<'_>,
) -> Result<AttributionData, AttributionError> {
    // :564-568 — earliest-baseline-wins means this cannot be a plain extend.
    let mut merged_file_states: BTreeMap<String, FileAttributionState> = BTreeMap::new();
    let mut merged_baselines: BTreeMap<String, Baseline> = BTreeMap::new();
    // :557 — a `Set<string>`: ordered and deduplicated.
    let mut surfaces: Vec<String> = Vec::new();

    // :570-614
    for state in states {
        if !surfaces.iter().any(|seen| seen == &state.surface) {
            surfaces.push(state.surface.clone());
        }
        // :586-590
        for (path, baseline) in &state.session_baselines {
            merged_baselines
                .entry(path.clone())
                .or_insert_with(|| baseline.clone());
        }
        // :602-613
        for (path, file_state) in &state.file_states {
            match merged_file_states.get_mut(path) {
                Some(existing) => {
                    let summed = existing.claude_contribution + file_state.claude_contribution;
                    // `...fileState` first: the LATER state's hash and mtime win.
                    existing.content_hash = file_state.content_hash.clone();
                    existing.mtime = file_state.mtime;
                    existing.claude_contribution = summed;
                }
                None => {
                    merged_file_states.insert(path.clone(), file_state.clone());
                }
            }
        }
    }

    // The Map-or-plain-object tolerance at `:575-601` is a no-op in Rust: both
    // spellings arrive already typed, and
    // [`restore_attribution_state_from_snapshots`] is what produces the
    // deserialized shape legacy was defending against.

    struct FileResult {
        file: String,
        claude_chars: i64,
        human_chars: i64,
        percent: u32,
        surface: String,
    }
    // :617-690 — legacy fans these out with `Promise.all`; sequentially here,
    // which differs in wall-clock overlap only, never in a value.
    let mut results: Vec<FileResult> = Vec::new();
    // :556
    let mut excluded_generated: Vec<String> = Vec::new();

    for file in staged_files {
        // :620-622 — before the surface read, and before any git spawn.
        if (facts.is_generated)(file) {
            excluded_generated.push(file.clone());
            continue;
        }
        // :629 — the only throw in the function. Hoisted ahead of the
        // `isFileDeleted` spawn legacy would still have started (`:635`); the
        // difference is unobservable to a caller, since neither path yields data.
        let Some(first) = states.first() else {
            return Err(AttributionError::NoAttributionStates);
        };
        let file_surface = first.surface.clone();

        // :625-626 — raw staged string as the key, no normalization.
        let file_state = merged_file_states.get(file).cloned();
        let has_baseline = merged_baselines.contains_key(file);

        // :631-632 — legacy initialises both to 0 and only ever assigns
        // `humanChars` in the baseline arm, so the declaration mirrors it.
        let mut claude_chars = 0i64;
        let human_chars;

        // :635
        if (facts.is_deleted)(file) {
            // :637-648 — `stat()` is never reached here.
            match file_state {
                Some(state) => {
                    claude_chars = state.claude_contribution;
                    human_chars = 0;
                }
                None => {
                    let diff_size = (facts.diff_size)(file);
                    human_chars = if diff_size > 0 { diff_size } else { 100 };
                }
            }
        } else {
            // :650-671
            match (facts.file_size)(file) {
                // :668-671 — `return null`: the file is skipped entirely.
                None => continue,
                Some(size) => {
                    if let Some(state) = file_state {
                        // :656-659 — tracked: Claude owns all of it.
                        claude_chars = state.claude_contribution;
                        human_chars = 0;
                    } else if has_baseline {
                        // :660-663 — modified but untracked: human.
                        let diff_size = (facts.diff_size)(file);
                        human_chars = if diff_size > 0 { diff_size } else { size };
                    } else {
                        // :664-667 — new file, not created by Claude.
                        claude_chars = 0;
                        human_chars = size;
                    }
                }
            }
        }

        // :675-679
        let claude_chars = claude_chars.max(0);
        let human_chars = human_chars.max(0);
        let total = claude_chars + human_chars;
        let percent = if total > 0 {
            js_round_percent((claude_chars as f64 / total as f64) * 100.0)
        } else {
            0
        };

        results.push(FileResult {
            file: file.clone(),
            claude_chars,
            human_chars,
            percent,
            surface: file_surface,
        });
    }

    // :693-713
    let mut files: BTreeMap<String, FileAttribution> = BTreeMap::new();
    let mut total_claude_chars: i64 = 0;
    let mut total_human_chars: i64 = 0;
    let mut surface_counts: BTreeMap<String, i64> = BTreeMap::new();

    for result in results {
        total_claude_chars += result.claude_chars;
        total_human_chars += result.human_chars;
        *surface_counts.entry(result.surface.clone()).or_insert(0i64) += result.claude_chars;
        files.insert(
            result.file.clone(),
            FileAttribution {
                claude_chars: result.claude_chars,
                human_chars: result.human_chars,
                percent: result.percent,
                surface: result.surface,
            },
        );
    }

    // :715-717
    let total_chars = total_claude_chars + total_human_chars;
    let claude_percent = if total_chars > 0 {
        js_round_percent((total_claude_chars as f64 / total_chars as f64) * 100.0)
    } else {
        0
    };

    // :720-728 — note the denominator is TOTAL content, not the surface's own.
    let mut surface_breakdown: BTreeMap<String, SurfaceCount> = BTreeMap::new();
    for (surface, chars) in surface_counts {
        let percent = if total_chars > 0 {
            js_round_percent((chars as f64 / total_chars as f64) * 100.0)
        } else {
            0
        };
        surface_breakdown.insert(
            surface,
            SurfaceCount {
                claude_chars: chars,
                percent,
            },
        );
    }

    // :730-742
    Ok(AttributionData {
        version: 1,
        summary: AttributionSummary {
            claude_percent,
            claude_chars: total_claude_chars,
            human_chars: total_human_chars,
            surfaces,
        },
        files,
        surface_breakdown,
        excluded_generated,
        sessions: vec![session_id.to_owned()],
    })
}

/// `calculateCommitAttribution` with the [`FactReader`] wired to the real
/// filesystem and git, which is what legacy's body does inline.
///
/// `cwd` replaces `getAttributionRepoRoot()` (`:552`;
/// [`get_attribution_repo_root`] is the port of that expression), `sep` is
/// `path.sep`, `session_id` replaces `getSessionId()` (`:553`).
///
/// `file_size` stats `join(cwd, file)` through [`expand_file_path`], which
/// normalizes — so a `../` escape leaves the repo, the stat fails, and the entry
/// disappears exactly as the live function made it (`.lane/probe/cattr3.mjs`
/// `sanity-escape-path`). A DIRECTORY stats successfully with size 0 on this box,
/// which is why a staged directory yields an all-zero entry rather than being
/// dropped (measured: `sanity-staged-dir-sub`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn calculate_commit_attribution(
    states: &[AttributionState],
    staged_files: &[String],
    cwd: &str,
    sep: char,
    session_id: &str,
) -> Result<AttributionData, AttributionError> {
    let facts = FactReader {
        is_generated: std::rc::Rc::new(move |file: &str| is_generated_file(file, sep)),
        is_deleted: std::rc::Rc::new(move |file: &str| is_file_deleted(cwd, file)),
        file_size: std::rc::Rc::new(move |file: &str| {
            let abs = expand_file_path(file, cwd, sep);
            std::fs::metadata(&abs).ok().map(|m| m.len() as i64)
        }),
        diff_size: std::rc::Rc::new(move |file: &str| get_git_diff_size(cwd, file)),
    };
    aggregate_commit_attribution(states, staged_files, session_id, &facts)
}

/// `isGeneratedFile()` (`src/utils/generatedFiles.ts:85-126`) — the
/// Linguist-style exclusion list the aggregator consults at `:620`. Its only
/// consumer anywhere in legacy `src/` is that one call (`grep
/// generatedFiles.js` → `commitAttribution.ts:13`), so it lives with its caller.
///
/// The case-sensitivity SPLIT inside one function is the trap here, and it is
/// measured, not inferred (`.lane/probe/cattr5.mjs`, `.lane/probe/cattr.mjs`):
/// - filename, extension and pattern checks are CASE-INSENSITIVE
///   (`X.MIN.AE`, `x.PB.GO`, `PKG.D.TS` → true) because `fileName`/`ext` are
///   `.toLowerCase()`ed at `:89-90` and every pattern carries `/i`;
/// - DIRECTORY checks are CASE-SENSITIVE (`VENDOR/x.js`, `a/BUILD/b.js`,
///   `a/Target/Release/x` → FALSE): the `includes` at `:113` compares the raw
///   path against literal lowercase patterns and nothing folds this one;
/// - the patterns test the BASENAME only (`pattern.test(fileName)` at `:120`),
///   so `a/auto.js` is false while `x.auto.js` is true;
/// - `[a-z]+` under `/i` is still ASCII-only: `a.min.ä` is FALSE, `x.min.AA` TRUE.
///   `char::is_alphabetic()` would flip the first.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_generated_file(file_path: &str, sep: char) -> bool {
    // :87-88 — `posix.sep + filePath.split(sep).join(posix.sep).replace(/^\/+/, '')`.
    // On win32 `sep` is one backslash, so forward slashes already pass through
    // unchanged; on posix the split/join is the identity.
    let slashed = if sep == SEP_WIN {
        file_path.replace('\\', "/")
    } else {
        file_path.to_owned()
    };
    let normalized_path = format!("/{}", slashed.trim_start_matches('/'));

    let base = js_basename(file_path, sep);
    let file_name = base.to_lowercase();
    let ext = js_extname(file_path, sep).to_lowercase();

    // :93-95
    if EXCLUDED_FILENAMES.contains(&file_name.as_str()) {
        return true;
    }
    // :98-100
    if EXCLUDED_EXTENSIONS.contains(&ext.as_str()) {
        return true;
    }
    // :103-108 — compound extension, only with >2 dot-separated parts of the
    // lowercased basename. Empty parts count, so `.min.js` has three.
    let parts: Vec<&str> = file_name.split('.').collect();
    if parts.len() > 2 {
        let compound = format!(".{}", parts[parts.len() - 2..].join("."));
        if EXCLUDED_EXTENSIONS.contains(&compound.as_str()) {
            return true;
        }
    }
    // :112-116 — case-sensitive substring test against the normalized path.
    if EXCLUDED_DIRECTORIES
        .iter()
        .any(|dir| normalized_path.contains(dir))
    {
        return true;
    }
    // :119-123 — the `/i` basename patterns.
    matches_generated_filename_pattern(&file_name)
}

/// `EXCLUDED_FILENAMES` (`src/utils/generatedFiles.ts:9-22`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const EXCLUDED_FILENAMES: [&str; 12] = [
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lockb",
    "bun.lock",
    "composer.lock",
    "gemfile.lock",
    "cargo.lock",
    "poetry.lock",
    "pipfile.lock",
    "shrinkwrap.json",
    "npm-shrinkwrap.json",
];

/// `EXCLUDED_EXTENSIONS` (`src/utils/generatedFiles.ts:25-35`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const EXCLUDED_EXTENSIONS: [&str; 9] = [
    ".lock",
    ".min.js",
    ".min.css",
    ".min.html",
    ".bundle.js",
    ".bundle.css",
    ".generated.ts",
    ".generated.js",
    ".d.ts",
];

/// `EXCLUDED_DIRECTORIES` (`src/utils/generatedFiles.ts:38-60`). Substring
/// matches on the slash-normalized, leading-slash-prefixed path, so each
/// entry's own delimiters are load-bearing: `/target/release/` cannot match a
/// path that merely starts with `target/`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const EXCLUDED_DIRECTORIES: [&str; 20] = [
    "/dist/",
    "/build/",
    "/out/",
    "/output/",
    "/node_modules/",
    "/vendor/",
    "/vendored/",
    "/third_party/",
    "/third-party/",
    "/external/",
    "/.next/",
    "/.nuxt/",
    "/.svelte-kit/",
    "/coverage/",
    "/__pycache__/",
    "/.tox/",
    "/venv/",
    "/.venv/",
    "/target/release/",
    "/target/debug/",
];

/// The eleven `EXCLUDED_FILENAME_PATTERNS` (`src/utils/generatedFiles.ts:63-76`)
/// of the shape `^.*<literal>[a-z]+$`, as their literal middles.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const EXCLUDED_PATTERN_MIDDLES: [&str; 11] = [
    ".min.",
    "-min.",
    ".bundle.",
    ".generated.",
    ".gen.",
    ".auto.",
    "_generated.",
    "_gen.",
    ".grpc.",
    ".swagger.",
    ".openapi.",
];

/// The three patterns whose tail is not `[a-z]+$`:
/// `^.*\.pb\.(go|js|ts|rb)$`, `^.*_pb2?\.py$`, `^.*\.pb\.h$` (`:72-74`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn matches_generated_filename_pattern(file_name: &str) -> bool {
    // `^.*M[a-z]+$`: the literal must appear, with at least one ASCII letter
    // after it, running to the end. Testing the LAST occurrence is equivalent to
    // the regex backtracking, because an earlier occurrence's tail would have to
    // span this one and the literals all contain `.` or `_`, never `[a-z]`.
    for middle in EXCLUDED_PATTERN_MIDDLES {
        if let Some(at) = file_name.rfind(middle) {
            let tail = &file_name[at + middle.len()..];
            if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_alphabetic()) {
                return true;
            }
        }
    }
    // `^.*\.pb\.(go|js|ts|rb)$` and `^.*\.pb\.h$`. `^.*` accepts an empty
    // prefix, so `.pb.go` on its own matches too — no "longer than" guard.
    if [".pb.go", ".pb.js", ".pb.ts", ".pb.rb", ".pb.h"]
        .iter()
        .any(|suffix| file_name.ends_with(suffix))
    {
        return true;
    }
    // `^.*_pb2?\.py$`: `_pb`, then an optional single `2`, then `.py`.
    match file_name.strip_suffix(".py") {
        Some(head) => head.ends_with("_pb") || head.ends_with("_pb2"),
        None => false,
    }
}

/// Node's `path.basename` for the separators this platform treats as such: on
/// win32 both `/` and `\` split, on posix only `/`. A trailing separator yields
/// the last real segment (`'a/b/'` -> `'b'`), as Node does.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn js_basename(file_path: &str, sep: char) -> &str {
    let is_sep = |c: char| c == sep || (sep == SEP_WIN && (c == '/' || c == '\\'));
    let trimmed = file_path.trim_end_matches(is_sep);
    match trimmed.rfind(is_sep) {
        Some(at) => &trimmed[at + 1..],
        None => trimmed,
    }
}

/// Node's `path.extname`: the span from the LAST `.` of the basename, unless
/// that dot leads it (`'.gitignore'` -> `''`). A trailing dot is itself the
/// extension (`'index.'` -> `'.'`), which Node reports as `''` for the degenerate
/// input `'..'`. Unobservable from here: neither `'.'` nor `''` is ever in
/// `EXCLUDED_EXTENSIONS`, and both fall through to the same `false`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn js_extname(file_path: &str, sep: char) -> &str {
    let base = js_basename(file_path, sep);
    match base.rfind('.') {
        Some(at) if at > 0 => &base[at..],
        _ => "",
    }
}

#[cfg(test)]
mod aggregate_tests {
    use super::*;
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    /// A state shaped exactly like `createEmptyAttributionState()` (`:306`) with
    /// the pieces the aggregator reads filled in.
    fn state(
        surface: &str,
        files: &[(&str, i64, &str, i64)],
        baselines: &[(&str, &str)],
    ) -> AttributionState {
        let mut out = AttributionState::create_empty(surface);
        for (path, contribution, hash, mtime) in files {
            out.file_states.insert(
                (*path).to_owned(),
                FileAttributionState {
                    content_hash: (*hash).to_owned(),
                    claude_contribution: *contribution,
                    mtime: *mtime,
                },
            );
        }
        for (path, hash) in baselines {
            out.session_baselines.insert(
                (*path).to_owned(),
                Baseline {
                    content_hash: (*hash).to_owned(),
                    mtime: 1,
                },
            );
        }
        out
    }

    fn staged(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|p| (*p).to_owned()).collect()
    }

    /// Everything absent, nothing generated, no diff: a caller that supplies
    /// `sizes` for the paths it cares about.
    struct Facts {
        generated: Vec<String>,
        deleted: Vec<String>,
        sizes: Vec<(String, Option<i64>)>,
        diffs: Vec<(String, i64)>,
        stat_calls: Rc<RefCell<Vec<String>>>,
        diff_calls: Rc<RefCell<Vec<String>>>,
    }
    impl Default for Facts {
        fn default() -> Self {
            Self {
                generated: Vec::new(),
                deleted: Vec::new(),
                sizes: Vec::new(),
                diffs: Vec::new(),
                stat_calls: Rc::new(RefCell::new(Vec::new())),
                diff_calls: Rc::new(RefCell::new(Vec::new())),
            }
        }
    }
    impl Facts {
        fn reader(&self) -> FactReader<'_> {
            let generated = &self.generated;
            let deleted = &self.deleted;
            let sizes = &self.sizes;
            let diffs = &self.diffs;
            let stat_calls = Rc::clone(&self.stat_calls);
            let diff_calls = Rc::clone(&self.diff_calls);
            FactReader {
                is_generated: Rc::new(move |file: &str| {
                    // The real predicate PLUS anything the test names explicitly.
                    // Consulting `is_generated_file` here rather than a bare list
                    // is what caught a fixture that had forgotten to declare
                    // `package-lock.json` generated: legacy would not have
                    // consulted `states[0]` for it at all.
                    generated.iter().any(|g| g == file) || is_generated_file(file, SEP_WIN)
                }),
                is_deleted: Rc::new(move |file: &str| deleted.iter().any(|d| d == file)),
                file_size: Rc::new(move |file: &str| {
                    stat_calls.borrow_mut().push(file.to_owned());
                    sizes
                        .iter()
                        .find(|(p, _)| p == file)
                        .and_then(|(_, size)| *size)
                }),
                diff_size: Rc::new(move |file: &str| {
                    diff_calls.borrow_mut().push(file.to_owned());
                    diffs
                        .iter()
                        .find(|(p, _)| p == file)
                        .map(|(_, d)| *d)
                        .unwrap_or(0)
                }),
            }
        }
    }

    fn with_size(mut self_: Facts, path: &str, size: Option<i64>) -> Facts {
        self_.sizes.push((path.to_owned(), size));
        self_
    }

    fn with_generated(mut self_: Facts, path: &str) -> Facts {
        self_.generated.push(path.to_owned());
        self_
    }

    #[test]
    fn rust_matches_the_captured_corpus_over_every_row() {
        // The other half of the chain `tests/commit_attribution_fixture.rs`
        // documents: that fixture proves LIVE legacy still agrees with this
        // corpus; this test proves the Rust port agrees with the same corpus,
        // row for row, through the REAL wired entry point
        // ([`calculate_commit_attribution`]) rather than the injected seams. Every
        // other test here injects `FactReader` closures, so none of them executes
        // `is_generated_file` inside the aggregator or touches a real git index —
        // which is exactly what the deletion arm (`:647`) and the baseline arm
        // (`:662`) read.
        //
        // The fixture tree is rebuilt from the corpus's own `fixture-spec` row, so
        // the inputs cannot drift from the ones legacy was asked about.
        let corpus = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("golden")
            .join("commit_attribution_oracle.jsonl");
        let text = std::fs::read_to_string(&corpus)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", corpus.display()));
        let rows: Vec<serde_json::Value> = text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("corpus line is JSON"))
            .collect();
        let spec = rows
            .iter()
            .find(|r| r.get("kind").and_then(|k| k.as_str()) == Some("fixture-spec"))
            .expect("corpus has a fixture-spec row");
        let data_rows: Vec<&serde_json::Value> =
            rows.iter().filter(|r| r.get("kind").is_none()).collect();
        assert!(
            data_rows.len() >= 30,
            "only {} data rows in the corpus",
            data_rows.len()
        );

        let dir = tempfile::tempdir().unwrap();
        let root = build_corpus_fixture(spec, dir.path());

        let mut compared = 0usize;
        for row in &data_rows {
            let label = row.get("label").and_then(|l| l.as_str()).unwrap_or("?");
            let states: Vec<AttributionState> = row
                .get("states")
                .and_then(|s| s.as_array())
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|state| {
                    let expanded = expand_root(state, &root);
                    serde_json::from_value::<AttributionState>(expanded)
                        .unwrap_or_else(|e| panic!("row {label}: state deserializes: {e}"))
                })
                .collect();
            let staged: Vec<String> = row
                .get("staged")
                .and_then(|s| s.as_array())
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|p| p.as_str().unwrap().replace("{ROOT}", &root))
                .collect();

            match row.get("expected") {
                None => {
                    // A row legacy rejected at capture time (`states[0]!.surface`,
                    // `:629`) must be rejected here too.
                    let outcome =
                        calculate_commit_attribution(&states, &staged, &root, platform_sep(), "s");
                    assert_eq!(
                        outcome.err(),
                        Some(AttributionError::NoAttributionStates),
                        "row {label} threw in legacy; Rust must refuse too"
                    );
                    compared += 1;
                }
                Some(expected) => {
                    let data = calculate_commit_attribution(
                        &states,
                        &staged,
                        &root,
                        platform_sep(),
                        "sess",
                    )
                    .unwrap_or_else(|e| panic!("row {label} unexpectedly errored: {e:?}"));
                    let mut got = serde_json::to_value(&data).expect("serializable");
                    // `sessions` carries `getSessionId()`, a random UUID per
                    // process; the captured value cannot be reproduced, so
                    // substitute the expected one and compare the rest. Replacing
                    // (not deleting) keeps a wrong SHAPE — empty, or two entries —
                    // detectable, which an omission would not.
                    if let Some(object) = got.as_object_mut() {
                        if let Some(want) = expected.get("sessions") {
                            object.insert("sessions".to_owned(), want.clone());
                        }
                    }
                    assert_eq!(got, *expected, "row {label} disagrees with the corpus");
                    compared += 1;
                }
            }
        }
        assert_eq!(
            compared,
            data_rows.len(),
            "only {compared} of {} rows were compared",
            data_rows.len()
        );
    }

    /// Rebuild the tree the corpus was captured against, from its own spec row.
    ///
    /// The spec stores EXACT CONTENT rather than byte counts, and this mirrors
    /// `tests/commit_attribution_legacy_driver.mjs` literally — same files, same
    /// commit/stage order. Content rather than size is required because the
    /// corpus's numbers depend on TWO properties of a file: `stat().size`
    /// (`:654`, the untracked/new-file `humanChars`) and the LINE count
    /// `git diff --cached --stat` reports (`:780`, the `(ins + del) * 40`).
    /// `clean.txt` separates them: it gains one trailing newline when staged, so
    /// +10 bytes of size but two changed lines. A size-only spec could not
    /// reproduce the second, and the baseline arm (`:662`) reads exactly that.
    fn build_corpus_fixture(spec: &serde_json::Value, dir: &Path) -> String {
        let write = |rel: &str, content: &str| {
            let path = dir.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&path, content).unwrap();
        };
        let contents = |field: &str| -> Vec<(String, String)> {
            spec.get(field)
                .and_then(|f| f.as_object())
                .map(|object| {
                    object
                        .iter()
                        .map(|(k, v)| {
                            (
                                k.clone(),
                                v.as_str()
                                    .unwrap_or_else(|| {
                                        panic!("fixture-spec {field}.{k} must be content")
                                    })
                                    .to_owned(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        for (rel, content) in contents("files") {
            write(&rel, &content);
        }
        let git = |args: &[&str]| {
            let status = std::process::Command::new(corpus_git_program())
                .arg("-C")
                .arg(dir)
                .args([
                    "-c",
                    "user.email=fixture@example.invalid",
                    "-c",
                    "user.name=fixture",
                ])
                .args(args)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap_or_else(|e| {
                    panic!(
                        "cannot spawn git for {args:?}: {e}. The deletion and \
                            baseline arms of the aggregator read a REAL git index, \
                            so the rows that exercise them cannot be replayed \
                            without git on PATH (see PREFLIGHT §1: this box keeps \
                            git at E:/tools/mingit/cmd)."
                    )
                });
            assert!(status.success(), "git {args:?} exited {status}");
        };
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        git(&["commit", "-qm", "fixture base"]);
        if let Some(stage) = spec.get("stage").and_then(|s| s.as_array()) {
            for transition in stage {
                if let Some(rel) = transition.get("delete").and_then(|d| d.as_str()) {
                    let path = dir.join(rel);
                    if path.exists() {
                        std::fs::remove_file(&path).unwrap();
                    }
                } else if let (Some(rel), Some(content)) = (
                    transition.get("path").and_then(|p| p.as_str()),
                    transition.get("content").and_then(|c| c.as_str()),
                ) {
                    write(rel, content);
                }
            }
        }
        git(&["add", "-A"]);
        // Written after the `git add`, so untracked-but-present (`:665-667`).
        for (rel, content) in contents("untrackedOnDisk") {
            write(&rel, &content);
        }
        dir.to_string_lossy().into_owned()
    }

    fn corpus_git_program() -> std::ffi::OsString {
        for candidate in [
            r"E:\tools\mingit\cmd\git.exe",
            "/e/tools/mingit/cmd/git",
            "/e/tools/mingit/cmd/git.exe",
        ] {
            if Path::new(candidate).is_file() {
                return candidate.into();
            }
        }
        "git".into()
    }

    /// Replace the corpus's `{ROOT}` marker with the freshly-built repo path, in
    /// both keys and values, at any depth.
    fn expand_root(value: &serde_json::Value, root: &str) -> serde_json::Value {
        match value {
            serde_json::Value::String(text) => {
                serde_json::Value::String(text.replace("{ROOT}", root))
            }
            serde_json::Value::Array(items) => {
                serde_json::Value::Array(items.iter().map(|i| expand_root(i, root)).collect())
            }
            serde_json::Value::Object(object) => {
                let mut out = serde_json::Map::new();
                for (key, val) in object {
                    out.insert(key.replace("{ROOT}", root), expand_root(val, root));
                }
                serde_json::Value::Object(out)
            }
            other => other.clone(),
        }
    }

    #[test]
    fn corpus_fixture_is_rebuilt_identically_by_both_harnesses() {
        // The replay above and the bun driver must construct the SAME tree, or the
        // two "halves" of the differential are comparing Rust and legacy against
        // different inputs and the agreement means nothing. Sizes only: those are
        // the properties the aggregator can observe.
        let corpus = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("golden")
            .join("commit_attribution_oracle.jsonl");
        let text = std::fs::read_to_string(&corpus).unwrap();
        let spec: serde_json::Value = text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .find(|r: &serde_json::Value| {
                r.get("kind").and_then(|k| k.as_str()) == Some("fixture-spec")
            })
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let built = build_corpus_fixture(&spec, dir.path());
        let size_of = |rel: &str| {
            std::fs::metadata(Path::new(&built).join(rel))
                .map(|m| m.len())
                .ok()
        };
        // The staged file reports its POST-transition size on disk...
        assert_eq!(size_of("modified.txt"), Some(30));
        // ...the deleted one is gone...
        assert_eq!(size_of("deleted.txt"), None);
        // ...a file staged before the transition keeps its original size...
        assert_eq!(size_of("clean.txt"), Some(11));
        // ...and the untracked file exists but is not in the index.
        assert_eq!(size_of("untracked-new.txt"), Some(4));
        let status = std::process::Command::new(corpus_git_program())
            .arg("-C")
            .arg(&built)
            .args(["diff", "--cached", "--name-only"])
            .output()
            .expect("git is available");
        let staged_text = String::from_utf8_lossy(&status.stdout);
        let staged: Vec<&str> = staged_text.lines().filter(|l| !l.is_empty()).collect();
        // `untracked-new.txt` must NOT be staged, or the `:665-667` arm the corpus
        // row depends on would instead read as a staged modification.
        assert!(!staged.contains(&"untracked-new.txt"), "staged: {staged:?}");
        assert!(staged.contains(&"modified.txt"), "staged: {staged:?}");
    }

    #[test]
    fn attribution_state_round_trips_through_the_corpus_spelling() {
        // `AttributionState` gained `Deserialize` solely so the corpus above can
        // be fed in without a hand-written parser. That is only safe if the
        // struct really matches the JSON legacy writes (`stateToSnapshotMessage`
        // at `:882-893` uses the same camelCase).
        let row = r#"{"fileStates":{"a.txt":{"contentHash":"h","claudeContribution":7,"mtime":1}},
            "sessionBaselines":{},"surface":"cli","startingHeadSha":null,"promptCount":0,
            "promptCountAtLastCommit":0,"permissionPromptCount":0,
            "permissionPromptCountAtLastCommit":0,"escapeCount":0,"escapeCountAtLastCommit":0}"#;
        let state: AttributionState = serde_json::from_str(row).expect("corpus shape parses");
        assert_eq!(state.surface, "cli");
        assert_eq!(state.starting_head_sha, None);
        assert_eq!(state.file_states["a.txt"].claude_contribution, 7);
        // And back out again, byte-identical in content.
        let out = serde_json::to_value(&state).unwrap();
        assert_eq!(out["fileStates"]["a.txt"]["claudeContribution"], 7);
        assert!(out["fileStates"]["a.txt"]["contentHash"].is_string());
        assert_eq!(out["surface"], "cli");
        assert!(out["startingHeadSha"].is_null());
    }

    #[test]
    fn empty_state_list_throws_unless_every_staged_file_is_generated() {
        // `states[0]!.surface` (`:629`). Measured under bun: `[]` + `['a.txt']`
        // and `[]` + `['package-lock.json','a.txt']` both reject with
        // `undefined is not an object (evaluating 'states[0].surface')`, while
        // `[]` + `['package-lock.json']` returns normally with the file excluded.
        let facts = with_generated(Facts::default(), "package-lock.json");
        assert_eq!(
            aggregate_commit_attribution(&[], &staged(&["a.txt"]), "s1", &facts.reader()),
            Err(AttributionError::NoAttributionStates)
        );
        let ok = aggregate_commit_attribution(
            &[],
            &staged(&["package-lock.json"]),
            "s1",
            &facts.reader(),
        )
        .expect("all-generated must not touch states[0]");
        assert_eq!(ok.excluded_generated, vec!["package-lock.json".to_owned()]);
        assert_eq!(ok.summary, AttributionSummary::default());
        assert!(ok.files.is_empty());
        // The generated check precedes the throw, so no stat/spawn either.
        assert_eq!(ok.summary.surfaces, Vec::<String>::new());
    }

    #[test]
    fn tracked_file_is_all_claude_and_never_consults_the_diff_or_stat() {
        // `:656-659`. A tracked file with a baseline and a real diff STILL gets
        // `humanChars = 0`, and neither `getGitDiffSize` nor `stat` runs.
        let facts = with_size(
            Facts {
                diffs: vec![("a.txt".to_owned(), 999)],
                ..Facts::default()
            },
            "a.txt",
            Some(10),
        );
        let states = vec![state("cli", &[("a.txt", 1000, "h", 1)], &[("a.txt", "b")])];
        let data = aggregate_commit_attribution(&states, &staged(&["a.txt"]), "s", &facts.reader())
            .unwrap();
        assert_eq!(
            data.files["a.txt"],
            FileAttribution {
                claude_chars: 1000,
                human_chars: 0,
                percent: 100,
                surface: "cli".to_owned()
            }
        );
        assert_eq!(data.summary.claude_percent, 100);
        assert!(!facts.diff_calls.borrow().iter().any(|p| p == "a.txt"));
    }

    #[test]
    fn deleted_file_skips_stat_entirely() {
        // `:635-648` precedes `:654`. The stat seam must not be touched even
        // though the file does not exist on disk — which is the point.
        let facts = Facts {
            deleted: vec!["gone.txt".to_owned()],
            ..Facts::default()
        };
        let states = vec![state("cli", &[], &[])];
        let data =
            aggregate_commit_attribution(&states, &staged(&["gone.txt"]), "s", &facts.reader())
                .unwrap();
        assert!(facts.stat_calls.borrow().is_empty());
        // Untracked deletion floors at 100 (`:647`), not at the file's size.
        assert_eq!(data.files["gone.txt"].human_chars, 100);
        assert_eq!(data.files["gone.txt"].claude_chars, 0);
    }

    #[test]
    fn tracked_and_untracked_deletions_attribute_differently() {
        let tracked = Facts {
            deleted: vec!["gone.txt".to_owned()],
            ..Facts::default()
        };
        let s = vec![state("cli", &[("gone.txt", 37, "", 1)], &[])];
        let data = aggregate_commit_attribution(&s, &staged(&["gone.txt"]), "x", &tracked.reader())
            .unwrap();
        // Measured against live legacy: claudeChars 37, humanChars 0, 100%.
        assert_eq!(data.files["gone.txt"].claude_chars, 37);
        assert_eq!(data.files["gone.txt"].human_chars, 0);
        assert_eq!(data.summary.claude_percent, 100);

        let untracked = Facts {
            deleted: vec!["gone.txt".to_owned()],
            diffs: vec![("gone.txt".to_owned(), 40)],
            ..Facts::default()
        };
        let data = aggregate_commit_attribution(
            &vec![state("cli", &[], &[])],
            &staged(&["gone.txt"]),
            "x",
            &untracked.reader(),
        )
        .unwrap();
        // Measured: a one-line deletion of 37 chars reported humanChars 40,
        // i.e. (1 insertion-equivalent + 1 deletion) * 40 — the diff path wins
        // whenever it is non-zero.
        assert_eq!(data.files["gone.txt"].human_chars, 40);
    }

    #[test]
    fn baseline_present_means_diff_else_size() {
        let with_diff = with_size(
            Facts {
                diffs: vec![("b.txt".to_owned(), 80)],
                ..Facts::default()
            },
            "b.txt",
            Some(300),
        );
        let s = vec![state("cli", &[], &[("b.txt", "B")])];
        let data = aggregate_commit_attribution(&s, &staged(&["b.txt"]), "x", &with_diff.reader())
            .unwrap();
        // Measured against live legacy: a 10->30 growth reported 80, i.e. the
        // diff, not the 300-byte file.
        assert_eq!(data.files["b.txt"].human_chars, 80);

        let no_diff = with_size(Facts::default(), "b.txt", Some(300));
        let data =
            aggregate_commit_attribution(&s, &staged(&["b.txt"]), "x", &no_diff.reader()).unwrap();
        // `diffSize > 0 ? diffSize : stats.size` (`:663`) — floor is the SIZE.
        assert_eq!(data.files["b.txt"].human_chars, 300);

        // No baseline at all and no diff seam registered: new untracked file.
        let fresh = with_size(Facts::default(), "d.txt", Some(4));
        let data = aggregate_commit_attribution(
            &vec![state("cli", &[], &[])],
            &staged(&["d.txt"]),
            "x",
            &fresh.reader(),
        )
        .unwrap();
        assert_eq!(data.files["d.txt"].human_chars, 4);
        assert!(!fresh.diff_calls.borrow().iter().any(|p| p == "d.txt"));
    }

    #[test]
    fn stat_failure_drops_the_file_from_the_output() {
        // `:668-671`. A staged path that escapes the repo (or is simply absent)
        // contributes nothing at all — not even an entry.
        let facts = Facts {
            sizes: vec![("a.txt".to_owned(), None)],
            ..Facts::default()
        };
        let s = vec![state("cli", &[], &[])];
        let data =
            aggregate_commit_attribution(&s, &staged(&["a.txt", "b.txt"]), "x", &facts.reader())
                .unwrap();
        assert!(data.files.is_empty());
        assert_eq!(
            data.summary,
            AttributionSummary {
                claude_percent: 0,
                claude_chars: 0,
                human_chars: 0,
                surfaces: vec!["cli".to_owned()]
            }
        );
    }

    #[test]
    fn surfaces_are_first_seen_order_deduplicated_and_independent_of_files() {
        // `:557`/`:571`/`:736`. A state with no files still appears.
        let s = vec![
            state("b", &[], &[]),
            state("a", &[], &[]),
            state("b", &[], &[]),
        ];
        let facts = with_size(Facts::default(), "a.txt", Some(10));
        let data =
            aggregate_commit_attribution(&s, &staged(&["a.txt"]), "x", &facts.reader()).unwrap();
        // Measured (`two-surfaces-b-then-a`): ["b","a"], insertion order, no sort.
        assert_eq!(data.summary.surfaces, vec!["b".to_owned(), "a".to_owned()]);
    }

    #[test]
    fn every_file_is_labelled_with_the_first_state_surface() {
        // `:629` reads `states[0]!` for EVERY file, ignoring the state that
        // actually tracked it. Measured (`two-surfaces-both-credited`): a file
        // tracked only by the `y` state is still labelled `x`, and only `x`
        // appears in the breakdown.
        let s = vec![
            state("x", &[("a.txt", 30, "h", 1)], &[]),
            state("y", &[("d.txt", 70, "h", 1)], &[]),
        ];
        let facts = with_size(
            with_size(Facts::default(), "a.txt", Some(0)),
            "d.txt",
            Some(0),
        );
        let data =
            aggregate_commit_attribution(&s, &staged(&["a.txt", "d.txt"]), "n", &facts.reader())
                .unwrap();
        assert_eq!(data.files["a.txt"].surface, "x");
        assert_eq!(data.files["d.txt"].surface, "x");
        assert_eq!(data.summary.claude_chars, 100);
        assert_eq!(data.summary.claude_percent, 100);
        assert!(data.surface_breakdown.contains_key("x"));
        assert!(!data.surface_breakdown.contains_key("y"));
        assert_eq!(data.summary.surfaces, vec!["x".to_owned(), "y".to_owned()]);
    }

    #[test]
    fn merging_sums_contributions_but_takes_the_last_hash_and_mtime() {
        // `:605-609`. Measured (`merge-two-states-same-file`): 3 + 4 -> 7.
        let s = vec![
            state("cli", &[("a.txt", 3, "H1", 11)], &[]),
            state("cli", &[("a.txt", 4, "H2", 22)], &[]),
        ];
        let facts = with_size(Facts::default(), "a.txt", Some(50));
        let data =
            aggregate_commit_attribution(&s, &staged(&["a.txt"]), "n", &facts.reader()).unwrap();
        assert_eq!(data.files["a.txt"].claude_chars, 7);
    }

    #[test]
    fn only_the_first_baseline_for_a_path_is_kept() {
        // `:586-590` — `if (!mergedBaselines.has(path))`. The retained VALUE is
        // not observable in the output (only its presence routes `:660`), so the
        // assertion that holds is behavioural: a baseline in ANY state is enough
        // to route a modified file through the diff floor.
        let later_only = vec![
            state("cli", &[], &[]),
            state("cli", &[], &[("b.txt", "LATE")]),
        ];
        let facts = with_size(
            Facts {
                diffs: vec![("b.txt".to_owned(), 80)],
                ..Facts::default()
            },
            "b.txt",
            Some(300),
        );
        let data =
            aggregate_commit_attribution(&later_only, &staged(&["b.txt"]), "n", &facts.reader())
                .unwrap();
        assert_eq!(data.files["b.txt"].human_chars, 80);
        let _ = with_size(Facts::default(), "unused", Some(1));
    }

    #[test]
    fn percentages_round_half_up_like_math_round() {
        // Measured against live legacy: 1 claude char against 7 human chars is
        // 12.5 -> claudePercent 13 (JS `Math.round` is half-toward-+infinity).
        for (claude, human, expected) in [(1, 7, 13u32), (3, 7, 30), (5, 7, 42)] {
            let s = vec![state("cli", &[("a.txt", claude, "h", 1)], &[])];
            // `a.txt` needs a size seam too: legacy `stat`s BEFORE consulting
            // `fileState` (`:654` then `:656`), so a tracked file whose stat
            // throws is dropped by `:670` like any other.
            let facts = with_size(
                with_size(Facts::default(), "a.txt", Some(999)),
                "e.txt",
                Some(human),
            );
            let data = aggregate_commit_attribution(
                &s,
                &staged(&["a.txt", "e.txt"]),
                "n",
                &facts.reader(),
            )
            .unwrap();
            assert_eq!(data.summary.claude_chars, claude);
            assert_eq!(data.summary.human_chars, human);
            assert_eq!(data.summary.claude_percent, expected, "{claude}/{human}");
            assert_eq!(
                data.surface_breakdown["cli"].percent, expected,
                "surface breakdown uses the same total denominator (`:726`)"
            );
        }
    }

    #[test]
    fn duplicate_staged_paths_double_the_totals_but_not_the_files() {
        // Measured (`duplicate-staged-path`): the same path twice gave
        // `claudeChars: 20` in the summary and the breakdown, with a single
        // `files` entry of 10. `:701` assigns by key; `:708-712` sum per result.
        let s = vec![state("cli", &[("a.txt", 10, "h", 1)], &[])];
        let facts = with_size(Facts::default(), "a.txt", Some(7));
        let data =
            aggregate_commit_attribution(&s, &staged(&["a.txt", "a.txt"]), "n", &facts.reader())
                .unwrap();
        assert_eq!(data.files.len(), 1);
        assert_eq!(data.files["a.txt"].claude_chars, 10);
        assert_eq!(data.summary.claude_chars, 20);
        assert_eq!(data.surface_breakdown["cli"].claude_chars, 20);
    }

    #[test]
    fn generated_files_are_excluded_and_keep_their_state_out_of_the_totals() {
        let s = vec![state("cli", &[("package-lock.json", 9999, "h", 1)], &[])];
        let mut facts = Facts::default();
        facts.generated.push("package-lock.json".to_owned());
        let data =
            aggregate_commit_attribution(&s, &staged(&["package-lock.json"]), "n", &facts.reader())
                .unwrap();
        // Measured (`generated-with-filestate-key`): excluded, files and totals
        // empty, and `surfaces` STILL lists cli — the merge loop precedes `:620`.
        assert!(data.files.is_empty());
        assert_eq!(
            data.excluded_generated,
            vec!["package-lock.json".to_owned()]
        );
        assert_eq!(data.summary.claude_chars, 0);
        assert_eq!(data.summary.surfaces, vec!["cli".to_owned()]);
    }

    #[test]
    fn staged_keys_are_raw_so_other_spellings_never_match() {
        // `:625` uses the staged string as the Map key with no normalization.
        // Three measured miss cases: an absolute Windows key, a backslash
        // relative key, and a `./` prefix — all leave the contribution unseen.
        let cases: Vec<(&str, &str)> = vec![
            (r"E:\repo\a.txt", "a.txt"),
            ("sub\\inner.txt", "sub/inner.txt"),
            ("./a.txt", "a.txt"),
        ];
        for (key, staged_path) in cases {
            let s = vec![state("cli", &[(key, 9, "h", 1)], &[])];
            let facts = with_size(Facts::default(), staged_path, Some(10));
            let data =
                aggregate_commit_attribution(&s, &staged(&[staged_path]), "n", &facts.reader())
                    .unwrap();
            let entry = &data.files[staged_path];
            assert_eq!(
                (entry.claude_chars, entry.human_chars, entry.percent),
                (0, 10, 0),
                "key {key:?} must NOT match staged {staged_path:?}"
            );
        }
    }

    #[test]
    fn directory_staged_path_yields_an_all_zero_entry_not_a_drop() {
        // A directory `stat`s successfully with size 0 on this box (measured:
        // `sanity-staged-dir-sub` -> entry present, all zeros, percent 0 — and
        // NOT dropped, because the guard at `:679` supplies the zero).
        let facts = with_size(Facts::default(), "sub", Some(0));
        let s = vec![state("cli", &[], &[])];
        let data =
            aggregate_commit_attribution(&s, &staged(&["sub"]), "n", &facts.reader()).unwrap();
        assert_eq!(
            data.files["sub"],
            FileAttribution {
                claude_chars: 0,
                human_chars: 0,
                percent: 0,
                surface: "cli".to_owned()
            }
        );
        assert!(data.surface_breakdown.contains_key("cli"));
    }

    #[test]
    fn envelope_shape_is_versioned_single_session_and_ordered() {
        let s = vec![state("cli", &[], &[])];
        let facts = with_size(Facts::default(), "a.txt", Some(1));
        let data =
            aggregate_commit_attribution(&s, &staged(&["a.txt"]), "sess-42", &facts.reader())
                .unwrap();
        assert_eq!(data.version, 1);
        // `:741` — always exactly one element, and it is the CURRENT session.
        assert_eq!(data.sessions, vec!["sess-42".to_owned()]);
        let json = serde_json::to_string(&data).unwrap();
        // `serde_json::Value` stores objects in a BTreeMap, so parsing and then
        // reading `.keys()` yields ALPHABETICAL order and can never show
        // emission order — that is why this asserts on the raw text. Same reason
        // `snapshot_field_names_and_types` uses a string index above.
        let positions: Vec<usize> = ATTRIBUTION_DATA_FIELD_ORDER
            .iter()
            .map(|field| {
                let needle = format!("\"{field}\":");
                json.find(&needle).unwrap_or_else(|| {
                    panic!("field {field:?} missing from {json}");
                })
            })
            .collect();
        for pair in positions.windows(2) {
            assert!(
                pair[0] < pair[1],
                "serialized order is {positions:?} in {json}, expected \
                 {:?} (legacy's literal at :730-742)",
                ATTRIBUTION_DATA_FIELD_ORDER
            );
        }
        let file_json = json
            .split_once("\"files\":{")
            .expect("files object present")
            .1;
        for field in ["claudeChars", "humanChars", "percent", "surface"] {
            let needle = format!("\"{field}\":");
            assert!(
                file_json.starts_with(&needle) || file_json.contains(&needle),
                "{field} missing from {file_json}"
            );
        }
        // `percent` before `surface`, `claudeChars` before `humanChars`: the
        // order of the literal at `:701-705`.
        let at = |field: &str| file_json.find(&format!("\"{field}\":")).unwrap();
        assert!(at("claudeChars") < at("humanChars"));
        assert!(at("humanChars") < at("percent"));
        assert!(at("percent") < at("surface"));
    }

    #[test]
    fn zero_total_never_divides() {
        // `total > 0 ? … : 0` at `:679`, `:716-717`, `:726`. A zero-contribution
        // tracked file is the case that would otherwise produce NaN -> 0.
        let s = vec![state("cli", &[("a.txt", 0, "h", 1)], &[])];
        let facts = with_size(Facts::default(), "a.txt", Some(4));
        let data =
            aggregate_commit_attribution(&s, &staged(&["a.txt"]), "n", &facts.reader()).unwrap();
        assert_eq!(data.summary.claude_percent, 0);
        assert_eq!(data.files["a.txt"].percent, 0);
        assert_eq!(data.surface_breakdown["cli"].percent, 0);
    }

    #[test]
    fn negative_contributions_are_clamped_not_propagated() {
        // `Math.max(0, ...)` (`:675-676`). A negative sum is reachable in legacy
        // only through a corrupted snapshot; the clamp keeps it out of the math
        // that feeds the denominator.
        let s = vec![state("cli", &[("a.txt", -50, "h", 1)], &[])];
        let facts = with_size(Facts::default(), "a.txt", Some(10));
        let data =
            aggregate_commit_attribution(&s, &staged(&["a.txt"]), "n", &facts.reader()).unwrap();
        assert_eq!(data.files["a.txt"].claude_chars, 0);
        assert_eq!(data.summary.claude_percent, 0);
    }

    #[test]
    fn generated_file_directory_checks_are_case_sensitive() {
        // Measured: filename/ext/pattern checks fold case, the directory list
        // does NOT. One function, two rules.
        assert!(is_generated_file("vendor/q.js", SEP_WIN));
        assert!(!is_generated_file("VENDOR/x.js", SEP_WIN));
        assert!(is_generated_file("a/build/b.js", SEP_WIN));
        assert!(!is_generated_file("a/BUILD/b.js", SEP_WIN));
        assert!(!is_generated_file("a/Target/Release/x", SEP_WIN));
        assert!(is_generated_file("target/release/codeness", SEP_WIN));
        // `src/outside/target/release/fake.rs` — substring, so the pattern's own
        // delimiters must both appear. Measured: true.
        assert!(is_generated_file(
            "src/outside/target/release/fake.rs",
            SEP_WIN
        ));
        // On win32 both spellings split; a forward-slash list is joined unchanged.
        assert!(is_generated_file(r"a\node_modules\c.js", SEP_WIN));
        assert!(is_generated_file("a/node_modules/c.js", SEP_WIN));
        // posix sep leaves a backslash path as one segment.
        assert!(!is_generated_file(r"a\node_modules\c.js", SEP_POSIX));
    }

    #[test]
    fn generated_file_pattern_checks_run_on_the_basename_only() {
        // `pattern.test(fileName)` at `:120`. Measured: `a/auto.js` is false
        // (basename `auto.js` has no leading dot) while `x.gen.ts` is true.
        assert!(!is_generated_file("a/auto.js", SEP_WIN));
        assert!(is_generated_file("x.auto.js", SEP_WIN));
        assert!(is_generated_file("x.gen.ts", SEP_WIN));
        assert!(is_generated_file("a.generated.ts", SEP_WIN));
        assert!(is_generated_file("x_generated.go", SEP_WIN));
        assert!(!is_generated_file("generated.go", SEP_WIN));
        assert!(is_generated_file("styles.min.css", SEP_WIN));
        assert!(is_generated_file("a/-min.js", SEP_WIN));
        assert!(is_generated_file("api.swagger.json", SEP_WIN));
        assert!(is_generated_file("a.grpc.go", SEP_WIN));
    }

    #[test]
    fn generated_file_letter_class_is_ascii_only() {
        // `[a-z]+` under `/i` still excludes non-ASCII. Measured: `a.min.ä` is
        // FALSE, `x.min.AA` and `a.min.JS` are TRUE. `is_alphabetic()` would
        // accept `ä` and flip the first case.
        assert!(!is_generated_file("a.min.ä", SEP_WIN));
        assert!(is_generated_file("x.min.AA", SEP_WIN));
        assert!(is_generated_file("a.min.JS", SEP_WIN));
        assert!(!is_generated_file("x.min", SEP_WIN));
        assert!(!is_generated_file("a.b.c.d", SEP_WIN));
    }

    #[test]
    fn generated_file_protobuf_shapes_and_compound_extensions() {
        // Measured, including the ones that read like typos:
        assert!(is_generated_file("msg.pb.go", SEP_WIN));
        assert!(is_generated_file("x.PB.GO", SEP_WIN));
        assert!(
            is_generated_file("a/b/pb.h", SEP_WIN) == false,
            "basename is pb.h, not .pb.h"
        );
        assert!(is_generated_file("svc_pb2.py", SEP_WIN));
        assert!(is_generated_file("svc_pb.py", SEP_WIN));
        assert!(
            !is_generated_file("svc_pb3.py", SEP_WIN),
            "`_pb2?` allows zero or ONE 2"
        );
        assert!(is_generated_file("foo.d.ts", SEP_WIN));
        assert!(is_generated_file("PKG.D.TS", SEP_WIN));
        assert!(is_generated_file("Cargo.lock", SEP_WIN));
        // `parts.length > 2` on the lowercased basename, so `a..js` is three.
        assert!(!is_generated_file("a..js", SEP_WIN));
        assert!(is_generated_file("weird..name.min.ts", SEP_WIN));
        // Dotfiles: `extname('.gitignore')` is '' — not an extension.
        assert!(!is_generated_file(".gitignore", SEP_WIN));
        assert!(!is_generated_file("index.", SEP_WIN));
        assert!(!is_generated_file("..", SEP_WIN));
        assert!(!is_generated_file("src/app.ts", SEP_WIN));
        assert!(!is_generated_file("index.html", SEP_WIN));
        // The twelve literal filenames, case-folded.
        assert!(is_generated_file("PACKAGE-LOCK.JSON", SEP_WIN));
        assert!(is_generated_file("bun.lockb", SEP_WIN));
        assert!(is_generated_file("npm-shrinkwrap.json", SEP_WIN));
    }

    #[test]
    fn real_seam_reads_the_filesystem_it_is_given() {
        // The wiring in `calculate_commit_attribution` must actually stat inside
        // `cwd`; a seam that always returned `None` would silently zero every
        // human char and no injected-facts test would notice.
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().replace('\\', "/");
        let root = if cfg!(windows) {
            // `findGitRoot` is not involved here; pass the dir as the root and
            // use the platform separator the same way `platform_sep()` does.
            dir.path().to_string_lossy().into_owned()
        } else {
            cwd.clone()
        };
        std::fs::write(dir.path().join("plain.txt"), "x".repeat(23)).unwrap();
        let data = calculate_commit_attribution(
            &[state("cli", &[], &[])],
            &staged(&["plain.txt"]),
            &root,
            platform_sep(),
            "sess",
        )
        .expect("a real repo root with a real file");
        assert_eq!(data.files["plain.txt"].human_chars, 23);
        // And a path that escapes the root has no entry: `stat` failed.
        let escaped = calculate_commit_attribution(
            &[state("cli", &[], &[])],
            &staged(&["../../../../definitely/not/here.txt"]),
            &root,
            platform_sep(),
            "sess",
        )
        .expect("the escape is a dropped file, not an error");
        assert!(escaped.files.is_empty());
    }

    /// End-to-end over a REAL repository and the REAL tracker: a staged Claude
    /// edit, a staged human edit with a session baseline (so the `git diff`
    /// evidence path is taken, not `stat`), and a brand-new human file (the
    /// `stat` path). This is the "fake repo with a staged file records the
    /// expected attribution" contract: the numbers below come from legacy's
    /// arithmetic at `src/utils/commitAttribution.ts:629-689`, not from an
    /// injected fact table.
    #[test]
    fn a_staged_file_in_a_fake_repo_records_the_expected_attribution() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(dir.path())
                .args(args)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .expect("git runs");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "test@example.invalid"]);
        run(&["config", "user.name", "Test"]);

        std::fs::write(dir.path().join("seeded.txt"), "alpha\n").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "one\ntwo\nthree\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "base"]);

        let root = dir.path().to_string_lossy().into_owned();
        // The same fn-item shape the sibling `tests` module uses (`:3194`).
        fn no_realpath(_: &str) -> Option<String> {
            None
        }
        let ctx = TrackContext {
            cwd: &root,
            sep: platform_sep(),
            realpath: &no_realpath,
        };
        // Claude appends " beta": common prefix 5 + suffix 1 => contribution 5.
        let state = track_file_modification(
            &AttributionState::create_empty("cli"),
            &ctx,
            "seeded.txt",
            "alpha\n",
            "alpha beta\n",
            1_700_000_000_000,
        );
        assert_eq!(state.file_states["seeded.txt"].claude_contribution, 5);

        std::fs::write(dir.path().join("seeded.txt"), "alpha beta\n").unwrap();
        // A human removes one line from a baselined file => diff evidence, not
        // the file size: one deletion * 40.
        std::fs::write(dir.path().join("notes.txt"), "one\nthree\n").unwrap();
        std::fs::write(dir.path().join("fresh.txt"), "new\n").unwrap();
        run(&["add", "-A"]);

        let mut state = state;
        state.session_baselines.insert(
            "notes.txt".to_owned(),
            Baseline {
                content_hash: compute_content_hash("one\ntwo\nthree\n"),
                mtime: 1,
            },
        );

        let staged = get_staged_files(&root);
        assert_eq!(
            staged,
            vec!["fresh.txt", "notes.txt", "seeded.txt"],
            "the real index must be what the aggregator is fed"
        );
        let data = calculate_commit_attribution(&[state], &staged, &root, platform_sep(), "sess")
            .expect("a staged tree with a populated state");

        assert_eq!(data.version, 1);
        assert_eq!(data.files["seeded.txt"].claude_chars, 5);
        assert_eq!(data.files["seeded.txt"].human_chars, 0);
        assert_eq!(data.files["seeded.txt"].percent, 100);
        assert_eq!(data.files["seeded.txt"].surface, "cli");
        assert_eq!(data.files["notes.txt"].claude_chars, 0);
        assert_eq!(data.files["notes.txt"].human_chars, 40);
        assert_eq!(data.files["notes.txt"].percent, 0);
        assert_eq!(data.files["fresh.txt"].claude_chars, 0);
        assert_eq!(data.files["fresh.txt"].human_chars, 4);
        assert_eq!(data.summary.claude_chars, 5);
        assert_eq!(data.summary.human_chars, 44);
        assert_eq!(data.summary.claude_percent, 10, "5 / 49 rounds to 10");
        assert_eq!(data.summary.surfaces, vec!["cli".to_owned()]);
        assert_eq!(data.surface_breakdown["cli"].claude_chars, 5);
        assert_eq!(data.surface_breakdown["cli"].percent, 10);
        assert_eq!(data.sessions, vec!["sess".to_owned()]);
        assert!(data.excluded_generated.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_realpath(_: &str) -> Option<String> {
        None
    }

    fn ctx<'a>(cwd: &'a str, sep: char) -> TrackContext<'a> {
        TrackContext {
            cwd,
            sep,
            realpath: &no_realpath,
        }
    }

    /// The repo root used to produce the oracle vectors.
    const ROOT: &str = r"E:\agent\doge-code-main";

    #[test]
    fn sanitize_surface_key_matches_legacy_vectors() {
        // :135-147 — every case run through the real legacy function.
        let cases = [
            ("cli/opus-4-6", "cli/claude-opus-4-6"),
            ("no-slash", "no-slash"),
            ("", ""),
            ("/", "/claude"),
            ("//", "//claude"),
            ("a/b/opus-4", "a/b/claude-opus-4"),
            ("cli/", "cli/claude"),
            ("/opus-4-6", "/claude-opus-4-6"),
            ("ide/claude-sonnet-4-5", "ide/claude-sonnet-4-5"),
            ("x/opus-4-6/haiku-3-5", "x/opus-4-6/claude-haiku-3-5"),
            ("///", "///claude"),
        ];
        for (input, want) in cases {
            assert_eq!(sanitize_surface_key(input), want, "input {input:?}");
        }
    }

    #[test]
    fn build_surface_key_vectors() {
        // :237-239 with getCanonicalName injected (already-canonical inputs,
        // as the oracle was called with).
        assert_eq!(
            build_surface_key("cli", "claude-opus-4-6"),
            "cli/claude-opus-4-6"
        );
        assert_eq!(
            build_surface_key("", "claude-sonnet-4-5"),
            "/claude-sonnet-4-5"
        );
        assert_eq!(build_surface_key("weird/surface", "x"), "weird/surface/x");
    }

    #[test]
    fn compute_content_hash_matches_node_sha256_hex() {
        // :244-246 — `createHash('sha256').update(s).digest('hex')`.
        let cases = [
            (
                "",
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                "a",
                "ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb",
            ),
            (
                "café",
                "850f7dc43910ff890f8879c0ed26fe697c93a067ad93a7d50f466a7028a9bf4e",
            ),
            (
                "\u{1F916}",
                "b0d125182029e6c500cbcc81011341df77de8fe24d9e80190c32be390c916ec2",
            ),
            (
                "line1\nline2\r\n",
                "f5d17ba45bc3465c299c1de8a1666b82e5b66570952122565c4840377dd71f98",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(compute_content_hash(input), want, "input {input:?}");
        }
        // 5000 bytes: the oracle's own digest, so both sides hash identical BYTES.
        assert_eq!(
            compute_content_hash(&"x".repeat(5000)),
            "c59d3c0480cc2d71d8f646e735e92da65450311eec46e81a5db8c7e6e8a92054"
        );
    }

    #[test]
    fn contribution_counts_utf16_units_not_bytes_or_codepoints() {
        // The unit choice that no ASCII test can catch: the oracle credits 2
        // for a lone emoji (JS `.length`), where UTF-8 is 4 bytes and Unicode
        // is 1 code point.
        assert_eq!(u16_len("\u{1F916}"), 2);
        assert_eq!("\u{1F916}".len(), 4);
        assert_eq!("\u{1F916}".chars().count(), 1);
        assert_eq!(u16_len("café"), 4);

        let empty = BTreeMap::new();
        let got = compute_file_modification_state(&empty, "f.ts", "", "\u{1F916}", 1).unwrap();
        assert_eq!(got.claude_contribution, 2);
    }

    /// `(old, new, expected contribution)` — each triple is the real legacy
    /// `trackFileModification` on a fresh state.
    const CHAR_MATH: &[(&str, &str, i64)] = &[
        ("", "hello", 5),                           // :340 creation
        ("hello", "", 5),                           // :341 wipe credits OLD
        ("abc", "abd", 1),                          // tail replace
        ("Esc", "esc", 1),                          // same-length replace (:344)
        ("prefixSHAREDsuffix", "prefixXsuffix", 6), // overlap capped at :356
        ("xxxxSHARED", "SHARED", 4),                // prefix strip
        ("SHARED", "SHAREDxx", 2),                  // suffix append
        ("aaa", "aaaaa", 2),
        ("aaaa", "bbbb", 4), // no common region
        ("one", "two", 3),
        ("", "", 0),   // both empty
        ("a", "a", 0), // identical edit credits 0
        ("abab", "ab", 2),
        ("ab", "abab", 2),
        ("abcd", "cdab", 4),
        ("café", "cafe", 1),
        ("\u{1F916}", "\u{1F916}\u{1F916}", 2), // surrogate pairs
        ("AAAA", "ABCD", 3),
    ];

    #[test]
    fn compute_file_modification_state_char_math() {
        for (old, new, want) in CHAR_MATH {
            let empty = BTreeMap::new();
            let got = compute_file_modification_state(&empty, "f.ts", old, new, 1)
                .expect("no throw path in this port");
            assert_eq!(got.claude_contribution, *want, "old={old:?} new={new:?}");
        }
        // 100 identical chars vs 95: only the tail differs.
        let empty = BTreeMap::new();
        let got =
            compute_file_modification_state(&empty, "f.ts", &"x".repeat(100), &"x".repeat(95), 1)
                .unwrap();
        assert_eq!(got.claude_contribution, 5);
    }

    #[test]
    fn contribution_accumulates_without_dedup() {
        // :369 + :373. The oracle applied 'abc'->'abd' three times and got
        // 1, 2, 3 — repeated identical edits are counted again. Ported as-is.
        let c = ctx(ROOT, SEP_WIN);
        let mut state = AttributionState::create_empty("cli");
        let mut seen = vec![];
        for mtime in 0..3i64 {
            state = track_file_modification(&state, &c, "c.ts", "abc", "abd", mtime);
            seen.push(state.file_states["c.ts"].claude_contribution);
        }
        assert_eq!(seen, vec![1, 2, 3]);
    }

    #[test]
    fn track_file_modification_full_sequence() {
        // The oracle's 12-step sequence: same inputs, same order.
        let c = ctx(ROOT, SEP_WIN);
        let steps: &[(&str, &str, &str, i64, i64)] = &[
            ("a.ts", "", "hello", 1, 5),
            ("b.ts", "hello", "", 2, 5),
            ("c.ts", "abc", "abd", 3, 1),
            ("d.ts", "Esc", "esc", 4, 1),
            ("e.ts", "prefixSHAREDsuffix", "prefixXsuffix", 5, 6),
            ("f.ts", "aaa", "aaaaa", 6, 2),
            ("g.ts", "xxxxSHARED", "SHARED", 7, 4),
            ("h.ts", "one", "two", 8, 3),
            ("i.ts", "", "", 9, 0),
            ("j.ts", "a", "a", 10, 0),
            ("\u{e9}\u{301}.ts", "", "\u{1F916}x", 11, 3),
            ("nested/dir/k.ts", "0123456789", "01234X6789", 12, 1),
        ];
        let mut state = AttributionState::create_empty("cli");
        for (path, old, new, mtime, want) in steps {
            state = track_file_modification(&state, &c, path, old, new, *mtime);
            let fs = &state.file_states[*path];
            assert_eq!(fs.claude_contribution, *want, "path {path}");
            assert_eq!(fs.mtime, *mtime);
            assert_eq!(fs.content_hash, compute_content_hash(new));
        }
        assert_eq!(state.file_states.len(), 12);
        // b.ts was wiped: hash of the NEW (empty) content, credit of the OLD.
        assert_eq!(
            state.file_states["b.ts"].content_hash,
            compute_content_hash("")
        );
        assert_eq!(state.file_states["b.ts"].claude_contribution, 5);
        // g.ts is the overlap case: 4, not 6 nor 10.
        assert_eq!(state.file_states["g.ts"].claude_contribution, 4);
        // every non-fileStates field survived the twelve clones
        assert_eq!(state.surface, "cli");
        assert_eq!(state.starting_head_sha, None);
        assert_eq!(state.prompt_count, 0);
    }

    #[test]
    fn track_file_creation_delegates_to_modification_from_empty() {
        // :446 — oracle: 'abcdef' at mtime 7 contributes 6 with that exact hash.
        let c = ctx(ROOT, SEP_WIN);
        let state = track_file_creation(
            &AttributionState::create_empty("cli"),
            &c,
            "new.ts",
            "abcdef",
            7,
        );
        let fs = &state.file_states["new.ts"];
        assert_eq!(fs.claude_contribution, 6);
        assert_eq!(fs.mtime, 7);
        assert_eq!(
            fs.content_hash,
            "bef57ec7f53a6d40beb640a780a639c83bc29ac8a9816f1fc6c5c6dcd93c4721"
        );
    }

    #[test]
    fn track_file_deletion_forces_empty_hash_and_credits_old_content() {
        // :461-466 — oracle totals 10 for track('12345') then delete('67890').
        let c = ctx(ROOT, SEP_WIN);
        let state = track_file_modification(
            &AttributionState::create_empty("cli"),
            &c,
            "gone.ts",
            "",
            "12345",
            1,
        );
        let state = track_file_deletion(&state, &c, "gone.ts", "67890", 555);
        let fs = &state.file_states["gone.ts"];
        assert_eq!(fs.content_hash, "");
        assert_eq!(fs.claude_contribution, 10);
        assert_eq!(fs.mtime, 555);

        // deleting a never-tracked file still records it (oracle: 3)
        let s2 = track_file_deletion(
            &AttributionState::create_empty("cli"),
            &c,
            "untracked.ts",
            "xyz",
            1,
        );
        assert_eq!(s2.file_states["untracked.ts"].claude_contribution, 3);
        assert_eq!(s2.file_states["untracked.ts"].content_hash, "");
    }

    #[test]
    fn bulk_changes_match_the_oracle_batches() {
        // :489-542 — five batches, each on a fresh empty state, expected values
        // transcribed from the oracle run.
        let c = ctx(ROOT, SEP_WIN);
        let empty = AttributionState::create_empty("cli");
        let batches: Vec<Vec<BulkChange<'_>>> = vec![
            vec![
                BulkChange {
                    path: "p.ts",
                    kind: BulkChangeKind::Modified,
                    old_content: "abc",
                    new_content: "abd",
                    mtime: Some(1),
                },
                BulkChange {
                    path: "p.ts",
                    kind: BulkChangeKind::Modified,
                    old_content: "abd",
                    new_content: "abe",
                    mtime: Some(2),
                },
            ],
            vec![
                BulkChange {
                    path: "q.ts",
                    kind: BulkChangeKind::Created,
                    old_content: "",
                    new_content: "hello",
                    mtime: Some(1),
                },
                BulkChange {
                    path: "q.ts",
                    kind: BulkChangeKind::Deleted,
                    old_content: "zz",
                    new_content: "",
                    mtime: Some(2),
                },
            ],
            vec![BulkChange {
                path: "r.ts",
                kind: BulkChangeKind::Deleted,
                old_content: "del",
                new_content: "",
                mtime: Some(1),
            }],
            vec![BulkChange {
                path: "s.ts",
                kind: BulkChangeKind::Modified,
                old_content: "",
                new_content: "",
                mtime: Some(1),
            }],
            vec![BulkChange {
                path: "t.ts",
                kind: BulkChangeKind::Modified,
                old_content: "aaaa",
                new_content: "bbbb",
                mtime: Some(5),
            }],
        ];
        let want: &[(&str, i64, &str, i64)] = &[
            (
                "p.ts",
                2,
                "d81a65c1de02e17d9cfd88d68a8768fd1e3262f5e2fb859382fe33734b3f3ca8",
                2,
            ),
            ("q.ts", 7, "", 2),
            ("r.ts", 3, "", 1),
            (
                "s.ts",
                0,
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
                1,
            ),
            (
                "t.ts",
                4,
                "81cc5b17018674b401b42f35ba07bb79e211239c23bffe658da1577e3e646877",
                5,
            ),
        ];
        for (i, batch) in batches.iter().enumerate() {
            let (path, contribution, hash, mtime) = want[i];
            let got = track_bulk_file_changes(&empty, &c, batch, 999_999);
            assert_eq!(got.file_states.len(), 1, "batch {i}");
            let fs = &got.file_states[path];
            assert_eq!(
                fs.claude_contribution, contribution,
                "batch {i} path {path}"
            );
            assert_eq!(fs.content_hash, hash);
            assert_eq!(fs.mtime, mtime);
        }

        // an empty batch changes nothing (:500 then no iterations)
        assert_eq!(track_bulk_file_changes(&empty, &c, &[], 1), empty);

        // :503 — an absent mtime resolves against the caller's clock.
        let no_mtime = [BulkChange {
            path: "w.ts",
            kind: BulkChangeKind::Modified,
            old_content: "",
            new_content: "q",
            mtime: None,
        }];
        let got = track_bulk_file_changes(&empty, &c, &no_mtime, 4242);
        assert_eq!(got.file_states["w.ts"].mtime, 4242);
    }

    #[test]
    fn bulk_on_tracked_state_accumulates_like_the_oracle() {
        // Oracle: a single ('' -> 'q') track yields 1; feeding the SAME change
        // through bulk on top of that state yields 2, because both paths add to
        // the stored contribution rather than overwrite it.
        let c = ctx(ROOT, SEP_WIN);
        let seeded = track_file_modification(
            &AttributionState::create_empty("cli"),
            &c,
            "u.ts",
            "",
            "q",
            1,
        );
        assert_eq!(seeded.file_states["u.ts"].claude_contribution, 1);
        let bulk = track_bulk_file_changes(
            &seeded,
            &c,
            &[BulkChange {
                path: "u.ts",
                kind: BulkChangeKind::Modified,
                old_content: "",
                new_content: "q",
                mtime: Some(1),
            }],
            1,
        );
        assert_eq!(bulk.file_states["u.ts"].claude_contribution, 2);
        assert_eq!(
            bulk.file_states["u.ts"].content_hash,
            "8e35c2cd3bf6641bdb0e2050b76932cbb2e6034a0ddacc1d9bea82a6ba57f7cf"
        );
    }

    #[test]
    fn normalize_file_path_windows_vectors() {
        // :252-291 — every branch of the fall-through chain, each output
        // taken from the real function with realpathSync unavailable.
        let rp = no_realpath;
        let n = |p: &str| normalize_file_path(p, ROOT, SEP_WIN, &rp);

        // relative inputs pass through untouched (:256-258)
        assert_eq!(n("relative/path.ts"), "relative/path.ts");
        assert_eq!(n("./dot-rel.ts"), "./dot-rel.ts");
        assert_eq!(n("../up.ts"), "../up.ts");
        assert_eq!(n("a/b/../c.ts"), "a/b/../c.ts");
        assert_eq!(n(""), "");

        // absolute under the root -> relative, forward slashes (:282)
        assert_eq!(n(&format!(r"{ROOT}\x.ts")), "x.ts");
        assert_eq!(n(&format!(r"{ROOT}\deep\deeper\f.ts")), "deep/deeper/f.ts");
        assert_eq!(n(&format!(r"{ROOT}\dot.dir\x.ts")), "dot.dir/x.ts");
        // Node's relative() folds '.' and '..' before returning
        assert_eq!(n(&format!(r"{ROOT}\a\..\b.ts")), "b.ts");
        assert_eq!(n(&format!(r"{ROOT}\.\c.ts")), "c.ts");
        assert_eq!(n(&format!(r"{ROOT}\\double.ts")), "double.ts");
        assert_eq!(n(&format!(r"{ROOT}\trailing\")), "trailing");
        assert_eq!(n(&format!(r"{ROOT}\..\outside.ts")), "../outside.ts");
        // the root and root+sep both normalize to "" (:279)
        assert_eq!(n(ROOT), "");
        assert_eq!(n(&format!(r"{ROOT}\")), "");

        // outside the root -> verbatim (:290)
        assert_eq!(n(r"C:\Windows\somewhere.txt"), r"C:\Windows\somewhere.txt");
        assert_eq!(n(r"\\host\share\x.ts"), r"\\host\share\x.ts");
        assert_eq!(
            n(r"\\.\E:\agent\doge-code-main\devicepath.ts"),
            r"\\.\E:\agent\doge-code-main\devicepath.ts"
        );
        assert_eq!(n("E:relativedrive.ts"), "E:relativedrive.ts");
        assert_eq!(
            n(r"C:\gent\doge-code-main\otherdrive.ts"),
            r"C:\gent\doge-code-main\otherdrive.ts"
        );
        assert_eq!(
            n(r"E:\agent\doge-code-main.ts"),
            r"E:\agent\doge-code-main.ts"
        );
        assert_eq!(
            n(r"E:\agent\doge-code-mainx\badprefix.ts"),
            r"E:\agent\doge-code-mainx\badprefix.ts"
        );

        // QUIRK (case-sensitivity): JS `startsWith` at :278 is case-sensitive,
        // so a differently-cased root is not normalized even though Windows
        // resolves both spellings to the same directory.
        assert_eq!(
            n(r"E:\AGENT\DOGE-CODE-MAIN\UPPER.ts"),
            r"E:\AGENT\DOGE-CODE-MAIN\UPPER.ts"
        );
        assert_eq!(
            n(r"e:\agent\doge-code-main\lower.ts"),
            r"e:\agent\doge-code-main\lower.ts"
        );
        // QUIRK (separator): the :278 test uses `sep`, so a forward-slash
        // absolute path under the root is returned VERBATIM on Windows.
        assert_eq!(
            n("E:/agent/doge-code-main/slashy.ts"),
            "E:/agent/doge-code-main/slashy.ts"
        );
    }

    #[test]
    fn normalize_file_path_uses_realpath_when_supplied() {
        // :262-275 — the macOS /tmp -> /private/tmp case the comment names.
        let rp = |p: &str| -> Option<String> {
            if p.starts_with("/tmp/app") {
                Some(p.replacen("/tmp", "/private/tmp", 1))
            } else {
                None
            }
        };
        assert_eq!(
            normalize_file_path("/tmp/app/x.ts", "/tmp/app", SEP_POSIX, &rp),
            "x.ts"
        );
        // Without resolution the same call would have missed entirely:
        let none = |_: &str| -> Option<String> { None };
        assert_eq!(
            normalize_file_path("/private/tmp/app/x.ts", "/tmp/app", SEP_POSIX, &none),
            "/private/tmp/app/x.ts"
        );
        // one side resolving and the other throwing still normalizes, because
        // the fallback at :286-288 re-tests the UNRESOLVED pair — which does
        // start with the cwd. TRACED from :286-288, not an oracle run: this
        // split-realpath shape needs a symlink the probe host does not have.
        let only_file = |p: &str| -> Option<String> {
            if p == "/tmp/app/x.ts" {
                Some("/real/app/x.ts".to_owned())
            } else {
                None
            }
        };
        assert_eq!(
            normalize_file_path("/tmp/app/x.ts", "/tmp/app", SEP_POSIX, &only_file),
            "x.ts"
        );
    }

    #[test]
    fn expand_file_path_vectors() {
        // :296-301 — all seven outputs below are the real legacy
        // expandFilePath() with repo root E:\agent\doge-code-main.
        assert_eq!(
            expand_file_path("x/y.ts", ROOT, SEP_WIN),
            r"E:\agent\doge-code-main\x\y.ts",
            "join() rewrites separators"
        );
        assert_eq!(
            expand_file_path("a.ts", ROOT, SEP_WIN),
            r"E:\agent\doge-code-main\a.ts"
        );
        assert_eq!(
            expand_file_path("deep/../b.ts", ROOT, SEP_WIN),
            r"E:\agent\doge-code-main\b.ts",
            "join() normalizes, so .. collapses BEFORE any containment check"
        );
        assert_eq!(expand_file_path("", ROOT, SEP_WIN), ROOT, "join(cwd,'')");
        assert_eq!(
            expand_file_path("a/", ROOT, SEP_WIN),
            r"E:\agent\doge-code-main\a\",
            "a trailing separator survives normalize()"
        );
        assert_eq!(
            expand_file_path("./z.ts", ROOT, SEP_WIN),
            r"E:\agent\doge-code-main\z.ts"
        );
        assert_eq!(
            expand_file_path("../../out.ts", ROOT, SEP_WIN),
            r"E:\out.ts",
            "QUIRK: expandFilePath happily escapes the repo root; it is a join, \
             not a containment guard"
        );
        assert_eq!(
            expand_file_path(r"a\b/c.ts", ROOT, SEP_WIN),
            r"E:\agent\doge-code-main\a\b\c.ts"
        );
        assert_eq!(expand_file_path(r"C:\abs.ts", ROOT, SEP_WIN), r"C:\abs.ts");
        assert_eq!(
            expand_file_path("x/y.ts", "/tmp/app", SEP_POSIX),
            "/tmp/app/x/y.ts"
        );
    }

    #[test]
    fn empty_state_shape_matches_legacy() {
        // :306-319 — two empty maps, null head SHA, every counter zero.
        let s = AttributionState::create_empty("cli");
        assert!(s.file_states.is_empty());
        assert!(s.session_baselines.is_empty());
        assert_eq!(s.surface, "cli");
        assert_eq!(s.starting_head_sha, None);
        assert_eq!(
            (
                s.prompt_count,
                s.prompt_count_at_last_commit,
                s.permission_prompt_count,
                s.permission_prompt_count_at_last_commit,
                s.escape_count,
                s.escape_count_at_last_commit,
            ),
            (0, 0, 0, 0, 0, 0)
        );
        // getClientSurface() (:229-231): '' and '0' are VALUES, not absent.
        assert_eq!(AttributionState::create_empty("").surface, "");
        assert_eq!(AttributionState::create_empty("0").surface, "0");
        assert_eq!(AttributionState::create_empty("sdk-ts").surface, "sdk-ts");
    }

    #[test]
    fn snapshot_message_shape() {
        // :872-894 driven with the oracle's exact state.
        let c = ctx(ROOT, SEP_WIN);
        let mut state = track_file_modification(
            &AttributionState::create_empty("cli"),
            &c,
            "x.ts",
            "",
            "hello",
            3,
        );
        state.prompt_count = 4;
        state.prompt_count_at_last_commit = 1;
        state.permission_prompt_count = 2;
        state.permission_prompt_count_at_last_commit = 1;
        state.escape_count = 5;
        state.escape_count_at_last_commit = 2;

        let snap = state_to_snapshot_message(&state, "11111111-2222-3333-4444-555555555555");
        assert_eq!(snap.kind, "attribution-snapshot");
        assert_eq!(snap.surface, "cli");
        assert_eq!(snap.file_states.len(), 1);
        let fs = &snap.file_states["x.ts"];
        assert_eq!(fs.claude_contribution, 5);
        assert_eq!(fs.mtime, 3);
        assert_eq!(
            fs.content_hash,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );

        // The serialized form carries exactly legacy's ten keys. NOTE the
        // deliberate divergence: legacy's `Object.keys` order is the literal
        // order (recorded in SNAPSHOT_FIELD_ORDER, oracle-verified), while a
        // BTreeMap emits sorted order. Parsed equality holds; byte equality of
        // a persisted transcript line does NOT. Flagged in NOT-CLAIMED rather
        // than hidden behind a sort.
        let json = serde_json::to_string(&snap).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        let mut got: Vec<&str> = v.as_object().unwrap().keys().map(|s| s.as_str()).collect();
        let mut want: Vec<&str> = SNAPSHOT_FIELD_ORDER.to_vec();
        got.sort();
        want.sort();
        assert_eq!(got, want);
        assert_eq!(
            v["type"].as_str().unwrap(),
            "attribution-snapshot",
            "discriminator key name is unchanged"
        );
    }

    #[test]
    fn snapshots_hash_absolute_external_paths_instead_of_persisting_them() {
        let mut state = AttributionState::create_empty("cli");
        state.file_states.insert(
            r"C:\Users\alice\private\secret.txt".to_owned(),
            FileAttributionState {
                content_hash: compute_content_hash("secret file body"),
                claude_contribution: 3,
                mtime: 1,
            },
        );
        state.file_states.insert(
            "src/local.rs".to_owned(),
            FileAttributionState {
                content_hash: compute_content_hash("local"),
                claude_contribution: 1,
                mtime: 1,
            },
        );

        let snap = state_to_snapshot_message(&state, "m");
        let json = serde_json::to_string(&snap).unwrap();
        assert!(!json.contains("alice"), "{json}");
        assert!(!json.contains("private"), "{json}");
        assert!(!json.contains("secret file body"), "{json}");
        assert!(json.contains("[REDACTED_PATH]/"), "{json}");
        assert!(snap.file_states.contains_key("src/local.rs"));
        assert_eq!(snap.file_states.len(), 2);
    }

    #[test]
    fn snapshot_field_names_and_types() {
        // Key-name parity independent of serialization order.
        let mut want: Vec<&str> = SNAPSHOT_FIELD_ORDER.to_vec();
        want.sort();
        let snap = state_to_snapshot_message(&AttributionState::default(), "m");
        let v: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&snap).unwrap()).unwrap();
        let mut got: Vec<&str> = v.as_object().unwrap().keys().map(|s| s.as_str()).collect();
        got.sort();
        assert_eq!(got, want);
    }

    #[test]
    fn snapshot_round_trip_drops_baselines_and_head_sha() {
        // :882-893 omits both fields, :915-917 rebuilds only fileStates — the
        // oracle's round trip returned `restoredBaselines === {}`.
        let mut state = AttributionState::create_empty("cli");
        state.session_baselines.insert(
            "z.ts".to_owned(),
            Baseline {
                content_hash: "Z".to_owned(),
                mtime: 9,
            },
        );
        state.starting_head_sha = Some("abc123".to_owned());
        let snap = state_to_snapshot_message(&state, "d0000000-0000-0000-0000-000000000000");
        let back = restore_attribution_state_from_snapshots(std::slice::from_ref(&snap), "cli");
        assert!(back.session_baselines.is_empty());
        assert_eq!(back.starting_head_sha, None);
        // and the snapshot itself has no room for them
        let v: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&snap).unwrap()).unwrap();
        assert!(v.get("sessionBaselines").is_none());
        assert!(v.get("startingHeadSha").is_none());
    }

    #[test]
    fn restore_reads_only_the_last_snapshot() {
        // :909 — the oracle's three shapes.
        let snap =
            |surface: &str, path: &str, contrib: i64, prompt: i64| AttributionSnapshotMessage {
                kind: "attribution-snapshot".to_owned(),
                message_id: "a0000000-0000-0000-0000-000000000000".to_owned(),
                surface: surface.to_owned(),
                file_states: BTreeMap::from([(
                    path.to_owned(),
                    FileAttributionState {
                        content_hash: "H".to_owned(),
                        claude_contribution: contrib,
                        mtime: 1,
                    },
                )]),
                prompt_count: prompt,
                prompt_count_at_last_commit: 0,
                permission_prompt_count: 0,
                permission_prompt_count_at_last_commit: 0,
                escape_count: 0,
                escape_count_at_last_commit: 0,
            };

        // no snapshots -> fresh empty state with the injected default surface
        assert_eq!(
            restore_attribution_state_from_snapshots(&[], "cli"),
            AttributionState::create_empty("cli")
        );

        // three identical snapshots are NOT summed: the quadratic-growth bug
        // the comment at :904-908 documents. Oracle: contribution stays 5.
        let one = snap("cli", "x.ts", 5, 4);
        let r = restore_attribution_state_from_snapshots(
            &[one.clone(), one.clone(), one.clone()],
            "cli",
        );
        assert_eq!(r.file_states["x.ts"].claude_contribution, 5);
        assert_eq!(r.prompt_count, 4);

        // last wins outright, and an earlier path is DROPPED (no merge)
        let r = restore_attribution_state_from_snapshots(
            &[snap("old", "k.ts", 500, 9), snap("new", "j.ts", 3, 1)],
            "cli",
        );
        assert_eq!(r.surface, "new");
        assert_eq!(r.prompt_count, 1);
        assert!(r.file_states.get("k.ts").is_none(), "not merged");
        assert_eq!(r.file_states["j.ts"].claude_contribution, 3);

        // a snapshot with NO fileStates entry for a path yields an empty map,
        // i.e. restore is not additive (oracle: missingCounts -> all zeros)
        let bare = AttributionSnapshotMessage {
            kind: "attribution-snapshot".to_owned(),
            message_id: "c0000000-0000-0000-0000-000000000000".to_owned(),
            surface: "s".to_owned(),
            file_states: BTreeMap::new(),
            prompt_count: 0,
            prompt_count_at_last_commit: 0,
            permission_prompt_count: 0,
            permission_prompt_count_at_last_commit: 0,
            escape_count: 0,
            escape_count_at_last_commit: 0,
        };
        let r = restore_attribution_state_from_snapshots(&[bare], "cli");
        assert_eq!(r.surface, "s");
        assert_eq!(r, AttributionState::create_empty("s"));
    }

    #[test]
    fn restore_from_log_matches_restore() {
        // :934-940 — the callback wrapper changes nothing.
        let snap = AttributionSnapshotMessage {
            kind: "attribution-snapshot".to_owned(),
            message_id: "c0000000-0000-0000-0000-000000000000".to_owned(),
            surface: "ide".to_owned(),
            file_states: BTreeMap::new(),
            prompt_count: 7,
            prompt_count_at_last_commit: 2,
            permission_prompt_count: 1,
            permission_prompt_count_at_last_commit: 1,
            escape_count: 3,
            escape_count_at_last_commit: 0,
        };
        let via_log = attribution_restore_state_from_log(&[snap.clone()], "cli");
        let direct = restore_attribution_state_from_snapshots(&[snap], "cli");
        assert_eq!(via_log, direct);
        assert_eq!(via_log.surface, "ide");
        assert_eq!(via_log.prompt_count, 7);
        assert_eq!(via_log.permission_prompt_count, 1);
        assert_eq!(via_log.escape_count, 3);
    }

    #[test]
    fn increment_prompt_count_snapshots_the_incremented_state() {
        // :954-960 — oracle: 4 -> 5, and the snapshot carries 5 too.
        let mut state = AttributionState::create_empty("cli");
        state.prompt_count = 4;
        let (next, snap) = increment_prompt_count(&state, "11111111-2222-3333-4444-555555555555");
        assert_eq!(next.prompt_count, 5);
        assert_eq!(
            snap.prompt_count, 5,
            "snapshot is built AFTER the increment"
        );
        assert_eq!(state.prompt_count, 4, "input is not mutated");
        assert_eq!(snap.message_id, "11111111-2222-3333-4444-555555555555");
        assert_eq!(snap.surface, "cli");

        // twice in a row: 0 -> 1 -> 2 (oracle's `incSecond.promptCount === 2`)
        let (once, _) = increment_prompt_count(&AttributionState::create_empty("cli"), "u1");
        let (twice, _) = increment_prompt_count(&once, "u2");
        assert_eq!((once.prompt_count, twice.prompt_count), (1, 2));
        assert_eq!(twice.surface, "cli");
        assert!(twice.file_states.is_empty());
    }

    #[test]
    fn repo_class_readers_match_the_three_way_cache() {
        // :98-108 — only 'internal' is true; null is a distinct state.
        assert!(!is_internal_model_repo_cached(RepoClass::Unclassified));
        assert!(!is_internal_model_repo_cached(RepoClass::External));
        assert!(!is_internal_model_repo_cached(RepoClass::None));
        assert!(is_internal_model_repo_cached(RepoClass::Internal));
        assert_eq!(get_repo_class_cached(RepoClass::Unclassified), None);
        assert_eq!(
            get_repo_class_cached(RepoClass::None),
            Some(RepoClass::None)
        );
        assert_eq!(
            get_repo_class_cached(RepoClass::External),
            Some(RepoClass::External)
        );
    }

    #[test]
    fn allowlist_membership_matches_legacy_substring_semantics() {
        // :30-75 + :126. Yes/no expectations follow `url.includes(repo)`
        // exactly, the rule the oracle applies.
        let yes = [
            "git@github.com:anthropics/claude-cli-internal.git",
            "https://github.com/anthropics/trellis",
            "github.com/anthropics/claude-cli-internal",
            "prefix-github.com:anthropics/casino-suffix", // substring, not boundary
        ];
        let no = [
            "git@github.com:anthropics/public-repo",
            "",
            "github.com:anthropics/mynotherepo",
            "github.com:anthropics/claude-code", // explicitly PUBLIC (:25-26)
            "E:\\not\\a\\url",
        ];
        for u in yes {
            assert!(remote_url_matches_allowlist(u), "{u} should be internal");
        }
        for u in no {
            assert!(!remote_url_matches_allowlist(u), "{u} should be external");
        }
        // the list itself: 44 entries = 22 repos x (SSH, HTTPS)
        assert_eq!(INTERNAL_MODEL_REPOS.len(), 44);
        assert_eq!(
            INTERNAL_MODEL_REPOS
                .iter()
                .filter(|r| r.starts_with("github.com:anthropics/"))
                .count(),
            22
        );
        assert_eq!(
            INTERNAL_MODEL_REPOS
                .iter()
                .filter(|r| r.starts_with("github.com/anthropics/"))
                .count(),
            22
        );
    }

    #[test]
    fn no_remote_is_never_internal() {
        // The oracle ran isInternalModelRepo() with cwd = this repo and got
        // `false` with the cache at 'none' (no remote configured). Effecting
        // path, so only its conclusion is pinned here.
        assert!(!is_internal_model_repo_cached(RepoClass::None));
        assert!(!remote_url_matches_allowlist(""));
    }

    // -- provisional tracker -------------------------------------------------

    #[test]
    fn strip_verbatim_only_touches_verbatim_forms() {
        assert_eq!(strip_verbatim(r"\\?\D:\x\y.rs"), r"D:\x\y.rs");
        assert_eq!(strip_verbatim(r"\\?\UNC\srv\share\a"), r"\\srv\share\a");
        assert_eq!(strip_verbatim(r"\\.\pipe\named"), r"pipe\named");
        // untouched
        assert_eq!(strip_verbatim(r"D:\x\y.rs"), r"D:\x\y.rs");
        assert_eq!(strip_verbatim("/tmp/a.ts"), "/tmp/a.ts");
        assert_eq!(strip_verbatim("./a.ts"), "./a.ts");
    }

    #[test]
    fn slot_records_an_edit_keyed_by_normalized_path() {
        let _serial = lock_tracker_for_tests();
        let sep = sep_for_os();
        let cwd = if cfg!(windows) { r"E:\repo" } else { "/repo" };
        set_tracker(Some(Tracker::new("cli", cwd, sep)));

        // Built with the platform separator so it is genuinely absolute here; the
        // key must come back forward-slashed either way (`:282`).
        let abs = format!("{cwd}{sep}sub{sep}a.ts");
        // legacy counts UTF-16 units; "abc" -> "abd" is a 1-unit change
        let stored =
            record_file_modification(&abs, "abc", "abd", 7).expect("a tracker is installed");
        assert_eq!(stored.claude_contribution, 1);
        assert_eq!(stored.mtime, 7);
        assert_eq!(stored.content_hash, compute_content_hash("abd"));

        let state = tracker().unwrap().state;
        assert_eq!(state.file_states.len(), 1);
        assert_eq!(
            state.file_states.keys().collect::<Vec<_>>(),
            vec!["sub/a.ts"],
            "keys are forward-slashed paths relative to the repo root"
        );
    }

    #[test]
    fn slot_records_a_creation_for_content_from_nothing() {
        let _serial = lock_tracker_for_tests();
        set_tracker(Some(Tracker::new("cli", "x", '/')));
        let stored = record_file_creation("x/new.ts", "hello", 11).expect("tracker");
        // `trackFileCreation` delegates to a modification from `""` (`:446`), so
        // the credit is the whole NEW length (`:338-340`).
        assert_eq!(stored.claude_contribution, 5);
        assert_eq!(stored.mtime, 11);
    }

    #[test]
    fn slot_accumulates_repeated_identical_edits_without_dedup() {
        let _serial = lock_tracker_for_tests();
        set_tracker(Some(Tracker::new("cli", "x", '/')));
        let mut seen = Vec::new();
        for _ in 0..3 {
            let stored = record_file_modification("x/f.ts", "abc", "abd", 1).unwrap();
            seen.push(stored.claude_contribution);
        }
        // The oracle applied `abc->abd` three times and got 1, 2, 3: legacy has
        // no idempotence and no dedup. A slot that replaced instead of
        // accumulating would report 1, 1, 1.
        assert_eq!(seen, vec![1, 2, 3]);
    }

    #[test]
    fn slot_sees_relative_and_absolute_spelling_as_the_legacy_two_keys() {
        let _serial = lock_tracker_for_tests();
        // sep forced to '/' so this reads the same on every platform: the point
        // is legacy's string behaviour, not this OS's paths.
        set_tracker(Some(Tracker::new("cli", "/x", '/')));
        record_file_modification("/x/a.ts", "abc", "abd", 1).unwrap();
        record_file_modification("./a.ts", "abc", "abd", 1).unwrap();
        let state = tracker().unwrap().state;
        // Pinned TRAP, not approved behaviour: `normalizeFilePath` returns a
        // relative path verbatim (`:256-258`), so `./a.ts` never collapses to
        // `a.ts` and one file gets two entries, each crediting 1. The call site
        // in `file_tools.rs` sidesteps this by always passing a resolved path
        // (pinned by `attribution_relative_and_absolute_input_share_one_key`
        // there); this test records what the module would do with raw model input.
        assert_eq!(
            state.file_states.keys().collect::<Vec<_>>(),
            vec!["./a.ts", "a.ts"]
        );
        assert_eq!(
            state.file_states.get("./a.ts").unwrap().claude_contribution,
            1
        );
        assert_eq!(
            state.file_states.get("a.ts").unwrap().claude_contribution,
            1
        );
    }

    #[test]
    fn slot_self_installs_a_default_state_when_nothing_wired_it_up() {
        let _serial = lock_tracker_for_tests();
        set_tracker(None);
        let stored = record_file_creation("by-default.ts", "abc", 3).unwrap();
        assert_eq!(stored.claude_contribution, 3);
        let state = tracker().unwrap().state;
        // `createEmptyAttributionState()` seeds the surface from
        // `CLAUDE_CODE_ENTRYPOINT ?? 'cli'` (`:229`/`:310`).
        let expected = std::env::var("CLAUDE_CODE_ENTRYPOINT").unwrap_or_else(|_| "cli".into());
        assert_eq!(state.surface, expected);
        set_tracker(None);
    }

    #[test]
    fn get_file_mtime_falls_back_to_the_injected_clock() {
        let _serial = lock_tracker_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("timed.txt");
        std::fs::write(&file, "x").unwrap();
        let real = get_file_mtime(&file.to_string_lossy(), 1);
        // A real stat must NOT return the fallback — that is the difference
        // between `getFileMtime` and simply passing `Date.now()`.
        assert_ne!(
            real, 1,
            "mtime should come from the filesystem, not the fallback"
        );
        assert!(real > 1_600_000_000_000, "implausibly small: {real}");
        // Missing file -> legacy's `catch` -> the injected now.
        assert_eq!(
            get_file_mtime(&dir.path().join("ghost.txt").to_string_lossy(), 99),
            99
        );
    }

    fn sep_for_os() -> char {
        if cfg!(windows) { '\\' } else { '/' }
    }

    /// A throwaway git repository. `git` is on PATH in this build's test
    /// environments (the lane rules require it), and the identity is set
    /// per-repo so the host's global config is never read or written.
    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(dir.path())
                .args(args)
                .output()
                .expect("git runs");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "test@example.invalid"]);
        run(&["config", "user.name", "Test"]);
        dir
    }

    /// `getStagedFiles` (`src/utils/commitAttribution.ts:817-841`):
    /// `git diff --cached --name-only`, split on newlines with empty entries
    /// filtered, and an empty list on every failure path. A clean tree and a
    /// non-repository directory are both failures that must not invent names.
    #[test]
    fn get_staged_files_reads_git_diff_cached_and_returns_empty_on_failure() {
        let dir = repo();
        let cwd = dir.path().to_string_lossy().into_owned();
        assert_eq!(get_staged_files(&cwd), Vec::<String>::new());

        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        assert!(
            std::process::Command::new("git")
                .current_dir(dir.path())
                .args(["add", "a.txt"])
                .output()
                .unwrap()
                .status
                .success()
        );
        assert_eq!(get_staged_files(&cwd), vec!["a.txt".to_owned()]);

        assert!(
            std::process::Command::new("git")
                .current_dir(dir.path())
                .args(["commit", "-qm", "base"])
                .output()
                .unwrap()
                .status
                .success()
        );
        assert_eq!(get_staged_files(&cwd), Vec::<String>::new());

        std::fs::write(dir.path().join("b.txt"), "two\n").unwrap();
        assert!(
            std::process::Command::new("git")
                .current_dir(dir.path())
                .args(["add", "b.txt"])
                .output()
                .unwrap()
                .status
                .success()
        );
        assert_eq!(get_staged_files(&cwd), vec!["b.txt".to_owned()]);

        let outside = tempfile::tempdir().unwrap();
        assert_eq!(
            get_staged_files(&outside.path().to_string_lossy()),
            Vec::<String>::new(),
            "a non-repository directory yields the empty failure arm"
        );
    }

    /// `isFileDeleted` (`src/utils/commitAttribution.ts:793-812`) is
    /// `stdout.trim().startsWith("D\t")`: only the first staged status letter
    /// decides, so an addition or modification is not a deletion.
    #[test]
    fn is_file_deleted_reads_the_first_staged_status_letter() {
        let dir = repo();
        let cwd = dir.path().to_string_lossy().into_owned();
        std::fs::write(dir.path().join("gone.txt"), "one\n").unwrap();
        std::fs::write(dir.path().join("kept.txt"), "one\n").unwrap();
        for args in [
            ["add", "gone.txt"].as_slice(),
            ["add", "kept.txt"].as_slice(),
        ] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(dir.path())
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        }
        assert!(
            std::process::Command::new("git")
                .current_dir(dir.path())
                .args(["commit", "-qm", "base"])
                .output()
                .unwrap()
                .status
                .success()
        );

        std::fs::write(dir.path().join("kept.txt"), "two\n").unwrap();
        assert!(
            std::process::Command::new("git")
                .current_dir(dir.path())
                .args(["add", "kept.txt"])
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(
            !is_file_deleted(&cwd, "kept.txt"),
            "a staged modification is not a deletion"
        );

        assert!(
            std::process::Command::new("git")
                .current_dir(dir.path())
                .args(["rm", "-q", "gone.txt"])
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(is_file_deleted(&cwd, "gone.txt"));
        assert!(
            !is_file_deleted(&cwd, "never-tracked.txt"),
            "an untracked path is not a deletion"
        );
    }

    /// `isGitTransientState` (`src/utils/commitAttribution.ts:843-867`) reads
    /// the five indicators directly under the resolved git dir; it never asks
    /// git. Both shapes resolveGitDir supports are covered: a `.git` directory
    /// and a `.git` pointer file used by worktrees/submodules.
    #[test]
    fn is_git_transient_state_reads_all_five_indicators_and_the_gitdir_pointer() {
        let sep = sep_for_os();
        let no_repo = tempfile::tempdir().unwrap();
        assert!(
            !is_git_transient_state(&no_repo.path().to_string_lossy(), sep),
            "no .git means not transient"
        );

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let cwd = dir.path().to_string_lossy().into_owned();
        assert!(!is_git_transient_state(&cwd, sep));

        for indicator in [
            "rebase-merge",
            "rebase-apply",
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "BISECT_LOG",
        ] {
            let path = dir.path().join(".git").join(indicator);
            if indicator.starts_with("rebase-") {
                std::fs::create_dir(&path).unwrap();
            } else {
                std::fs::write(&path, "x").unwrap();
            }
            assert!(
                is_git_transient_state(&cwd, sep),
                "{indicator} must read as transient"
            );
            let _ = std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir(&path));
            assert!(!is_git_transient_state(&cwd, sep));
        }

        // A worktree/submodule `.git` POINTER: the indicators live in the
        // directory the pointer names, not beside the pointer.
        let pointer_root = tempfile::tempdir().unwrap();
        let real_git = pointer_root.path().join("realgit");
        let work = pointer_root.path().join("work");
        std::fs::create_dir(&real_git).unwrap();
        std::fs::create_dir(&work).unwrap();
        std::fs::write(work.join(".git"), format!("gitdir: ../realgit\n")).unwrap();
        std::fs::write(real_git.join("MERGE_HEAD"), "x").unwrap();
        assert!(
            is_git_transient_state(&work.to_string_lossy(), sep),
            "the pointer target's MERGE_HEAD must be seen"
        );
    }
}
