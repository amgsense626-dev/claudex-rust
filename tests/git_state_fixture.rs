//! Real-repository fixture for `src/utils/git.ts` (lanes r141 `gitstate` and
//! r142 `gitfollow`).
//!
//! Every test here builds a genuine temporary repository with `git init`,
//! commits real files, and — where tracking or issue capture is under test —
//! pushes to a real `file://` bare remote. No git output is synthesized: the
//! assertions compare [`git_state`] against `git rev-parse` / `git diff`
//! executed by the fixture itself.
//!
//! ## Mounting
//!
//! `Cargo.toml` declares a `[[bin]]` and no `[lib]`, so this target cannot
//! `use codeness::git_state`. It mounts the SAME translation unit the binary
//! compiles (`rust/git_state.rs`), the convention of
//! `tests/trusted_device_lane_r85.rs` and `tests/api_stream_lane_r80.rs`.
//! `git_state.rs` is self-contained except for the canonical
//! `normalizeGitRemoteUrl` twin in `rust/settings_sync.rs:950`; the shim below
//! is a structural copy of that function, needed only because the bin crate is
//! not importable. Every hash assertion in this file is computed from the
//! normalized string with `sha2`, not from the shim's return value alone.
//!
//! ## Isolation
//!
//! Commits use environment-provided author/committer identity and a per-repo
//! `user.*`/`core.autocrlf=false` config, so a host global config cannot turn
//! a commit into a signing prompt or rewrite line endings. `GIT_TERMINAL_PROMPT=0`
//! keeps any accidental network path from blocking.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use sha2::{Digest, Sha256};

#[path = "../rust/git_state.rs"]
mod git_state;

/// Structural copy of `rust/settings_sync.rs:950-1007`
/// (`normalizeGitRemoteUrl`, `src/utils/git.ts:283-327`), mounted because the
/// binary crate exposes no library target. Production always calls the real
/// `settings_sync` function.
mod settings_sync {
    pub fn normalize_git_remote_url(url: &str) -> Option<String> {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(rest) = trimmed.strip_prefix("git@")
            && let Some((host, path)) = rest.split_once(':')
        {
            let path = path.strip_suffix(".git").unwrap_or(path);
            return Some(format!("{host}/{path}").to_ascii_lowercase());
        }
        for scheme in ["https://", "http://", "ssh://"] {
            if let Some(rest) = trimmed.strip_prefix(scheme) {
                let (authority, path) = rest.split_once('/')?;
                let host = authority.rsplit('@').next().unwrap_or(authority);
                let path = path.strip_suffix(".git").unwrap_or(path);
                let hostname = if let Some(end) = host.find("]:") {
                    &host[..end + 1]
                } else if host.starts_with('[') {
                    host
                } else {
                    host.split(':').next().unwrap_or(host)
                };
                let local_host = matches!(hostname, "127.0.0.1" | "localhost" | "[::1]");
                if local_host && let Some(proxy_path) = path.strip_prefix("git/") {
                    let segments: Vec<&str> = proxy_path.split('/').collect();
                    if segments.len() >= 3 && segments[0].contains('.') {
                        return Some(proxy_path.to_ascii_lowercase());
                    }
                    if segments.len() == 2 {
                        return Some(format!("github.com/{proxy_path}").to_ascii_lowercase());
                    }
                }
                return Some(format!("{host}/{path}").to_ascii_lowercase());
            }
        }
        None
    }
}

use git_state::{
    GitFileStatus, GitRepoState, PreservedGitState, dir_is_in_git_repo, find_canonical_git_root,
    find_git_root, find_remote_base, get_branch, get_changed_files, get_default_branch,
    get_file_status, get_git_dir, get_git_state, get_github_repo, get_head, get_is_clean,
    get_is_git, get_is_head_on_remote, get_remote_url, get_repo_remote_hash, get_worktree_count,
    git_exe, has_unpushed_commits, is_at_git_root, preserve_git_state_for_issue,
    stash_to_clean_state,
};

// ---------------------------------------------------------------------------
// Fixture helpers — real git, real repositories
// ---------------------------------------------------------------------------

fn git(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
        .args(args)
        .output()
        .expect("git must be available on PATH")
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let output = git(dir, args);
    assert!(
        output.status.success(),
        "git {args:?} failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn git_raw(dir: &Path, args: &[&str]) -> String {
    let output = git(dir, args);
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn configure(dir: &Path) {
    git_ok(dir, &["config", "user.name", "Fixture"]);
    git_ok(dir, &["config", "user.email", "fixture@example.com"]);
    git_ok(dir, &["config", "core.autocrlf", "false"]);
    git_ok(dir, &["config", "commit.gpgsign", "false"]);
}

fn scratch() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("gitstate-")
        .tempdir()
        .expect("temp dir")
}

fn init_repo() -> tempfile::TempDir {
    let dir = scratch();
    git_ok(dir.path(), &["init", "-b", "main", "--quiet"]);
    configure(dir.path());
    dir
}

fn init_bare() -> tempfile::TempDir {
    let dir = scratch();
    git_ok(dir.path(), &["init", "--bare", "-b", "main", "--quiet"]);
    dir
}

fn commit_file(dir: &Path, name: &str, content: &str, message: &str) -> String {
    fs::write(dir.join(name), content).expect("write fixture file");
    git_ok(dir, &["add", "--", name]);
    git_ok(dir, &["commit", "--quiet", "-m", message]);
    git_ok(dir, &["rev-parse", "HEAD"])
}

fn file_url(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    if text.starts_with('/') {
        format!("file://{text}")
    } else {
        format!("file:///{text}")
    }
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("fixture path is UTF-8")
}

fn short_sha256(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex[..16].to_owned()
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).expect("canonicalize fixture path")
}

