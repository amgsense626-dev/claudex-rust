// Shared test-support: a scratch root every fixture can write to that is
// **outside any git repository** and **stable across the run**.
//
// (Plain `//` comments, not `//!`, because this file is `include!`d into the
// integration `tests/support/mod.rs` as well as `mod`-declared in the bin.)
//
// ## Why this module exists
//
// `cargo test --all-targets` cannot be run green in one shot on this host
// because of a two-sided trap that several rounds hit independently:
//
// 1. `%TEMP%` (`C:\Users\ADMINI~1\...`) can deny writes to a cwd-scoped child
//    process. The teleport real-git bundle tests and the `tty::prompt_editor`
//    production wrapper fail with `EACCES` / git's
//    `Unable to create '...bundle.lock': Permission denied`.
// 2. A scratch directory **inside** the checkout is writable, but then
//    `teleport::find_git_root` / `skills::is_git_repository` walk up into the
//    real repository, so tests whose whole premise is "this is *not* a repo"
//    (`find_git_root_walks_up_to_git_dir_or_file`'s `bare` case,
//    `is_git_repository(tempdir())` returning `false`) invert and fail as if
//    they had a logic bug.
//
// No single `TEMP` choice satisfies both families, so this helper finds a root
// that does: writable for a spawned child, and with no `.git` on any ancestor
// path. It **fails loudly** with the list of candidates it rejected and why
// when it cannot — this repository's FAIL-not-skip rule forbids a silent skip.
//
// ## How the root is chosen
//
// Candidate order (first that is both writable and outside a repo wins):
//
// 1. `$CODENESS_TEST_ROOT` — explicit override for CI or another host.
// 2. `$TEMP/codeness-tests` — the ordinary temp root. No checkout-local
//    `target` or top-level sibling directory is created.
//
// Both lexical and resolved ancestors must be outside repositories before the
// helper creates anything. The selected location is then probed for writability.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Check both the requested path and the destination of an existing junction.
/// The final scratch directory need not exist yet; do not create it to check.
pub fn inside_git_repository(dir: &Path) -> std::io::Result<bool> {
    fn has_git_ancestor(dir: &Path) -> std::io::Result<bool> {
        for ancestor in dir.ancestors() {
            match std::fs::symlink_metadata(ancestor.join(".git")) {
                Ok(_) => return Ok(true),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(false)
    }

    let absolute = std::path::absolute(dir)?;
    if has_git_ancestor(&absolute)? {
        return Ok(true);
    }
    for ancestor in absolute.ancestors() {
        match std::fs::canonicalize(ancestor) {
            Ok(actual) => return has_git_ancestor(&actual),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

/// Create the directory and prove it is writable by writing and removing a
/// probe file. Returns the reason it is unusable so [`root`] can report every
/// rejected candidate.
fn writable(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|error| format!("create_dir_all: {error}"))?;
    use std::io::Write;
    let mut probe =
        tempfile::NamedTempFile::new_in(dir).map_err(|error| format!("create probe: {error}"))?;
    probe
        .write_all(b"ok")
        .map_err(|error| format!("write probe: {error}"))?;
    probe
        .close()
        .map_err(|error| format!("remove probe: {error}"))?;
    Ok(())
}

/// Candidate roots in priority order. See the module docs for the rationale.
fn candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(explicit) = std::env::var_os("CODENESS_TEST_ROOT") {
        out.push(PathBuf::from(explicit));
    }
    // The gate provides an external, isolated temp root. Do not fall back to
    // the checkout or create a top-level sibling work directory.
    out.push(std::env::temp_dir().join("codeness-tests"));
    out
}

fn checked_root(candidate: &Path) -> Result<PathBuf, String> {
    let absolute = std::path::absolute(candidate).map_err(|error| error.to_string())?;
    // Sandboxed hosts (an AppContainer or a path-filtering agent sandbox) can
    // make the checkout the only writable location while still refusing the
    // ordinary `%TEMP%`. On those hosts the outside-repository property is
    // impossible to satisfy, so an explicit opt-in lets the harness use a
    // checkout-local scratch root. The default keeps the CI guarantee: a root
    // inside a repository is still rejected unless the operator asks for it.
    let allow_inside_repo = std::env::var_os("CODENESS_TEST_ROOT_ALLOW_INSIDE_REPO")
        .is_some_and(|value| value == "1" || value == "true");
    if !allow_inside_repo && inside_git_repository(&absolute).map_err(|error| error.to_string())? {
        return Err("inside a git repository".to_owned());
    }
    writable(&absolute)?;
    Ok(absolute)
}

/// A writable, non-repository, run-stable scratch root.
///
/// Panics with a full report if no candidate qualifies — never skips.
pub fn root() -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let mut rejected = Vec::new();
        for candidate in candidates() {
            match checked_root(&candidate) {
                Ok(root) => return root,
                Err(reason) => rejected.push(format!("{}: {reason}", candidate.display())),
            }
        }
        panic!(
            "no writable, non-repository test root on this host; set CODENESS_TEST_ROOT to one. \
             Candidates rejected:\n  {}",
            rejected.join("\n  ")
        );
    })
    .clone()
}

