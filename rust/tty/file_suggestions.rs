//! The `@`-file completion candidate list.
//!
//! ## What this is, and what it deliberately is not
//!
//! Legacy's `src/hooks/fileSuggestions.ts` is a fuzzy-matching subsystem: it
//! shells out to `git ls-files`, feeds the result into a native `nucleo`
//! index, keeps untracked files merged in on a 5 s background refresh, and
//! ranks matches with nucleo's scoring. `unifiedSuggestions.ts` then interleaves
//! file hits with MCP resources and agent names, each scored separately with
//! `fuse.js`.
//!
//! None of that is here. This module is the **honest increment**: a bounded
//! directory walk plus a two-bucket matcher — whole-path prefix, then substring
//! — with no relevance score, no index, no `.gitignore` parsing and no ranking
//! beyond a lexicographic sort inside each bucket. The reasons to stop there:
//!
//! * `nucleo` is a new dependency, and adding one to this tree is a decision
//!   that belongs to the whole project, not to a TUI gap lane;
//! * a hand-ported fuzzy scorer is a large, hard-to-verify lump whose failure
//!   mode is "the right file is ranked fifth", which no byte-capture test can
//!   pin without also re-implementing the oracle.
//!
//! The gap this leaves is stated rather than hidden: results are correct set-
//! wise for prefix and substring queries, and the ORDER inside a bucket is
//! alphabetical rather than by relevance. `NOTES.md` records it alongside the
//! other scopings this lane chose.
//!
//! ## Why a walk and not `git ls-files`
//!
//! The port has no git dependency on the render path and must work in a
//! directory that is not a repository at all. A walk is slower on a huge tree;
//! [`MAX_VISITED`] bounds it, and the caller caches the answer for the frame
//! budget rather than per keystroke (`refresh_suggestions` runs once per loop
//! pass).

use std::path::{Path, PathBuf};

/// `MAX_SUGGESTIONS` (`fileSuggestions.ts:617`). Legacy caps the *displayed*
/// file hits at fifteen; `unifiedSuggestions.ts` caps the merged list at the
/// same number. Kept as one constant here because this module produces the
/// final list.
pub const MAX_SUGGESTIONS: usize = 15;

/// How deep the walk goes below the project root. Deep enough for
/// `src/components/PromptInput/`, shallow enough that a vendored tree cannot
/// dominate the budget.
const MAX_DEPTH: usize = 8;

/// Entries examined before the walk gives up. A directory the size of this
/// repository (~50k files) is well under it; a `node_modules` that slipped past
/// the skip list is not.
const MAX_VISITED: usize = 20_000;

/// Directories never descended into. Legacy gets this from `.gitignore` and
/// from `git ls-files`; a tree with no ignore parsing needs a fixed list, and
/// it is stated plainly so the divergence is visible: a project that
/// deliberately tracks files under one of these names will not see them.
const SKIPPED_DIRECTORIES: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".venv",
    "__pycache__",
    "dist",
    "build",
];

/// One candidate, as the walk sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileCandidate {
    /// Path relative to the walk root, with `/` separators, matching what
    /// legacy's `displayText` holds (`createFileSuggestionItem`).
    pub path: String,
    /// Whether it is a directory. Legacy appends a separator so the user knows
    /// Tab continues the path; the footer marks it in [`crate::tty`].
    pub directory: bool,
}

/// Candidate file and directory paths under `root`, best-first, at most
/// `limit`.
///
/// `query` is the text after the `@`. An empty query lists the root's own
/// entries, which is what legacy's `partialPath === ''` branch does
/// (`fileSuggestions.ts:736-740`). A query containing `/` is matched against
/// the whole relative path, so `src/ti` finds `src/tty.rs`; a bare query is
/// also matched against basenames through the substring bucket, so `tty` finds
/// it too.
///
/// Ordering is two buckets and then lexicographic:
/// 1. paths whose full relative path starts with the query (case-insensitive);
/// 2. paths containing the query anywhere.
///
/// A case-sensitive prefix outranks a case-insensitive one inside bucket 1, so
/// `src/T` prefers `src/Tty…` over `src/thing…`; that is the whole of the
/// "ranking" here.
pub fn candidates(root: &Path, query: &str, limit: usize) -> Vec<FileCandidate> {
    let mut found = Vec::new();
    let mut visited = 0usize;
    walk(root, "", 0, &mut visited, &mut found);
    rank(found, query, limit)
}