// ---------------------------------------------------------------------------
// Non-repository defaults
// ---------------------------------------------------------------------------

#[test]
fn outside_a_repository_every_reader_uses_the_legacy_defaults() {
    let outside = scratch();
    let cwd = outside.path();
    // Precondition: the host TMP is not itself inside a repository.
    assert!(!get_is_git(cwd));

    assert_eq!(get_git_dir(cwd), None);
    assert_eq!(get_head(cwd), "");
    assert_eq!(get_branch(cwd), "HEAD");
    assert_eq!(get_default_branch(cwd), "main");
    assert_eq!(get_remote_url(cwd), None);
    assert_eq!(get_repo_remote_hash(cwd), None);
    assert_eq!(get_github_repo(cwd), None);
    assert!(!get_is_head_on_remote(cwd));
    assert!(!has_unpushed_commits(cwd));
    // `src/utils/git.ts:356-367` ignores the exit code: failed status = clean.
    assert!(get_is_clean(cwd, false));
    assert_eq!(get_file_status(cwd), GitFileStatus::default());
    assert_eq!(get_worktree_count(cwd), 0);
    assert_eq!(find_remote_base(cwd), None);
    assert!(!stash_to_clean_state(cwd, Some("no repository")));
    assert_eq!(preserve_git_state_for_issue(cwd), None);

    assert_eq!(
        get_git_state(cwd),
        Some(GitRepoState {
            commit_hash: String::new(),
            branch_name: "HEAD".to_owned(),
            remote_url: None,
            is_head_on_remote: false,
            is_clean: true,
            worktree_count: 0,
        })
    );
}

// ---------------------------------------------------------------------------
// Clean / dirty / detached / unborn
// ---------------------------------------------------------------------------

#[test]
fn clean_repository_exposes_head_branch_and_state() {
    let repo = init_repo();
    let cwd = repo.path();
    let head = commit_file(cwd, "tracked.txt", "one\n", "initial");

    assert!(get_is_git(cwd));
    assert_eq!(
        canonical(&get_git_dir(cwd).unwrap()),
        canonical(&cwd.join(".git"))
    );
    assert_eq!(get_head(cwd), head);
    assert_eq!(get_branch(cwd), "main");
    assert_eq!(get_default_branch(cwd), "main");
    assert_eq!(get_remote_url(cwd), None);
    assert_eq!(get_repo_remote_hash(cwd), None);
    assert_eq!(get_github_repo(cwd), None);
    assert!(!get_is_head_on_remote(cwd));
    assert!(!has_unpushed_commits(cwd));
    assert!(get_is_clean(cwd, false));
    assert!(get_is_clean(cwd, true));
    assert_eq!(get_file_status(cwd), GitFileStatus::default());
    assert_eq!(get_worktree_count(cwd), 1);
    assert_eq!(find_remote_base(cwd), None);

    assert_eq!(
        get_git_state(cwd),
        Some(GitRepoState {
            commit_hash: head.clone(),
            branch_name: "main".to_owned(),
            remote_url: None,
            is_head_on_remote: false,
            is_clean: true,
            worktree_count: 1,
        })
    );

    // Clean tree: `git stash push` exits 0, so legacy reports success.
    assert!(stash_to_clean_state(cwd, None));
    assert_eq!(get_file_status(cwd), GitFileStatus::default());

    // No remote: HEAD-only issue mode nulls the remote/head/branch fields.
    assert_eq!(
        preserve_git_state_for_issue(cwd),
        Some(PreservedGitState {
            remote_base_sha: None,
            remote_base: None,
            patch: String::new(),
            untracked_files: Vec::new(),
            format_patch: None,
            head_sha: None,
            branch_name: None,
        })
    );
}