/// A fresh unique scratch directory under [`root`], created eagerly so it can be
/// handed to a child process as its cwd immediately.
pub fn unique_dir(tag: &str) -> PathBuf {
    scratch_dir(tag).keep()
}

fn scratch_dir(tag: &str) -> tempfile::TempDir {
    let base = root();
    tempfile::Builder::new()
        .prefix(&format!("{tag}-"))
        .tempdir_in(&base)
        .unwrap_or_else(|error| {
            panic!(
                "could not create a TempDir under {}: {error}",
                base.display()
            )
        })
}

/// A scratch directory outside every repository, removed along with its contents on drop.
pub fn tempdir() -> tempfile::TempDir {
    scratch_dir("scratch")
}

/// Resolve an existing fixture directory for identity assertions, not display or containment.
pub(crate) fn canonical_fixture_dir(path: &Path) -> std::io::Result<PathBuf> {
    let canonical = path.canonicalize()?;
    if canonical.metadata()?.is_dir() {
        Ok(canonical)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotADirectory,
            path.display().to_string(),
        ))
    }
}

/// Serializes Windows symbolic-link creation across the test binary.
///
/// `symlink_file` / `symlink_dir` need `SeCreateSymbolicLinkPrivilege` (or
/// Developer Mode). This host HAS the privilege — the links are created
/// successfully when the calls are spaced out — but under `cargo test
/// --all-targets` (20 cores, ~6.3k concurrent tests) a call occasionally fails
/// with `os error 1314`, "客户端没有所需的特权". Measured: the same test passes
/// alone, passes 20x as separate processes, and fails ~1 in N inside the single
/// all-targets run; the failures cluster in the fixtures that create a link
/// (`config::settings_update_*symlink*`, `permissions::symlink_*`,
/// `agents::lazy_instructions_reject_target_symlinks*`).
///
/// This lock makes creation serial within the process, which is the only thing a
/// test can control. It does not weaken any assertion: a link that cannot be
/// created even with the lock still panics loudly, which is this repo's
/// FAIL-not-skip rule.
pub fn symlink_guard() -> std::sync::MutexGuard<'static, ()> {
    static GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());
    GUARD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Create a symbolic link, retrying briefly on `ERROR_PRIVILEGE_NOT_HELD` (1314).
///
/// The privilege is present on this host, but under a full `cargo test
/// --all-targets` run a `symlink_file` call intermittently reports 1314 instead
/// of succeeding. The failure is transient — the immediately following attempt
/// succeeds — so a bounded retry is the honest fix; it cannot mask a real
/// privilege absence, because five failed attempts still panic with the original
/// error and the call site's own message.
pub fn symlink_file(target: impl AsRef<std::path::Path>, link: impl AsRef<std::path::Path>) {
    let _guard = symlink_guard();
    let mut last = None;
    for attempt in 0..20 {
        match std::os::windows::fs::symlink_file(target.as_ref(), link.as_ref()) {
            Ok(()) => return,
            Err(error) if error.raw_os_error() == Some(1314) => {
                last = Some(error);
                std::thread::sleep(std::time::Duration::from_millis(5 + 5 * attempt as u64));
            }
            Err(error) => panic!(
                "could not create the symlink {} -> {}: {error}",
                link.as_ref().display(),
                target.as_ref().display()
            ),
        }
    }
    let error = last.expect("at least one attempt failed");
    panic!(
        "could not create the symlink {} -> {} after 20 attempts: {error}",
        link.as_ref().display(),
        target.as_ref().display()
    );
}

/// The process-wide guard for tests that mutate `CODENESS_CONFIG_DIR` /
/// `CLAUDE_CONFIG_DIR` / any other variable the settings resolver reads.
///
/// Several modules used to declare their **own** `Mutex` for this
/// (`config::PROCESS_ENV_GUARD`, `computer_use::lock::process_guard`,
/// `hooks`, `legacy_config`, `mcp`), which serialises each module against itself
/// and nothing against the others. Two different mutexes around the same
/// environment variable are not a lock: a test in one module can still see
/// another module's temporary `CODENESS_CONFIG_DIR`, which is what made
/// `config::tests::model_resolves_from_every_settings_document_at_the_measured_precedence`
/// and `save_global_config_backs_up_the_pre_write_bytes` fail under
/// `cargo test --bin codeness` while passing alone.
///
/// One static for the whole binary is the only shape that can work, because the
/// resource is the process environment, not a value owned by any module.
pub fn process_env_guard() -> std::sync::MutexGuard<'static, ()> {
    lock_test_env()
}

/// The one process-wide test-environment lock.
///
/// This lives here, not in `env_guard`, because this file is also `include!`d
/// into integration-test crates, whose root has no `env_guard` module. The
/// bin's `env_guard::EnvGuard` delegates to this function under `cfg(test)` so
/// both helper families still serialise against the same mutex.
pub fn lock_test_env() -> std::sync::MutexGuard<'static, ()> {
    static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TEST_ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Assert that a test's [`process_env_guard`] was actually released.