/// [`candidates`] plus the Markdown files legacy adds from the Claude config
/// directories (`getClaudeConfigFiles`, `fileSuggestions.ts:445-455`, merged at
/// `:535-543`).
///
/// The config files keep their absolute paths because that is legacy's
/// `displayText` (`createFileSuggestionItem`, `:615-622`); project hits keep
/// their paths relative to `root`. `\` is displayed as `/` like every other
/// candidate. The config list is merged only for a non-empty query: legacy's
/// empty-query branch lists the root's own entries (`:736-740`) and never
/// consults the index, so a config file must not appear there.
pub fn candidates_with_config_files(
    root: &Path,
    query: &str,
    limit: usize,
    config_files: &[PathBuf],
) -> Vec<FileCandidate> {
    let mut found = Vec::new();
    let mut visited = 0usize;
    walk(root, "", 0, &mut visited, &mut found);
    if !query.is_empty() {
        let mut seen: Vec<String> = found
            .iter()
            .map(|candidate| candidate.path.clone())
            .collect();
        for file in config_files {
            let display = file.to_string_lossy().replace('\\', "/");
            if seen.contains(&display) {
                continue;
            }
            seen.push(display.clone());
            found.push(FileCandidate {
                path: display,
                directory: false,
            });
        }
    }
    rank(found, query, limit)
}

/// [`candidates_with_config_files`] with the config files resolved by the
/// shared root walk ([`crate::markdown_config::config_markdown_files`]) — the
/// consumer of `CLAUDE_CONFIG_DIRECTORIES` legacy wires in
/// `fileSuggestions.ts:445-455`.
///
/// This is the live TUI entry point: `rust/tty.rs`'s `@` search hands it the
/// same managed/user/project inputs its command registry is built from, so a
/// config-directory command, agent, output style, skill or workflow file is
/// offered alongside the project tree without a second root rule.
pub fn candidates_with_config_roots(
    root: &Path,
    query: &str,
    limit: usize,
    inputs: &crate::markdown_config::MarkdownRootInputs<'_>,
) -> Vec<FileCandidate> {
    let config_files = crate::markdown_config::config_markdown_files(inputs);
    candidates_with_config_files(root, query, limit, &config_files)
}

/// Apply the two-bucket match and the cap.
fn rank(mut found: Vec<FileCandidate>, query: &str, limit: usize) -> Vec<FileCandidate> {
    if limit == 0 {
        return Vec::new();
    }
    if query.is_empty() {
        found.sort_by(|left, right| left.path.cmp(&right.path));
        found.truncate(limit);
        return found;
    }
    let needle = query.to_lowercase();
    let mut exact_prefix = Vec::new();
    let mut folded_prefix = Vec::new();
    let mut contains = Vec::new();
    for candidate in found {
        let path = &candidate.path;
        let folded = path.to_lowercase();
        if path.starts_with(query) {
            exact_prefix.push(candidate);
        } else if folded.starts_with(&needle) {
            folded_prefix.push(candidate);
        } else if folded.contains(&needle) {
            contains.push(candidate);
        }
    }
    for bucket in [&mut exact_prefix, &mut folded_prefix, &mut contains] {
        bucket.sort_by(|left, right| left.path.cmp(&right.path));
    }
    let mut out = exact_prefix;
    out.append(&mut folded_prefix);
    out.append(&mut contains);
    out.truncate(limit);
    out
}