#[test]
fn dirty_status_separates_tracked_and_untracked_and_honours_uno() {
    let repo = init_repo();
    let cwd = repo.path();
    commit_file(cwd, "tracked.txt", "one\n", "initial");

    fs::write(cwd.join("tracked.txt"), "two\n").unwrap();
    fs::write(cwd.join("new.txt"), "hello\n").unwrap();

    assert!(!get_is_clean(cwd, false));
    // `-uno` hides untracked files but not a modified tracked file.
    assert!(!get_is_clean(cwd, true));

    let status = get_file_status(cwd);
    assert_eq!(status.tracked, vec!["tracked.txt".to_owned()]);
    assert_eq!(status.untracked, vec!["new.txt".to_owned()]);

    git_ok(cwd, &["checkout", "--", "tracked.txt"]);
    assert!(!get_is_clean(cwd, false));
    assert!(get_is_clean(cwd, true));
    assert_eq!(
        get_file_status(cwd),
        GitFileStatus {
            tracked: Vec::new(),
            untracked: vec!["new.txt".to_owned()],
        }
    );

    // A staged new file is reported as tracked by the porcelain parser.
    fs::write(cwd.join("staged.txt"), "staged\n").unwrap();
    git_ok(cwd, &["add", "--", "staged.txt"]);
    let status = get_file_status(cwd);
    assert!(status.tracked.contains(&"staged.txt".to_owned()));
    assert_eq!(status.untracked, vec!["new.txt".to_owned()]);
    assert_eq!(get_git_state(cwd).unwrap().is_clean, false);
}

#[test]
fn changed_files_covers_modified_untracked_deleted_and_renamed_paths() {
    let repo = init_repo();
    let cwd = repo.path();
    for name in ["modified.txt", "deleted.txt", "old.txt"] {
        fs::write(cwd.join(name), "one\n").unwrap();
    }
    git_ok(cwd, &["add", "--", "."]);
    git_ok(cwd, &["commit", "--quiet", "-m", "initial"]);

    fs::write(cwd.join("modified.txt"), "two\n").unwrap();
    fs::remove_file(cwd.join("deleted.txt")).unwrap();
    git_ok(cwd, &["mv", "old.txt", "renamed.txt"]);
    fs::write(cwd.join("untracked.txt"), "new\n").unwrap();
    fs::write(cwd.join("untracked two.txt"), "new\n").unwrap();

    let mut changed = get_changed_files(cwd);
    changed.sort();
    // Legacy is `line.trim().split(' ', 2)[1]?.trim()` (`git.ts:376-381`), and
    // JS `split(' ', 2)` truncates the result to two fields — not a
    // split-on-first-space. A staged entry (`R  old -> renamed.txt`) has two
    // status columns plus a space, so its second field is empty; git's quoted
    // spelling for a spaced name (`?? "untracked two.txt"`) puts the second
    // space inside the quotes, so the field is truncated at `"untracked`.
    // Both are exactly what the legacy function returns (verified under node
    // and bun against this porcelain output), so the fixture pins them.
    assert_eq!(
        changed,
        vec![
            "".to_owned(),
            "\"untracked".to_owned(),
            "deleted.txt".to_owned(),
            "modified.txt".to_owned(),
            "untracked.txt".to_owned(),
        ]
    );

    // A clean tree and a directory outside any repository both yield `[]`; the
    // latter is `preserveOutputOnError: false` discarding the failed run.
    git_ok(cwd, &["add", "--all"]);
    git_ok(cwd, &["commit", "--quiet", "-m", "settle"]);
    assert!(get_changed_files(cwd).is_empty());
    let outside = scratch();
    assert!(get_changed_files(outside.path()).is_empty());
}

#[test]
fn detached_head_reports_the_sha_and_the_head_sentinel() {
    let repo = init_repo();
    let cwd = repo.path();
    let head = commit_file(cwd, "tracked.txt", "one\n", "initial");
    git_ok(cwd, &["checkout", "--quiet", "--detach"]);

    assert_eq!(get_branch(cwd), "HEAD");
    assert_eq!(get_head(cwd), head);
    assert_eq!(get_default_branch(cwd), "main");
    assert!(!get_is_head_on_remote(cwd));
    assert!(!has_unpushed_commits(cwd));
    assert_eq!(
        get_git_state(cwd),
        Some(GitRepoState {
            commit_hash: head.clone(),
            branch_name: "HEAD".to_owned(),
            remote_url: None,
            is_head_on_remote: false,
            is_clean: true,
            worktree_count: 1,
        })
    );
    assert_eq!(get_head(cwd).len(), 40);
    assert_eq!(git_ok(cwd, &["rev-parse", "HEAD"]), head);
}

#[test]
fn unborn_branch_names_the_branch_but_has_no_head() {
    let repo = init_repo();
    let cwd = repo.path();

    assert!(get_is_git(cwd));
    assert_eq!(get_branch(cwd), "main");
    assert_eq!(get_head(cwd), "");
    assert_eq!(get_default_branch(cwd), "main");
    assert_eq!(get_worktree_count(cwd), 1);
    assert!(get_is_clean(cwd, false));

    // `git diff HEAD` fails on an unborn branch; legacy keeps empty stdout.
    let state = preserve_git_state_for_issue(cwd).unwrap();
    assert_eq!(state.patch, "");
    assert_eq!(state.head_sha, None);
    assert_eq!(state.branch_name, None);
    assert_eq!(state.remote_base_sha, None);
}

