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
        !support::inside_git_repository(&root),
        "the shared root {root:?} is inside a git repository"
    );
    let scratch = support::unique_dir("selftest");
    assert!(
        !support::inside_git_repository(&scratch),
        "a scratch dir {scratch:?} is inside a git repository"
    );
    assert_ne!(scratch, root, "unique_dir must be a fresh child of root()");

    // (2) a real git child can write a bundle here. This is the exact
    // operation the teleport real-git tests perform and the one `%TEMP%`
    // refused on this host.
    let init = git(&scratch, &["init", "--quiet", "--initial-branch=main"]).expect("spawn git");
    assert!(
        init.status.success(),
        "git init failed in the shared root: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    assert!(
        git(&scratch, &["config", "user.email", "support@test"])
            .unwrap()
            .status
            .success()
    );
    assert!(
        git(&scratch, &["config", "user.name", "support"])
            .unwrap()
            .status
            .success()
    );
    let commit = git(
        &scratch,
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
        &scratch,
        &["bundle", "create", bundle.to_str().unwrap(), "--all"],
    )
    .unwrap();
    assert!(
        create.status.success(),
        "git bundle create failed in the shared root (the trap this helper closes): {}",
        String::from_utf8_lossy(&create.stderr)
    );
    assert!(bundle.exists(), "the bundle file was created");

    let _ = std::fs::remove_dir_all(&scratch);
    let _ = std::fs::remove_dir_all(&bundle);
}

#[test]
fn inside_git_repository_reports_the_checkout_and_not_a_bare_dir() {
    // The helper's own classifier must agree with `teleport::find_git_root`'s
    // walk, so a root it accepts is genuinely outside the repo.
    assert!(
        support::inside_git_repository(Path::new(env!("CARGO_MANIFEST_DIR"))),
        "the checkout itself must read as inside a repository"
    );
    let scratch = support::unique_dir("classify");
    assert!(!support::inside_git_repository(&scratch));
    let _ = std::fs::remove_dir_all(&scratch);
}