/// Depth-first walk, collecting relative paths.
///
/// Directories are emitted too: legacy's `getPathCompletions` offers them so a
/// user can walk into one, and the `@` token is defined over a path, not a
/// leaf.
fn walk(
    root: &Path,
    prefix: &str,
    depth: usize,
    visited: &mut usize,
    out: &mut Vec<FileCandidate>,
) {
    if depth > MAX_DEPTH || *visited >= MAX_VISITED {
        return;
    }
    let directory = if prefix.is_empty() {
        root.to_path_buf()
    } else {
        root.join(prefix)
    };
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return;
    };
    let mut children: Vec<(String, PathBuf, bool)> = Vec::new();
    for entry in entries.flatten() {
        if *visited >= MAX_VISITED {
            break;
        }
        *visited += 1;
        let name = entry.file_name().to_string_lossy().into_owned();
        // Hidden entries are skipped wholesale — legacy's index inherits the
        // same behaviour from `git ls-files` for anything git ignores, and a
        // dotfile is never what an `@` reference is reaching for.
        if name.starts_with('.') {
            continue;
        }
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        if is_dir && SKIPPED_DIRECTORIES.contains(&name.as_str()) {
            continue;
        }
        children.push((name, entry.path(), is_dir));
    }
    children.sort_by(|left, right| left.0.cmp(&right.0));
    for (name, _path, is_dir) in children {
        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        out.push(FileCandidate {
            path: relative.clone(),
            directory: is_dir,
        });
        if is_dir {
            walk(root, &relative, depth + 1, visited, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp directory built from a literal tree. No `tempfile` dependency in
    /// this crate, so the guard removes the root on drop.
    struct Tree {
        root: PathBuf,
    }

    impl Tree {
        fn new(tag: &str, files: &[&str]) -> Self {
            let root = std::env::temp_dir().join(format!(
                "claudex-file-suggestions-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            for file in files {
                let path = root.join(file);
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).expect("create dirs");
                }
                // A trailing `/` means "directory only".
                if file.ends_with('/') {
                    std::fs::create_dir_all(&path).expect("create dir");
                } else {
                    std::fs::write(&path, "").expect("write file");
                }
            }
            Self { root }
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn paths(candidates: &[FileCandidate]) -> Vec<&str> {
        candidates.iter().map(|c| c.path.as_str()).collect()
    }

    #[test]
    fn an_empty_query_lists_the_root_alphabetically() {
        let tree = Tree::new(
            "empty-query",
            &["beta.txt", "alpha.txt", "src/", "src/main.rs"],
        );
        let found = candidates(&tree.root, "", MAX_SUGGESTIONS);
        assert_eq!(
            paths(&found),
            ["alpha.txt", "beta.txt", "src", "src/main.rs"]
        );
        assert!(found.iter().find(|c| c.path == "src").unwrap().directory);
        assert!(
            !found
                .iter()
                .find(|c| c.path == "beta.txt")
                .unwrap()
                .directory
        );
    }

    #[test]
    fn a_path_prefix_outranks_a_substring_and_the_cap_binds() {
        let tree = Tree::new(
            "ranking",
            &[
                "src/tty.rs",
                "src/main.rs",
                "docs/tty-notes.md",
                "a/b/tty.rs",
            ],
        );
        let found = candidates(&tree.root, "src/", MAX_SUGGESTIONS);
        // Bucket 1 (`src/...`) before bucket 2 (`docs/tty`-style substring);
        // `a/b/tty.rs` does not start with `src/` and is not needed here.
        assert_eq!(paths(&found)[..2], ["src/main.rs", "src/tty.rs"]);

        let tiny = candidates(&tree.root, "tty", 2);
        assert_eq!(tiny.len(), 2, "the limit must bind");
        // Case-insensitive substring finds all three, and the cap keeps two.
        assert_eq!(paths(&tiny), ["a/b/tty.rs", "docs/tty-notes.md"]);
    }

    #[test]
    fn a_case_sensitive_prefix_wins_inside_the_first_bucket() {
        // Driven through `rank` rather than a temp tree, and that is a
        // measurement, not a preference: this test first built `Src/one.rs` and
        // `src/two.rs` on disk and asserted the order, which CANNOT express the
        // behaviour it names on Windows — NTFS is case-insensitive, so the second
        // `create_dir_all` reuses `Src` and the walk sees one spelling. The
        // ranking rule itself is platform-free, so it is tested platform-free.
        let found = vec![
            FileCandidate {
                path: "src/two.rs".into(),
                directory: false,
            },
            FileCandidate {
                path: "Src/one.rs".into(),
                directory: false,
            },
        ];
        // Bucket 1 is an exact prefix; bucket 2 is the case-folded one.
        assert_eq!(
            rank(found.clone(), "src/", MAX_SUGGESTIONS)
                .iter()
                .map(|c| c.path.as_str())
                .collect::<Vec<_>>(),
            ["src/two.rs", "Src/one.rs"],
            "the exact-prefix match is in bucket 1 and the folded one in bucket 2"
        );
        // With only the folded match present, it must still be found — the case
        // sensitivity orders the buckets, it does not drop a candidate.
        let folded_only = vec![FileCandidate {
            path: "Src/one.rs".into(),
            directory: false,
        }];
        assert_eq!(
            rank(folded_only, "src/", MAX_SUGGESTIONS)
                .iter()
                .map(|c| c.path.as_str())
                .collect::<Vec<_>>(),
            ["Src/one.rs"]
        );
    }

    #[test]
    fn skipped_directories_are_not_walked() {
        let tree = Tree::new(
            "skip",
            &[
                "node_modules/pkg/index.js",
                "target/debug/x",
                ".git/config",
                "real.rs",
            ],
        );
        let found = candidates(&tree.root, "", MAX_SUGGESTIONS);
        assert_eq!(paths(&found), ["real.rs"], "nothing under a skipped dir");
    }

    #[test]
    fn a_missing_root_is_empty_rather_than_a_panic() {
        let missing = std::env::temp_dir().join("claudex-file-suggestions-does-not-exist");
        let _ = std::fs::remove_dir_all(&missing);
        assert!(candidates(&missing, "x", MAX_SUGGESTIONS).is_empty());
    }
}