#[test]
fn packed_refs_still_resolve_the_head() {
    let repo = init_repo();
    let cwd = repo.path();
    let head = commit_file(cwd, "tracked.txt", "one\n", "initial");

    git_ok(cwd, &["pack-refs", "--all"]);
    assert!(
        !cwd.join(".git")
            .join("refs")
            .join("heads")
            .join("main")
            .exists(),
        "pack-refs should remove the loose branch ref"
    );

    assert_eq!(get_head(cwd), head);
    assert_eq!(get_branch(cwd), "main");
    assert_eq!(get_git_state(cwd).unwrap().commit_hash, head);
}

// ---------------------------------------------------------------------------
// Remotes and tracking
// ---------------------------------------------------------------------------

#[test]
fn tracking_remote_reports_upstream_unpushed_commits_and_remote_base() {
    let bare = init_bare();
    let url = file_url(bare.path());
    let repo = init_repo();
    let cwd = repo.path();
    commit_file(cwd, "tracked.txt", "one\n", "initial");
    git_ok(cwd, &["remote", "add", "origin", &url]);
    git_ok(cwd, &["push", "--quiet", "-u", "origin", "main"]);

    assert_eq!(get_remote_url(cwd), Some(url.clone()));
    assert!(get_is_head_on_remote(cwd));
    assert!(!has_unpushed_commits(cwd));
    assert_eq!(find_remote_base(cwd), Some("origin/main".to_owned()));
    // A `file://` remote is not one of the URL forms normalizeGitRemoteUrl
    // understands, so the repo hash and GitHub slug are both absent.
    assert_eq!(get_repo_remote_hash(cwd), None);
    assert_eq!(get_github_repo(cwd), None);

    let head = commit_file(cwd, "tracked.txt", "two\n", "second");
    assert!(get_is_head_on_remote(cwd));
    assert!(has_unpushed_commits(cwd));
    assert!(get_is_clean(cwd, false));
    assert_eq!(find_remote_base(cwd), Some("origin/main".to_owned()));

    let state = get_git_state(cwd).unwrap();
    assert_eq!(state.commit_hash, head);
    assert_eq!(state.branch_name, "main");
    assert_eq!(state.remote_url, Some(url));
    assert!(state.is_head_on_remote);
    assert!(state.is_clean);
    assert_eq!(state.worktree_count, 1);

    git_ok(cwd, &["push", "--quiet", "origin", "main"]);
    assert!(!has_unpushed_commits(cwd));
}

#[test]
fn default_branch_prefers_origin_head_then_main_then_master() {
    let symref = init_repo();
    let cwd = symref.path();
    let head = commit_file(cwd, "tracked.txt", "one\n", "initial");
    git_ok(cwd, &["update-ref", "refs/remotes/origin/trunk", &head]);
    git_ok(
        cwd,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/trunk",
        ],
    );
    assert_eq!(get_default_branch(cwd), "trunk");

    let main = init_repo();
    let cwd = main.path();
    let head = commit_file(cwd, "tracked.txt", "one\n", "initial");
    git_ok(cwd, &["update-ref", "refs/remotes/origin/main", &head]);
    assert_eq!(get_default_branch(cwd), "main");

    let master = init_repo();
    let cwd = master.path();
    let head = commit_file(cwd, "tracked.txt", "one\n", "initial");
    git_ok(cwd, &["update-ref", "refs/remotes/origin/master", &head]);
    assert_eq!(get_default_branch(cwd), "master");

    let none = init_repo();
    assert_eq!(get_default_branch(none.path()), "main");
}

#[test]
fn find_remote_base_falls_back_to_remote_head_and_local_refs() {
    // `git remote show origin -- HEAD` path: push without an upstream.
    let bare = init_bare();
    let url = file_url(bare.path());
    let repo = init_repo();
    let cwd = repo.path();
    commit_file(cwd, "tracked.txt", "one\n", "initial");
    git_ok(cwd, &["remote", "add", "origin", &url]);
    git_ok(cwd, &["push", "--quiet", "origin", "main"]);
    git_ok(
        cwd,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    assert!(!get_is_head_on_remote(cwd));
    assert_eq!(find_remote_base(cwd), Some("origin/main".to_owned()));

    // Candidate path: only `origin/staging` exists and there is no remote.
    let candidate = init_repo();
    let cwd = candidate.path();
    let head = commit_file(cwd, "tracked.txt", "one\n", "initial");
    git_ok(cwd, &["update-ref", "refs/remotes/origin/staging", &head]);
    assert_eq!(find_remote_base(cwd), Some("origin/staging".to_owned()));
}

#[test]
fn github_repo_and_remote_hash_use_the_normalized_forms() {
    let repo = init_repo();
    let cwd = repo.path();
    commit_file(cwd, "tracked.txt", "one\n", "initial");

    git_ok(
        cwd,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example/repo.git",
        ],
    );
    assert_eq!(get_github_repo(cwd), Some("example/repo".to_owned()));
    assert_eq!(
        get_repo_remote_hash(cwd),
        Some(short_sha256("github.com/example/repo"))
    );

    git_ok(
        cwd,
        &[
            "remote",
            "set-url",
            "origin",
            "git@github.com:owner/other.git",
        ],
    );
    assert_eq!(get_github_repo(cwd), Some("owner/other".to_owned()));
    assert_eq!(
        get_repo_remote_hash(cwd),
        Some(short_sha256("github.com/owner/other"))
    );

    // A GHE host is hashed but is not a github.com slug.
    git_ok(
        cwd,
        &[
            "remote",
            "set-url",
            "origin",
            "https://ghe.example.com/team/project.git",
        ],
    );
    assert_eq!(get_github_repo(cwd), None);
    assert_eq!(
        get_repo_remote_hash(cwd),
        Some(short_sha256("ghe.example.com/team/project"))
    );

    git_ok(
        cwd,
        &["remote", "set-url", "origin", "https://github.com/one/repo"],
    );
    assert_eq!(get_github_repo(cwd), Some("one/repo".to_owned()));
    assert_eq!(
        get_repo_remote_hash(cwd),
        Some(short_sha256("github.com/one/repo"))
    );
}