///
/// Call this only **after** the test's own guard has been dropped: the mutex is
/// not reentrant, so calling it while still holding the guard would block. A
/// second thread acquires the same lock; success proves the next test can take
/// it. The wait is bounded so a leaked guard fails loudly instead of hanging the
/// whole test binary, which is this repository's FAIL-not-skip rule.
///
/// Another serialized test may legitimately hold the lock for a moment, so this
/// waits rather than requiring the lock to be free at once.
pub fn assert_process_env_guard_released() {
    let (released, wait) = std::sync::mpsc::channel();
    let probe = std::thread::spawn(move || {
        let _guard = process_env_guard();
        let _ = released.send(());
    });
    wait.recv_timeout(std::time::Duration::from_secs(30))
        .expect("the process-wide env/cwd lock was not released after the test dropped its guard");
    probe
        .join()
        .expect("the lock-release probe thread panicked while acquiring the lock");
}

/// The process-wide guard for tests that change (or depend on) the process
/// current directory.
///
/// The cwd is process state exactly like the environment: a test thread that
/// calls `set_current_dir` moves the ground under every other test that
/// resolves a relative path. It therefore takes the **same** lock as
/// [`process_env_guard`] and snapshots the directory when created, restoring it
/// on drop (during a panic unwind too). Declare it before any fixture whose
/// `Drop` restores the environment so the lock outlives those restores.
///
/// Two shapes cover the two ways a test touches the cwd:
///
/// * [`CwdGuard::hold`] for a test that calls something which chdirs
///   internally (`ExitWorktree`, `cleanupWorktree`) but wants to keep running
///   from the current directory until then;
/// * [`CwdGuard::enter`] for a test whose subject resolves relative paths and
///   that must run inside a fixture directory.
pub struct CwdGuard {
    previous: PathBuf,
    /// Declared last so the directory (and the lock) outlive every other field.
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl CwdGuard {
    /// Take the process lock and restore the current directory on drop without
    /// changing it.
    ///
    /// Use this for a test that calls a path which chdirs internally: the guard
    /// owns the process cwd for the test's lifetime so the chdir cannot leak
    /// into a parallel test or a later one.
    pub fn hold() -> Self {
        let lock = process_env_guard();
        let previous = std::env::current_dir().expect("the process cwd is readable");
        Self {
            previous,
            _lock: lock,
        }
    }

    /// Take the process lock, change into `path`, and restore the previous
    /// directory on drop.
    ///
    /// Use this for a test whose subject resolves relative paths from the
    /// process cwd. A failed entry panics loudly (this repository's
    /// FAIL-not-skip rule) and still restores the directory.
    pub fn enter(path: &Path) -> Self {
        let guard = Self::hold();
        std::env::set_current_dir(path).unwrap_or_else(|error| {
            panic!(
                "could not enter the fixture cwd {}: {error}",
                path.display()
            )
        });
        guard
    }
}

impl Drop for CwdGuard {
    fn drop(&mut self) {
        // Still holding the process lock: put the directory back before any
        // other test can observe it.
        std::env::set_current_dir(&self.previous).unwrap_or_else(|error| {
            panic!(
                "could not restore the process cwd {}: {error}",
                self.previous.display()
            )
        });
    }
}

/// Save a test's environment-variable changes and restore them on every exit.
pub struct EnvGuard(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl EnvGuard {
    pub fn new(names: &[&'static str]) -> Self {
        Self(
            names
                .iter()
                .map(|name| (*name, std::env::var_os(name)))
                .collect(),
        )
    }

    pub fn remove(names: &[&'static str]) -> Self {
        let guard = Self::new(names);
        for name in names {
            unsafe { std::env::remove_var(name) };
        }
        guard
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (name, value) in self.0.drain(..) {
            match value {
                Some(value) => unsafe { std::env::set_var(name, value) },
                None => unsafe { std::env::remove_var(name) },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn fixture_root_is_writable_outside_the_checkout_and_any_repository() {
        let root = super::root();
        let checkout = std::fs::canonicalize(env!("CARGO_MANIFEST_DIR")).unwrap();
        let actual = std::fs::canonicalize(&root).unwrap();
        assert!(
            !actual.starts_with(&checkout),
            "fixtures must not write into {}: {}",
            checkout.display(),
            actual.display()
        );
        assert!(!super::inside_git_repository(&actual).unwrap());
        let scratch = super::tempdir();
        let created = std::fs::canonicalize(scratch.path()).unwrap();
        assert_eq!(created.parent(), Some(actual.as_path()));
        let marker = created.join("write-test");
        std::fs::write(&marker, b"isolated").unwrap();
        assert_eq!(std::fs::read(marker).unwrap(), b"isolated");
        drop(scratch);
        assert!(!created.exists());
    }
}
