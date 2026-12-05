//! Self-test for the shared test root (`tests/support`, backed by
//! `rust/test_support.rs`).
//!
//! This is the executable statement of the two properties the helper promises —
//! and it is the witness that the trap is closed:
//!
//! 1. **Writable for a spawned child**: `root()` is a directory a `git` child
//!    process can `init`, commit, and `git bundle create` inside, without the
//!    `EACCES` / `bundle.lock: Permission denied` this host's `%TEMP%` produced.
//! 2. **Outside any git repository**: neither `root()` nor any scratch dir it
//!    hands out has a `.git` on its ancestor chain, so `find_git_root` /
//!    `is_git_repository` resolve to `None` / `false` for it — the premise the
//!    `bare` half of `teleport::tests::find_git_root_walks_up_to_git_dir_or_file`
//!    and `skills`' not-a-repo assertion depend on.
//!
//! If either property stops holding, this test fails loudly rather than letting
//! a fixture quietly measure the wrong thing.

mod support;

use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
}

#[test]
fn the_shared_root_is_writable_for_a_git_child_and_outside_every_repo() {
    let root = support::root();

    // (1) no `.git` on the ancestor chain of the root or of a scratch dir.
    assert!(
        !support::inside_git_repository(&root).unwrap(),
        "the shared root {root:?} is inside a git repository"
    );
    let scratch_dir = support::tempdir();
    let scratch = scratch_dir.path();
    assert!(
        !support::inside_git_repository(scratch).unwrap(),
        "a scratch dir {scratch:?} is inside a git repository"
    );
    assert_eq!(scratch.parent(), Some(root.as_path()));

    // (2) a real git child can write a bundle here. This is the exact
    // operation the teleport real-git tests perform and the one `%TEMP%`
    // refused on this host.
    let init = git(scratch, &["init", "--quiet", "--initial-branch=main"]).expect("spawn git");
    assert!(
        init.status.success(),
        "git init failed in the shared root: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    assert!(
        git(scratch, &["config", "user.email", "support@test"])
            .unwrap()
            .status
            .success()
    );
    assert!(
        git(scratch, &["config", "user.name", "support"])
            .unwrap()
            .status
            .success()
    );
    let commit = git(
        scratch,
        &["commit", "--quiet", "--allow-empty", "-m", "seed"],
    )
    .unwrap();
    assert!(
        commit.status.success(),
        "git commit failed in the shared root: {}",
        String::from_utf8_lossy(&commit.stderr)
    );
    let bundle = scratch.join("probe.bundle");
    let create = git(
        scratch,
        &["bundle", "create", bundle.to_str().unwrap(), "--all"],
    )
    .unwrap();
    assert!(
        create.status.success(),
        "git bundle create failed in the shared root (the trap this helper closes): {}",
        String::from_utf8_lossy(&create.stderr)
    );
    assert!(bundle.is_file(), "the bundle file was created");
}

#[test]
fn inside_git_repository_reports_the_checkout_and_not_a_bare_dir() {
    // The helper's own classifier must agree with `teleport::find_git_root`'s
    // walk, so a root it accepts is genuinely outside the repo.
    assert!(
        support::inside_git_repository(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap(),
        "the checkout itself must read as inside a repository"
    );
    let scratch = support::tempdir();
    assert!(!support::inside_git_repository(scratch.path()).unwrap());
}

#[test]
fn a_relative_or_junction_root_cannot_create_files_in_a_repository() {
    let scratch = support::tempdir();
    let workspace = scratch.path();
    let repo = workspace.join("repo");
    let nested = repo.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(repo.join(".git"), b"gitdir: synthetic-worktree\n").unwrap();
    let junction = workspace.join("project-link");
    let link = Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J", "project-link", "repo\\nested"])
        .current_dir(workspace)
        .output()
        .unwrap();
    assert!(link.status.success(), "mklink /J: {link:?}");
    for (name, cwd, proposed) in [
        (
            "relative",
            nested.as_path(),
            Path::new("new-scratch").to_owned(),
        ),
        (
            "junction",
            workspace,
            junction.join("missing").join("scratch"),
        ),
    ] {
        let fallback = workspace.join(name);
        std::fs::create_dir(&fallback).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "support::tests::fixture_root_is_writable_outside_the_checkout_and_any_repository",
            ])
            .current_dir(cwd)
            .env("CODENESS_TEST_ROOT", &proposed)
            .env("TEMP", &fallback)
            .env("TMP", &fallback)
            .output()
            .unwrap();
        assert!(output.status.success(), "{name}: {output:?}");
        assert!(
            fallback.join("codeness-tests").is_dir(),
            "{name}: fallback was not used"
        );
        assert!(
            !cwd.join(proposed).exists(),
            "{name}: fixture wrote into the repository"
        );
    }
    assert!(!nested.join("missing").exists());
}