// ---------------------------------------------------------------------------
// Worktrees
// ---------------------------------------------------------------------------

#[test]
fn worktrees_are_counted_and_resolve_through_the_pointer_file() {
    let repo = init_repo();
    let main = repo.path();
    commit_file(main, "tracked.txt", "one\n", "initial");
    let worktree_path = scratch();
    let wt = worktree_path.path().join("wt");
    git_ok(
        main,
        &["worktree", "add", "--quiet", path_str(&wt), "-b", "feature"],
    );
    configure(&wt);

    assert_eq!(get_worktree_count(main), 2);
    assert_eq!(get_worktree_count(&wt), 2);
    assert!(get_is_git(&wt));
    assert_eq!(get_branch(&wt), "feature");

    let head = git_ok(&wt, &["rev-parse", "HEAD"]);
    assert_eq!(get_head(&wt), head);
    let git_dir = get_git_dir(&wt).expect("worktree gitdir");
    assert_ne!(canonical(&git_dir), canonical(&main.join(".git")));
    assert!(git_dir.starts_with(main.join(".git").join("worktrees")));

    // Remote config lives in the common dir, not the per-worktree gitdir.
    git_ok(
        main,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example/repo.git",
        ],
    );
    assert_eq!(
        get_remote_url(main),
        Some("https://github.com/example/repo.git".to_owned())
    );
    assert_eq!(
        get_remote_url(&wt),
        Some("https://github.com/example/repo.git".to_owned())
    );
    assert_eq!(get_github_repo(&wt), Some("example/repo".to_owned()));
    assert_eq!(
        get_repo_remote_hash(&wt),
        Some(short_sha256("github.com/example/repo"))
    );
}

// ---------------------------------------------------------------------------
// Root discovery — findGitRoot / findCanonicalGitRoot / isAtGitRoot
// ---------------------------------------------------------------------------

#[test]
fn find_git_root_walks_nested_directories_and_dir_is_in_git_repo_matches() {
    let repo = init_repo();
    let cwd = repo.path();
    commit_file(cwd, "tracked.txt", "one\n", "initial");
    let nested = cwd.join("a/b/c");
    fs::create_dir_all(&nested).unwrap();

    // A real `git init` repository: `findGitRoot` stops at the checkout, not at
    // the filesystem root.
    let root = find_git_root(&nested).expect("nested directory is in a repository");
    assert_eq!(canonical(&root), canonical(cwd));
    assert_eq!(find_git_root(cwd), Some(cwd.to_owned()));
    assert_eq!(
        canonical(&find_canonical_git_root(&nested).expect("regular repo has a canonical root")),
        canonical(cwd)
    );
    assert!(dir_is_in_git_repo(&nested));
    assert!(dir_is_in_git_repo(cwd));

    let outside = scratch();
    assert_eq!(find_git_root(outside.path()), None);
    assert_eq!(find_canonical_git_root(outside.path()), None);
    assert!(!dir_is_in_git_repo(outside.path()));
    assert!(!is_at_git_root(outside.path()));

    assert!(is_at_git_root(cwd));
    assert!(!is_at_git_root(&nested));
    // `path.resolve` normalization makes `<root>/a/..` the root again.
    assert!(is_at_git_root(&cwd.join("a/..")));
}

#[test]
fn canonical_root_resolves_a_linked_worktree_to_the_main_repository() {
    let repo = init_repo();
    let main = repo.path();
    commit_file(main, "tracked.txt", "one\n", "initial");
    let holder = scratch();
    let wt = holder.path().join("wt");
    git_ok(
        main,
        &["worktree", "add", "--quiet", path_str(&wt), "-b", "feature"],
    );
    configure(&wt);
    let nested = wt.join("deep/inside");
    fs::create_dir_all(&nested).unwrap();

    // `findGitRoot` stops at the worktree checkout, where the `.git` file lives.
    assert_eq!(canonical(&find_git_root(&wt).unwrap()), canonical(&wt));
    assert_eq!(canonical(&find_git_root(&nested).unwrap()), canonical(&wt));
    assert!(is_at_git_root(&wt));
    assert!(!is_at_git_root(&nested));

    // `findCanonicalGitRoot` follows `.git` → `gitdir:` → `commondir` back to
    // the main working tree, so every worktree shares one identity.
    assert_eq!(
        canonical(&find_canonical_git_root(&wt).unwrap()),
        canonical(main)
    );
    assert_eq!(
        canonical(&find_canonical_git_root(&nested).unwrap()),
        canonical(main)
    );
    assert_eq!(
        canonical(&find_canonical_git_root(main).unwrap()),
        canonical(main)
    );
    assert_eq!(find_canonical_git_root(&wt), find_canonical_git_root(main));
}

#[test]
fn canonical_root_delegation_covers_regular_linked_and_submodule_starts() {
    let repo = init_repo();
    let main = repo.path();
    commit_file(main, "tracked.txt", "one\n", "initial");

    // Regular checkout: both helpers agree on the root for a nested start, so
    // a delegating owner keeps the same answer it had from its private copy.
    let regular_nested = main.join("plain/nested");
    fs::create_dir_all(&regular_nested).unwrap();
    assert_eq!(
        canonical(&find_git_root(&regular_nested).unwrap()),
        canonical(main)
    );
    assert_eq!(
        canonical(&find_canonical_git_root(&regular_nested).unwrap()),
        canonical(main)
    );

    // Linked worktree: `find_git_root` stops at the checkout while the
    // canonical delegate resolves to the main working tree.
    let holder = scratch();
    let wt = holder.path().join("wt");
    git_ok(
        main,
        &["worktree", "add", "--quiet", path_str(&wt), "-b", "feature"],
    );
    let linked_nested = wt.join("deep");
    fs::create_dir_all(&linked_nested).unwrap();
    assert_eq!(
        canonical(&find_git_root(&linked_nested).unwrap()),
        canonical(&wt)
    );
    assert_eq!(
        canonical(&find_canonical_git_root(&linked_nested).unwrap()),
        canonical(main)
    );

    // Submodule shape: `.git` is a file but there is no `commondir`, so the
    // delegate keeps the checkout instead of climbing to the superproject.
    let sub = holder.path().join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(
        sub.join(".git"),
        format!("gitdir: {}", main.join(".git").display()),
    )
    .unwrap();
    assert_eq!(find_canonical_git_root(&sub), Some(sub.clone()));
}

#[test]
fn canonical_root_rejects_impostor_worktrees_and_submodule_pointers() {
    let repo = init_repo();
    let main = repo.path();
    commit_file(main, "tracked.txt", "one\n", "initial");
    let holder = scratch();
    let wt = holder.path().join("wt");
    git_ok(
        main,
        &["worktree", "add", "--quiet", path_str(&wt), "-b", "feature"],
    );

    // Reuse the legitimate pointer from a different checkout: the parent
    // `worktrees/` check passes, but the backlink names the real worktree, so
    // the impostor falls back to itself (`src/utils/git.ts:156-170`).
    let evil = holder.path().join("evil");
    fs::create_dir_all(&evil).unwrap();
    fs::write(
        evil.join(".git"),
        fs::read_to_string(wt.join(".git")).unwrap(),
    )
    .unwrap();
    assert_eq!(find_canonical_git_root(&evil), Some(evil.clone()));

    // A hand-made `gitdir:` that is not under `<commonDir>/worktrees/` is also
    // rejected before any backlink is read.
    let fake_git = holder.path().join("fake.git");
    fs::create_dir_all(&fake_git).unwrap();
    fs::write(fake_git.join("commondir"), ".").unwrap();
    fs::write(evil.join(".git"), format!("gitdir: {}", fake_git.display())).unwrap();
    assert_eq!(find_canonical_git_root(&evil), Some(evil.clone()));

    // Submodule shape: `.git` is a file but there is no `commondir`; legacy
    // keeps the submodule root because it is a separate repository.
    let sub = holder.path().join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(
        sub.join(".git"),
        format!("gitdir: {}", main.join(".git").display()),
    )
    .unwrap();
    assert_eq!(find_canonical_git_root(&sub), Some(sub.clone()));
}

#[test]
fn bare_repository_worktree_uses_the_common_dir_as_its_identity() {
    let bare = init_bare();
    let bare_path = bare.path();
    let source = init_repo();
    let source_path = source.path();
    commit_file(source_path, "tracked.txt", "one\n", "initial");
    git_ok(
        source_path,
        &["remote", "add", "origin", &file_url(bare_path)],
    );
    git_ok(source_path, &["push", "--quiet", "origin", "main"]);

    let holder = scratch();
    let wt = holder.path().join("bare-wt");
    git_ok(
        bare_path,
        &[
            "worktree",
            "add",
            "--quiet",
            path_str(&wt),
            "-b",
            "feature",
            "main",
        ],
    );
    assert!(dir_is_in_git_repo(&wt));

    // A bare repo has no working directory: the common dir itself is the
    // stable identity (`anthropics/claude-code#27994`).
    let expected = canonical(bare_path);
    assert_eq!(canonical(&find_canonical_git_root(&wt).unwrap()), expected);
    assert_eq!(canonical(&find_git_root(&wt).unwrap()), canonical(&wt));
    assert_eq!(
        canonical(&find_canonical_git_root(&wt.join("deep")).expect("nested in worktree")),
        expected
    );

    // The bare repo itself has no `.git` entry, so `findGitRoot` ignores it.
    assert_eq!(find_git_root(bare_path), None);
    assert!(!is_at_git_root(bare_path));
}

#[test]
fn git_exe_resolves_the_real_git_from_path() {
    let resolved = git_exe();
    assert!(!resolved.is_empty());

    // Compare against the fixture's own PATH lookup — no mocked resolution.
    let probe = Command::new(if cfg!(windows) { "where.exe" } else { "which" })
        .arg("git")
        .output();
    match probe {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let expected = stdout.trim().lines().next().unwrap_or_default().trim();
            assert_eq!(resolved, expected);
        }
        _ => assert_eq!(resolved, "git"),
    }

    // The resolved program is executable and is a real git.
    let version = Command::new(resolved)
        .arg("--version")
        .output()
        .expect("resolved git must spawn");
    assert!(
        version.status.success(),
        "{} --version failed: {}",
        resolved,
        String::from_utf8_lossy(&version.stderr)
    );
    let text = String::from_utf8_lossy(&version.stdout);
    assert!(text.starts_with("git version "), "{text}");
}

// ---------------------------------------------------------------------------
// Stash
// ---------------------------------------------------------------------------

#[test]
fn stash_to_clean_state_stages_untracked_and_restores_a_clean_tree() {
    let repo = init_repo();
    let cwd = repo.path();
    commit_file(cwd, "tracked.txt", "one\n", "initial");
    fs::write(cwd.join("tracked.txt"), "modified\n").unwrap();
    fs::write(cwd.join("untracked.txt"), "keep me\n").unwrap();

    assert!(stash_to_clean_state(cwd, Some("fixture stash")));
    assert!(get_is_clean(cwd, false));
    assert_eq!(get_file_status(cwd), GitFileStatus::default());
    let stash_list = git_ok(cwd, &["stash", "list"]);
    assert!(stash_list.contains("fixture stash"), "{stash_list}");

    git_ok(cwd, &["stash", "pop", "--quiet"]);
    assert_eq!(
        fs::read_to_string(cwd.join("untracked.txt")).unwrap(),
        "keep me\n"
    );
    assert_eq!(
        fs::read_to_string(cwd.join("tracked.txt")).unwrap(),
        "modified\n"
    );
    assert!(!get_is_clean(cwd, false));

    // The default message is the legacy ISO timestamp form.
    assert!(stash_to_clean_state(cwd, None));
    let stash_list = git_ok(cwd, &["stash", "list"]);
    let latest = stash_list.lines().next().unwrap_or_default();
    assert!(
        latest.contains("Claude Code auto-stash - "),
        "unexpected default stash message: {latest}"
    );
    assert!(
        latest.ends_with('Z'),
        "expected an ISO-8601 UTC timestamp: {latest}"
    );
}

#[test]
fn stash_stages_untracked_paths_that_look_like_git_options() {
    let repo = init_repo();
    let cwd = repo.path();
    commit_file(cwd, "tracked.txt", "one\n", "initial");
    fs::write(cwd.join("tracked.txt"), "modified\n").unwrap();
    let hostile = ["--force", "-rf", "untracked two.txt"];
    for name in hostile {
        fs::write(cwd.join(name), format!("{name}\n")).unwrap();
    }

    // The legacy porcelain parser quotes a spaced name and hands `--force` to
    // `git add` as an option; the hardened path uses NUL-separated `ls-files`
    // plus `--`, so every name is staged literally.
    assert!(stash_to_clean_state(cwd, Some("hostile names")));
    assert!(get_is_clean(cwd, false), "the tree must be stashed clean");

    git_ok(cwd, &["stash", "pop", "--quiet"]);
    for name in hostile {
        assert_eq!(
            fs::read_to_string(cwd.join(name)).unwrap(),
            format!("{name}\n"),
            "{name} must round-trip through the stash"
        );
    }
    assert_eq!(
        fs::read_to_string(cwd.join("tracked.txt")).unwrap(),
        "modified\n"
    );
}

// ---------------------------------------------------------------------------
// Issue preservation
// ---------------------------------------------------------------------------

#[test]
fn preserve_git_state_captures_remote_base_patch_untracked_and_format_patch() {
    let bare = init_bare();
    let url = file_url(bare.path());
    let repo = init_repo();
    let cwd = repo.path();
    let base = commit_file(cwd, "tracked.txt", "base\n", "base commit");
    git_ok(cwd, &["remote", "add", "origin", &url]);
    git_ok(cwd, &["push", "--quiet", "-u", "origin", "main"]);

    fs::write(cwd.join("tracked.txt"), "feature\n").unwrap();
    git_ok(cwd, &["commit", "--quiet", "-am", "feature commit"]);
    let head = git_ok(cwd, &["rev-parse", "HEAD"]);
    fs::write(cwd.join("tracked.txt"), "working\n").unwrap();

    fs::write(cwd.join("empty.txt"), "").unwrap();
    fs::write(cwd.join("notes.txt"), "hello notes\n").unwrap();
    fs::write(cwd.join("large.txt"), "x".repeat(70 * 1024)).unwrap();
    fs::write(cwd.join("image.png"), [0x89, b'P', b'N', b'G', 0, 1]).unwrap();
    fs::write(cwd.join("nul.txt"), b"abc\0def").unwrap();

    let state = preserve_git_state_for_issue(cwd).expect("git repository");
    let merge_base = git_ok(cwd, &["merge-base", "HEAD", "origin/main"]);
    assert_eq!(state.remote_base_sha, Some(merge_base.clone()));
    assert_eq!(state.remote_base, Some("origin/main".to_owned()));
    assert!(state.patch.contains("working"), "{}", state.patch);
    // `git diff <merge-base>` compares endpoints: the base blob is removed and
    // the working-tree blob added; the intermediate commit is only in
    // `format_patch`.
    assert!(state.patch.contains("-base"), "{}", state.patch);
    assert!(!state.patch.contains("feature"), "{}", state.patch);

    let paths: Vec<&str> = state
        .untracked_files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert_eq!(paths, vec!["empty.txt", "large.txt", "notes.txt"]);
    assert_eq!(state.untracked_files[0].content, "");
    assert_eq!(state.untracked_files[1].content.len(), 70 * 1024);
    assert_eq!(state.untracked_files[2].content, "hello notes\n");

    let format_patch = state.format_patch.expect("format-patch output");
    assert!(
        format_patch.contains("Subject: [PATCH] feature commit"),
        "{format_patch}"
    );
    assert_eq!(state.head_sha, Some(head.clone()));
    assert_eq!(state.branch_name, Some("main".to_owned()));
    assert_ne!(base, head);
}

#[test]
fn preserve_git_state_without_a_remote_uses_head_only_mode() {
    let repo = init_repo();
    let cwd = repo.path();
    commit_file(cwd, "tracked.txt", "committed\n", "initial");
    fs::write(cwd.join("tracked.txt"), "working\n").unwrap();
    fs::write(cwd.join("notes.txt"), "hello\n").unwrap();

    let state = preserve_git_state_for_issue(cwd).expect("git repository");
    assert_eq!(state.remote_base_sha, None);
    assert_eq!(state.remote_base, None);
    assert_eq!(state.format_patch, None);
    assert_eq!(state.head_sha, None);
    assert_eq!(state.branch_name, None);
    assert_eq!(state.patch, git_raw(cwd, &["diff", "HEAD"]));
    assert_eq!(state.untracked_files.len(), 1);
    assert_eq!(state.untracked_files[0].path, "notes.txt");
    assert_eq!(state.untracked_files[0].content, "hello\n");
}

#[test]
fn shallow_clone_uses_head_only_mode() {
    let origin = init_repo();
    let origin_path = origin.path();
    commit_file(origin_path, "tracked.txt", "one\n", "first");
    commit_file(origin_path, "tracked.txt", "two\n", "second");

    let holder = scratch();
    let clone_path = holder.path().join("clone");
    let clone = git(
        holder.path(),
        &[
            "-c",
            "core.autocrlf=false",
            "clone",
            "--quiet",
            "--depth",
            "1",
            &file_url(origin_path),
            path_str(&clone_path),
        ],
    );
    assert!(
        clone.status.success(),
        "shallow clone failed: {}",
        String::from_utf8_lossy(&clone.stderr)
    );
    assert!(clone_path.join(".git").join("shallow").exists());

    assert!(get_is_git(&clone_path));
    assert!(get_is_head_on_remote(&clone_path));
    assert_eq!(get_branch(&clone_path), "main");

    let state = preserve_git_state_for_issue(&clone_path).expect("shallow clone is git");
    assert_eq!(state.remote_base_sha, None);
    assert_eq!(state.remote_base, None);
    assert_eq!(state.format_patch, None);
    assert_eq!(state.head_sha, None);
    assert_eq!(state.branch_name, None);
    assert_eq!(state.patch, git_raw(&clone_path, &["diff", "HEAD"]));
    assert!(state.untracked_files.is_empty());
}
