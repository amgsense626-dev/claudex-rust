//! Port of `src/utils/computerUse/computerUseLock.ts`.
//!
//! A file-based, cross-session mutex so two Claude sessions never drive the
//! mouse at once. The protocol is an `O_EXCL` test-and-set with stale-PID
//! recovery, and the edge cases *are* the file: a corrupt lock is deleted and
//! retried, a dead owner's lock is deleted and retried, and a race between two
//! recovering sessions is settled by whichever exclusive create the OS lets
//! win — the loser reports the winner's session id, or the literal `unknown`.
//!
//! Everything outside this module's logic goes through [`LockEnv`], so the
//! whole state machine runs against a tempdir and a recording fake. Nothing
//! here captures a screen, injects input, or launches an app.
//!
//! Divergence (deliberate, recorded): legacy resolves the path through
//! `getClaudeConfigHomeDir()` (`computerUseLock.ts:44-46` ->
//! `envUtils.ts:7-14`, i.e. `CLAUDE_CONFIG_DIR` or `~/.doge`). The lock is a
//! *write*, and the locked config-isolation contract says the Rust CLI writes
//! `~/.codeness` and reads `~/.doge` read-only, so [`SystemLockEnv`] resolves
//! `CODENESS_CONFIG_DIR` / `~/.codeness`. The filename is unchanged.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// `computerUseLock.ts:10`.
pub const LOCK_FILENAME: &str = "computer-use.lock";

/// `computerUseLock.ts:16-20`. `acquiredAt` is written but never validated on
/// read (see [`parse_lock`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComputerUseLock {
    pub session_id: String,
    pub pid: i64,
    pub acquired_at: u64,
}

/// `computerUseLock.ts:22-25`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcquireResult {
    /// `kind: 'acquired'`. `fresh: true` on the first acquisition of a computer-use
    /// turn (callers fire the enter notification); `false` when re-entrant.
    Acquired { fresh: bool },
    /// `kind: 'blocked'` — another live session holds it.
    Blocked { by: String },
}

/// `computerUseLock.ts:27-31`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckResult {
    Free,
    HeldBySelf,
    Blocked { by: String },
}

/// `computerUseLock.ts:31-32` — the two shared `acquired` singletons.
const FRESH: AcquireResult = AcquireResult::Acquired { fresh: true };
const REENTRANT: AcquireResult = AcquireResult::Acquired { fresh: false };

impl AcquireResult {
    /// `kind === 'acquired'`, either flavour.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn is_acquired(&self) -> bool {
        matches!(self, Self::Acquired { .. })
    }
}

/// A shutdown cleanup hook — legacy's `() => Promise<void>`
/// (`cleanupRegistry.ts:14`). Rust's shutdown path is synchronous here, and the
/// only hook this module registers deletes a file, so no async signature is
/// needed.
pub type CleanupHook = Arc<dyn Fn() + Send + Sync>;

/// The unregister function `registerCleanup` returns (`cleanupRegistry.ts:17`).
/// Invoking it removes the hook; it does not run the hook.
pub type Unregister = Box<dyn FnOnce() + Send + Sync>;

/// Everything outside this module's own logic.
pub trait LockEnv: Send + Sync {
    /// `getClaudeConfigHomeDir()` — the directory the lock lives in.
    fn config_home(&self) -> PathBuf;
    /// `getSessionId()` (`bootstrap/state.ts`).
    fn session_id(&self) -> String;
    /// `process.pid`.
    fn pid(&self) -> i64;
    /// `Date.now()`.
    fn now_ms(&self) -> u64;
    /// `computerUseLock.ts:65-72` — `process.kill(pid, 0)` inside a `try/catch`,
    /// so any failure (including EPERM against a process owned by someone else)
    /// reads as "not running". The legacy comment also records the PID-reuse
    /// window: an unrelated process that inherits the dead owner's pid will look
    /// alive. Reproduced, not fixed.
    fn is_process_running(&self, pid: i64) -> bool;
    /// `logForDebugging`.
    fn log_debug(&self, message: &str);
    /// `registerCleanup(fn)` (`cleanupRegistry.ts:14-17`).
    fn register_cleanup(&self, hook: CleanupHook) -> Unregister;

    /// `getLockPath()` (`computerUseLock.ts:44-46`).
    fn lock_path(&self) -> PathBuf {
        self.config_home().join(LOCK_FILENAME)
    }

    /// Atomic OS create; tests can interleave a competing writer immediately
    /// before this boundary rather than relying on thread timing.
    fn create_lock_file(&self, path: &Path, body: &[u8]) -> std::io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        file.write_all(body)
    }
}

// ---------------------------------------------------------------------------
// Pure state machine, callable with any env
// ---------------------------------------------------------------------------

/// `computerUseLock.ts:34-42` — the runtime type guard.
///
/// Only `sessionId: string` and `pid: number` are required. `acquiredAt` is
/// *not* checked, so a lock file written by an older build without it is still
/// valid. Note the JS `'pid' in value && typeof value.pid === 'number'` pair: a
/// string `"3"` fails, which is what `as_i64()` gives us.
pub fn parse_lock(value: &serde_json::Value) -> Option<ComputerUseLock> {
    let map = value.as_object()?;
    let session_id = map.get("sessionId").and_then(|v| v.as_str())?;
    let pid = map.get("pid").and_then(json_to_i64)?;
    let acquired_at = map
        .get("acquiredAt")
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0) as u64)))
        .unwrap_or(0);
    Some(ComputerUseLock {
        session_id: session_id.to_owned(),
        pid,
        acquired_at,
    })
}

fn json_to_i64(value: &serde_json::Value) -> Option<i64> {
    // `typeof value.pid === 'number'` admits floats, so a non-integer number
    // still parses; the liveness probe on it will simply fail, which is the
    // stale-lock path.
    value.as_i64().or_else(|| value.as_f64().map(|f| f as i64))
}

/// `computerUseLock.ts:48-56` — read + parse; every failure mode is "no lock":
/// missing file, unreadable, invalid UTF-8, invalid JSON, or a JSON value that
/// fails the guard.
pub fn read_lock(env: &dyn LockEnv) -> Option<ComputerUseLock> {
    let raw = fs::read(env.lock_path()).ok()?;
    let text = String::from_utf8(raw).ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&text).ok()?;
    parse_lock(&parsed)
}

/// `computerUseLock.ts:79-87` — atomic create with the `wx` flag.
/// `Ok(true)` = we created it; `Ok(false)` = `EEXIST`; `Err` = anything else,
/// which legacy re-throws and the tool surfaces as a failure.
pub fn try_create_exclusive(env: &dyn LockEnv, lock: &ComputerUseLock) -> Result<bool, String> {
    // `jsonStringify(lock)` over the object literal — key order is declaration
    // order in `tryAcquireComputerUseLock` (`computerUseLock.ts:150-154`), which
    // `json!` preserves because serde_json keeps insertion order only with the
    // `preserve_order` feature. It is not enabled, so the map is sorted; the
    // bytes are machine-read on the other side and never compared, so ordering
    // is not observable.
    let Ok(body) = serde_json::to_vec(&serde_json::json!({
        "sessionId": lock.session_id,
        "pid": lock.pid,
        "acquiredAt": lock.acquired_at,
    })) else {
        return Ok(false);
    };
    let path = env.lock_path();
    match env.create_lock_file(&path, &body) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(format!("{}: {}", path.display(), err)),
    }
}

/// Legacy's `await unlink(p).catch(() => {})`.
fn unlink_quietly(path: &Path) {
    let _ = fs::remove_file(path);
}

/// `computerUseLock.ts:110-122` — check without acquiring.
///
/// `request_access` / `list_granted_applications` reach the tool surface through
/// this (the package's `defersLockAcquire` contract): asking for permission must
/// not fire the enter notification or the overlay. It *does* do stale-PID
/// recovery, so a dead session cannot block `request_access`, and it *never*
/// creates — that is [`try_acquire_lock`]'s job.
pub fn check_lock(env: &dyn LockEnv) -> CheckResult {
    let Some(existing) = read_lock(env) else {
        return CheckResult::Free;
    };
    if existing.session_id == env.session_id() {
        return CheckResult::HeldBySelf;
    }
    if env.is_process_running(existing.pid) {
        return CheckResult::Blocked {
            by: existing.session_id,
        };
    }
    env.log_debug(&stale_message(&existing));
    unlink_quietly(&env.lock_path());
    CheckResult::Free
}

fn stale_message(lock: &ComputerUseLock) -> String {
    format!(
        "Recovering stale computer-use lock from session {} (PID {})",
        lock.session_id, lock.pid
    )
}

/// `computerUseLock.ts:148-195`. `Err` only where legacy re-throws (a non-EEXIST
/// create failure, or a failed `mkdir`).
pub fn try_acquire_lock(env: &dyn LockEnv, on_acquire: &dyn Fn()) -> Result<AcquireResult, String> {
    let session_id = env.session_id();
    let lock = ComputerUseLock {
        session_id: session_id.clone(),
        pid: env.pid(),
        acquired_at: env.now_ms(),
    };

    // `mkdir(getClaudeConfigHomeDir(), {recursive: true})` — the config home
    // itself, not a lock subdirectory.
    fs::create_dir_all(env.config_home())
        .map_err(|err| format!("{}: {}", env.config_home().display(), err))?;

    // Fresh acquisition.
    if try_create_exclusive(env, &lock)? {
        on_acquire();
        return Ok(FRESH);
    }

    let Some(existing) = read_lock(env) else {
        // Corrupt/unparseable — treat as stale: there is no blocking id to
        // report, so nothing to preserve.
        unlink_quietly(&env.lock_path());
        if try_create_exclusive(env, &lock)? {
            on_acquire();
            return Ok(FRESH);
        }
        return Ok(blocked_after_race(env));
    };

    // Already held by this session — re-entrant, no notification, no new hook.
    if existing.session_id == session_id {
        return Ok(REENTRANT);
    }

    // Another live session holds it.
    if env.is_process_running(existing.pid) {
        return Ok(AcquireResult::Blocked {
            by: existing.session_id,
        });
    }

    // Stale: unlink, then retry the exclusive create. If another session is
    // recovering at the same moment, one create wins and the other reads it.
    env.log_debug(&stale_message(&existing));
    unlink_quietly(&env.lock_path());
    if try_create_exclusive(env, &lock)? {
        on_acquire();
        return Ok(FRESH);
    }
    Ok(blocked_after_race(env))
}

/// `(await readLock())?.sessionId ?? 'unknown'` (`computerUseLock.ts:173, 194`).
fn blocked_after_race(env: &dyn LockEnv) -> AcquireResult {
    AcquireResult::Blocked {
        by: read_lock(env)
            .map(|lock| lock.session_id)
            .unwrap_or_else(|| "unknown".to_owned()),
    }
}

/// The state legacy keeps in the module-level `unregisterCleanup` binding
/// (`computerUseLock.ts:14`): the handle for the shutdown hook we registered,
/// present exactly while we believe we hold the lock.
#[derive(Default)]
pub struct HeldHandle {
    unregister: Mutex<Option<Unregister>>,
}

/// `computerUseLock.ts:202-215`.
///
/// The handle is dropped **before** the ownership check, so after a release the
/// cheap local gate is false even if the file on disk turned out to belong to
/// another session. Idempotent: a second call returns `false`.
pub fn release_lock(env: &dyn LockEnv, handle: &HeldHandle) -> bool {
    let unregister = take_handle(handle);
    if let Some(unregister) = unregister {
        unregister();
    }

    let Some(existing) = read_lock(env) else {
        return false;
    };
    if existing.session_id != env.session_id() {
        return false;
    }
    match fs::remove_file(env.lock_path()) {
        Ok(()) => {
            env.log_debug("Released computer-use lock");
            true
        }
        Err(_) => false,
    }
}

fn take_handle(handle: &HeldHandle) -> Option<Unregister> {
    let mut slot = handle
        .unregister
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    slot.take()
}

/// `computerUseLock.ts:94-99` — the registration the `on_acquire` callback
/// performs in the free-function form, exposed so an [`LockHandle`] can install
/// it. Order preserved: unregister the previous handler *first*, so a
/// double-acquire never leaves two live hooks racing to delete one path.
fn install_handler(env: &Arc<dyn LockEnv>, handle: &HeldHandle, release_slot: Arc<HeldHandle>) {
    if let Some(previous) = take_handle(handle) {
        previous();
    }
    let hook_env = Arc::clone(env);
    let unregister = env.register_cleanup(Arc::new(move || {
        // `registerCleanup(async () => { await releaseComputerUseLock() })` —
        // the shutdown path re-enters release, which is idempotent.
        let _ = release_lock(&*hook_env, &release_slot);
    }));
    let mut slot = handle
        .unregister
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *slot = Some(unregister);
}

// ---------------------------------------------------------------------------
// Object form: env + local handle, which is what a caller wires once per
// process and then uses the way `wrapper.tsx` / `cleanup.ts` do.
// ---------------------------------------------------------------------------

/// A lock session: one [`LockEnv`] plus the local "do we hold it" handle.
pub struct LockHandle {
    env: Arc<dyn LockEnv>,
    held: Arc<HeldHandle>,
}

impl Clone for LockHandle {
    fn clone(&self) -> Self {
        Self {
            env: Arc::clone(&self.env),
            held: Arc::clone(&self.held),
        }
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl LockHandle {
    pub fn new(env: Arc<dyn LockEnv>) -> Self {
        Self {
            env,
            held: Arc::new(HeldHandle::default()),
        }
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn env(&self) -> &Arc<dyn LockEnv> {
        &self.env
    }

    /// `isLockHeldLocally` (`computerUseLock.ts:130-132`) — zero-syscall, so the
    /// per-turn cleanup can skip the disk on a non-computer-use turn
    /// (`cleanup.ts:64-66`).
    pub fn is_lock_held_locally(&self) -> bool {
        self.held
            .unregister
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    pub fn lock_path(&self) -> PathBuf {
        self.env.lock_path()
    }

    pub fn check(&self) -> CheckResult {
        check_lock(&*self.env)
    }

    /// Acquire, and on a fresh success register the shutdown release hook —
    /// legacy does both inside `tryAcquireComputerUseLock`
    /// (`computerUseLock.ts:159-193`).
    pub fn try_acquire(&self) -> Result<AcquireResult, String> {
        let cb_env = Arc::clone(&self.env);
        let cb_held = Arc::clone(&self.held);
        try_acquire_lock(&*self.env, &move || {
            install_handler(&cb_env, &cb_held, Arc::clone(&cb_held));
        })
    }

    pub fn release(&self) -> bool {
        release_lock(&*self.env, &self.held)
    }

    /// Forget the local handle without touching disk. Test teardown for a
    /// handle whose file was planted by another fixture.
    pub fn clear_local_state(&self) {
        let _ = take_handle(&self.held);
    }
}

// ---------------------------------------------------------------------------
// Production environment
// ---------------------------------------------------------------------------

/// The real [`LockEnv`]: filesystem, live PID probe, `CODENESS_CONFIG_DIR` /
/// `~/.codeness`, and a cleanup registry this handle owns — because there is no
/// cross-lane shutdown registry to register with yet, so the owner of the
/// process shutdown path drives [`SystemLockEnv::run_cleanup_functions`].
pub struct SystemLockEnv {
    session_id: Mutex<String>,
    /// Behind an `Arc` because the unregister handle `register_cleanup` returns
    /// must be `'static` (`Unregister = Box<dyn FnOnce() + Send + Sync>`) while
    /// still reaching this list.
    cleanup: Arc<Mutex<Vec<(u64, CleanupHook)>>>,
    next_token: Mutex<u64>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl SystemLockEnv {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: Mutex::new(session_id.into()),
            cleanup: Arc::new(Mutex::new(Vec::new())),
            next_token: Mutex::new(0),
        }
    }

    /// `getSessionId()` is mutable across a resume/fork, so the owner refreshes
    /// it rather than rebuilding the handle.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn set_session_id(&self, session_id: impl Into<String>) {
        let mut slot = self
            .session_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = session_id.into();
    }

    /// `runCleanupFunctions` (`cleanupRegistry.ts:23-25`) for the hooks this env
    /// received. Legacy runs them concurrently; these are independent by
    /// contract (each deletes one file), so sequential is a recorded difference
    /// with no observable effect. Hooks are removed as they are taken, so a hook
    /// cannot double-fire.
    pub fn run_cleanup_functions(&self) {
        let pending = std::mem::take(
            &mut *self
                .cleanup
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        for (_, hook) in pending {
            hook();
        }
    }

    pub fn cleanup_hook_count(&self) -> usize {
        self.cleanup
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}

impl LockEnv for SystemLockEnv {
    fn config_home(&self) -> PathBuf {
        codeness_config_home()
    }

    fn session_id(&self) -> String {
        self.session_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn pid(&self) -> i64 {
        std::process::id() as i64
    }

    fn now_ms(&self) -> u64 {
        crate::computer_use::now_ms()
    }

    fn is_process_running(&self, pid: i64) -> bool {
        // Reuse the lifecycle lane's audited probe rather than a second
        // OpenProcess/kill(0) implementation: it applies the `pid <= 1` guard
        // (`native_installer.ts`-equivalent PID semantics) and maps any
        // failure, including EPERM, to "not running" — the same net behaviour
        // as legacy's blanket `catch { return false }`.
        crate::native_installer::is_process_running(
            &crate::native_installer::SystemProcessProbe,
            pid,
        )
    }

    fn log_debug(&self, message: &str) {
        crate::computer_use::log_debug(message);
    }

    fn register_cleanup(&self, hook: CleanupHook) -> Unregister {
        let token = {
            let mut next = self
                .next_token
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *next += 1;
            *next
        };
        self.cleanup
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((token, Arc::clone(&hook)));
        // Owned handle: the returned closure must be 'static.
        let slot = Arc::clone(&self.cleanup);
        Box::new(move || {
            slot.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .retain(|(t, _)| *t != token);
        })
    }
}

/// `$CODENESS_CONFIG_DIR`, else `~/.codeness`. Same resolution order the settings
/// chain uses (`config.rs:382-387`), duplicated here rather than reached into a
/// private helper of another lane.
pub fn codeness_config_home() -> PathBuf {
    if let Some(value) = std::env::var_os("CODENESS_CONFIG_DIR") {
        let path = PathBuf::from(value);
        if !path.as_os_str().is_empty() {
            return path;
        }
    }
    crate::config::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".codeness")
}

// ---------------------------------------------------------------------------
// Process-global surface (what `wrapper.tsx`'s acquire and `cleanup.ts`'s
// per-turn release call). Built lazily so the session id is whatever the CLI
// has settled on by the first computer-use tool call.
// ---------------------------------------------------------------------------

/// Install the process-global handle. `main.rs` calls this once, after the
/// session id is known, with a handle built over a [`SystemLockEnv`] (or over a
/// test env when `CODENESS_CONFIG_DIR` points at a tempdir).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn set_process_handle(handle: LockHandle) {
    let mut slot = process_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *slot = Some(handle);
}

/// Drop the process-global handle without releasing. Test teardown.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn clear_process_handle() {
    let mut slot = process_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *slot = None;
}

fn process_slot() -> &'static Mutex<Option<LockHandle>> {
    static HANDLE: OnceLock<Mutex<Option<LockHandle>>> = OnceLock::new();
    HANDLE.get_or_init(|| Mutex::new(None))
}

/// The installed handle, or a lazily built one over [`SystemLockEnv`] using
/// [`crate::computer_use::session_id`].
fn process_handle() -> LockHandle {
    {
        let slot = process_slot()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(handle) = slot.as_ref() {
            return handle.clone();
        }
    }
    let env = Arc::new(SystemLockEnv::new(crate::computer_use::session_id()));
    let handle = LockHandle::new(env);
    // Note: this installs the *first* handle only. A session id that changes
    // later must be pushed with `set_process_handle`, which is why `main.rs`
    // wires the setter explicitly rather than relying on this fallback.
    let mut slot = process_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    slot.get_or_insert_with(|| handle.clone());
    slot.clone().expect("just inserted")
}

/// `isLockHeldLocally` against the process handle.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_lock_held_locally() -> bool {
    process_handle().is_lock_held_locally()
}

/// The process-global handle itself, cloned. `wrapper`'s acquire gate and
/// `cleanup`'s per-turn release must act on the *same* lock instance; the free
/// helpers above hide the handle, so a `CleanupContext` (which needs the
/// `LockHandle`) reaches it here. Cloning shares the same `HeldHandle`, so
/// `is_lock_held_locally` observes the acquire the gate made.
pub fn process_lock_handle() -> LockHandle {
    process_handle()
}

/// `checkComputerUseLock`.
pub fn check_computer_use_lock() -> CheckResult {
    process_handle().check()
}

/// `tryAcquireComputerUseLock`.
pub fn try_acquire_computer_use_lock() -> Result<AcquireResult, String> {
    process_handle().try_acquire()
}

/// `releaseComputerUseLock`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn release_computer_use_lock() -> bool {
    process_handle().release()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A recording fake: tempdir home, scripted liveness, hook list, log lines.
    struct FakeEnv {
        home: PathBuf,
        session: Mutex<String>,
        pid: i64,
        now: u64,
        running: Vec<i64>,
        logs: Mutex<Vec<String>>,
        /// `Arc` so the unregister handle `register_cleanup` returns can be
        /// `'static`, exactly as in `SystemLockEnv`.
        hooks: Arc<Mutex<Vec<(u64, CleanupHook)>>>,
        next: Mutex<u64>,
        unregistered: Arc<AtomicUsize>,
    }

    impl FakeEnv {
        fn build(home: &Path, session: &str, pid: i64, running: Vec<i64>) -> Arc<Self> {
            Arc::new(Self {
                home: home.to_path_buf(),
                session: Mutex::new(session.to_owned()),
                pid,
                now: 1_700_000_000_000,
                running,
                logs: Mutex::new(Vec::new()),
                hooks: Arc::new(Mutex::new(Vec::new())),
                next: Mutex::new(0),
                unregistered: Arc::new(AtomicUsize::new(0)),
            })
        }
        fn new(home: &Path, session: &str, pid: i64) -> Arc<Self> {
            // Our own pid is alive, matching `process.kill(process.pid, 0)`.
            Self::build(home, session, pid, vec![pid])
        }
        fn with_running(home: &Path, session: &str, pid: i64, running: Vec<i64>) -> Arc<Self> {
            Self::build(home, session, pid, running)
        }

        fn write_raw(&self, value: serde_json::Value) {
            fs::create_dir_all(&self.home).unwrap();
            fs::write(
                self.home.join(LOCK_FILENAME),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        fn write_garbage(&self, text: &str) {
            fs::create_dir_all(&self.home).unwrap();
            fs::write(self.home.join(LOCK_FILENAME), text).unwrap();
        }
        fn exists(&self) -> bool {
            self.home.join(LOCK_FILENAME).exists()
        }
        fn logs(&self) -> Vec<String> {
            self.logs.lock().unwrap().clone()
        }
        fn hook_count(&self) -> usize {
            self.hooks.lock().unwrap().len()
        }
        /// Fire and clear every registered hook — the graceful-shutdown path.
        fn run_hooks(&self) {
            let pending = std::mem::take(&mut *self.hooks.lock().unwrap());
            for (_, hook) in pending {
                hook();
            }
        }
        fn set_session(&self, session: &str) {
            *self.session.lock().unwrap() = session.to_owned();
        }
    }

    impl LockEnv for FakeEnv {
        fn config_home(&self) -> PathBuf {
            self.home.clone()
        }
        fn session_id(&self) -> String {
            self.session.lock().unwrap().clone()
        }
        fn pid(&self) -> i64 {
            self.pid
        }
        fn now_ms(&self) -> u64 {
            self.now
        }
        fn is_process_running(&self, pid: i64) -> bool {
            self.running.contains(&pid)
        }
        fn log_debug(&self, message: &str) {
            self.logs.lock().unwrap().push(message.to_owned());
        }
        fn register_cleanup(&self, hook: CleanupHook) -> Unregister {
            let token = {
                let mut next = self.next.lock().unwrap();
                *next += 1;
                *next
            };
            self.hooks.lock().unwrap().push((token, hook));
            // Owned handles: the returned closure must be 'static.
            let unregistered = Arc::clone(&self.unregistered);
            let hooks = Arc::clone(&self.hooks);
            Box::new(move || {
                hooks.lock().unwrap().retain(|(t, _)| *t != token);
                unregistered.fetch_add(1, Ordering::SeqCst);
            })
        }
    }

    fn env(home: &Path, session: &str, pid: i64) -> Arc<dyn LockEnv> {
        FakeEnv::new(home, session, pid)
    }

    // ── parse / read ───────────────────────────────────────────────────────

    #[test]
    fn parse_lock_requires_only_session_id_and_pid() {
        // `computerUseLock.ts:34-42` — `acquiredAt` is never validated.
        assert!(parse_lock(&json!({"sessionId": "s", "pid": 3})).is_some());
        assert!(parse_lock(&json!({"sessionId": "s", "pid": 3, "acquiredAt": 9})).is_some());
        assert!(parse_lock(&json!({"sessionId": "s"})).is_none(), "no pid");
        assert!(parse_lock(&json!({"pid": 3})).is_none(), "no sessionId");
        assert!(
            parse_lock(&json!({"sessionId": 1, "pid": 3})).is_none(),
            "sessionId must be a string"
        );
        assert!(
            parse_lock(&json!({"sessionId": "s", "pid": "3"})).is_none(),
            "pid must be a number"
        );
        assert!(parse_lock(&json!(null)).is_none());
        assert!(parse_lock(&json!("string")).is_none());
        assert!(parse_lock(&json!(42)).is_none());
        assert!(parse_lock(&json!([])).is_none());
    }

    #[test]
    fn parse_lock_defaults_a_missing_timestamp_to_zero() {
        let lock = parse_lock(&json!({"sessionId": "s", "pid": 3})).unwrap();
        assert_eq!(lock.acquired_at, 0);
        assert_eq!(lock.session_id, "s");
        assert_eq!(lock.pid, 3);
    }

    #[test]
    fn read_lock_treats_every_failure_as_absent() {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeEnv::new(dir.path(), "s1", 11);
        assert!(read_lock(&*fake).is_none(), "no file yet");

        fake.write_garbage("{ not json");
        assert!(read_lock(&*fake).is_none(), "invalid json");

        fake.write_raw(json!(["array"]));
        assert!(read_lock(&*fake).is_none(), "valid json, wrong shape");

        // Not valid UTF-8 — legacy decodes as utf8 and throws.
        fs::write(fake.lock_path(), [0xFFu8, 0xFE, 0xFD]).unwrap();
        assert!(read_lock(&*fake).is_none(), "invalid utf8");
    }

    // ── check ──────────────────────────────────────────────────────────────

    #[test]
    fn check_free_when_nothing_exists_and_never_creates() {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeEnv::new(dir.path(), "s1", 11);
        assert_eq!(check_lock(&*fake), CheckResult::Free);
        assert!(!fake.exists(), "check must never create the file");
    }

    #[test]
    fn check_held_by_self_short_circuits_before_liveness() {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeEnv::with_running(dir.path(), "s1", 11, vec![]);
        fake.write_raw(json!({"sessionId": "s1", "pid": 11, "acquiredAt": 1}));
        // The owner pid is dead, yet our own session id wins.
        assert_eq!(check_lock(&*fake), CheckResult::HeldBySelf);
        assert!(fake.exists(), "no recovery when the id matches");
        assert!(fake.logs().is_empty());
    }

    #[test]
    fn check_blocked_by_a_live_other_session_is_not_a_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeEnv::with_running(dir.path(), "s1", 11, vec![99]);
        fake.write_raw(json!({"sessionId": "s2", "pid": 99, "acquiredAt": 1}));
        assert_eq!(
            check_lock(&*fake),
            CheckResult::Blocked {
                by: "s2".to_owned()
            }
        );
        assert!(fake.exists());
        assert!(fake.logs().is_empty(), "blocked is not a recovery");
    }

    #[test]
    fn check_recovers_a_stale_lock_with_the_legacy_log_line() {
        // `computerUseLock.ts:117-121`.
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeEnv::with_running(dir.path(), "s1", 11, vec![]);
        fake.write_raw(json!({"sessionId": "dead", "pid": 99, "acquiredAt": 1}));
        assert_eq!(check_lock(&*fake), CheckResult::Free);
        assert!(!fake.exists(), "stale file removed");
        assert_eq!(
            fake.logs(),
            vec!["Recovering stale computer-use lock from session dead (PID 99)"]
        );
    }

    #[test]
    fn check_of_a_corrupt_lock_reports_free_and_keeps_the_file() {
        // There is no corrupt branch in `checkComputerUseLock`: readLock() is
        // undefined, so it returns free without unlinking. Only acquire cleans
        // up.
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeEnv::new(dir.path(), "s1", 11);
        fake.write_garbage("}{");
        assert_eq!(check_lock(&*fake), CheckResult::Free);
        assert!(fake.exists());
    }

    // ── acquire ────────────────────────────────────────────────────────────

    #[test]
    fn acquire_fresh_writes_all_three_fields_and_calls_on_acquire_once() {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeEnv::new(dir.path(), "s1", 11);
        let calls = AtomicUsize::new(0);
        let result = try_acquire_lock(&*fake, &|| {
            calls.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
        assert_eq!(result, AcquireResult::Acquired { fresh: true });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let lock = read_lock(&*fake).unwrap();
        assert_eq!(lock.session_id, "s1");
        assert_eq!(lock.pid, 11);
        assert_eq!(lock.acquired_at, 1_700_000_000_000);
    }

    #[test]
    fn acquire_creates_a_missing_nested_config_home() {
        // `mkdir(..., {recursive: true})` runs before the create.
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("a").join("b").join("c");
        let fake = FakeEnv::new(&nested, "s1", 11);
        assert!(try_acquire_lock(&*fake, &|| {}).unwrap().is_acquired());
        assert!(fake.exists());
    }

    #[test]
    fn second_acquire_for_the_same_session_is_reentrant_and_no_re_registration() {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeEnv::new(dir.path(), "s1", 11);
        let calls = AtomicUsize::new(0);
        let bump = || {
            let c = &calls;
            move || {
                c.fetch_add(1, Ordering::SeqCst);
            }
        };
        try_acquire_lock(&*fake, &bump()).unwrap();
        assert_eq!(
            try_acquire_lock(&*fake, &bump()).unwrap(),
            AcquireResult::Acquired { fresh: false },
            "re-entrant for the same session, so fresh: false"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "only the fresh path notifies"
        );
    }

    #[test]
    fn acquire_blocked_by_a_live_other_session_does_not_touch_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let keeper = FakeEnv::new(dir.path(), "s2", 99);
        try_acquire_lock(&*keeper, &|| {}).unwrap();

        let caller = FakeEnv::with_running(dir.path(), "s1", 11, vec![99]);
        let called = AtomicUsize::new(0);
        assert_eq!(
            try_acquire_lock(&*caller, &|| {
                called.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap(),
            AcquireResult::Blocked {
                by: "s2".to_owned()
            }
        );
        assert_eq!(called.load(Ordering::SeqCst), 0);
        assert_eq!(read_lock(&*caller).unwrap().session_id, "s2");
    }

    #[test]
    fn acquire_recovers_a_stale_owner_then_wins() {
        let dir = tempfile::tempdir().unwrap();
        let dead = FakeEnv::with_running(dir.path(), "dead", 99, vec![99]);
        try_acquire_lock(&*dead, &|| {}).unwrap();

        let caller = FakeEnv::with_running(dir.path(), "s1", 11, vec![11]);
        assert!(try_acquire_lock(&*caller, &|| {}).unwrap().is_acquired());
        assert_eq!(read_lock(&*caller).unwrap().session_id, "s1");
        assert_eq!(
            caller.logs(),
            vec!["Recovering stale computer-use lock from session dead (PID 99)"]
        );
    }

    #[test]
    fn acquire_recovers_a_corrupt_lock_without_needing_a_pid() {
        // `computerUseLock.ts:166-174` — "can't extract a blocking ID".
        let dir = tempfile::tempdir().unwrap();
        let caller = FakeEnv::new(dir.path(), "s1", 11);
        caller.write_garbage("this is not json at all");
        assert!(try_acquire_lock(&*caller, &|| {}).unwrap().is_acquired());
        assert_eq!(read_lock(&*caller).unwrap().session_id, "s1");
        // No recovery log on this branch: legacy logs only for the stale-PID path.
        assert!(caller.logs().is_empty());
    }

    #[test]
    fn recovery_race_loser_reports_the_winner_id() {
        // Both sessions recover the same stale lock; only one create succeeds.
        let dir = tempfile::tempdir().unwrap();
        let winner = FakeEnv::new(dir.path(), "s2", 22);
        try_acquire_lock(&*winner, &|| {}).unwrap();

        // The loser sees the corrupt original (so it takes the delete+retry
        // branch), and by then the winner's file is in place: its create
        // EEXISTs and it reads the winner.
        let loser = FakeEnv::with_running(dir.path(), "s1", 11, vec![]);
        loser.write_garbage("stale from a crashed session");
        let raced = RaceEnv {
            inner: Arc::clone(&loser) as Arc<dyn LockEnv>,
            winner_path: winner.lock_path(),
            creates: AtomicUsize::new(0),
            winner_bytes: br#"{"sessionId":"s2","pid":22}"#.to_vec(),
        };
        assert_eq!(
            try_acquire_lock(&raced, &|| {}).unwrap(),
            AcquireResult::Blocked {
                by: "s2".to_owned()
            }
        );
    }

    #[test]
    fn recovery_race_loser_with_an_unreadable_winner_reports_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let winner = FakeEnv::new(dir.path(), "s3", 33);
        winner.write_garbage("half-written by the winner");
        let loser = FakeEnv::with_running(dir.path(), "s1", 11, vec![]);
        loser.write_garbage("stale");
        let raced = RaceEnv {
            inner: Arc::clone(&loser) as Arc<dyn LockEnv>,
            winner_path: winner.lock_path(),
            creates: AtomicUsize::new(0),
            winner_bytes: b"half-written by the winner".to_vec(),
        };
        assert_eq!(
            try_acquire_lock(&raced, &|| {}).unwrap(),
            AcquireResult::Blocked {
                by: "unknown".to_owned()
            }
        );
    }

    /// Deterministically install a competitor after stale-file removal and
    /// immediately before the recovery create. A shared pathname alone does
    /// not simulate a race: unlink removes the original winner too.
    struct RaceEnv {
        inner: Arc<dyn LockEnv>,
        winner_path: PathBuf,
        creates: AtomicUsize,
        winner_bytes: Vec<u8>,
    }

    impl LockEnv for RaceEnv {
        fn config_home(&self) -> PathBuf {
            self.inner.config_home()
        }
        fn session_id(&self) -> String {
            self.inner.session_id()
        }
        fn pid(&self) -> i64 {
            self.inner.pid()
        }
        fn now_ms(&self) -> u64 {
            self.inner.now_ms()
        }
        fn is_process_running(&self, pid: i64) -> bool {
            self.inner.is_process_running(pid)
        }
        fn log_debug(&self, message: &str) {
            self.inner.log_debug(message);
        }
        fn register_cleanup(&self, hook: CleanupHook) -> Unregister {
            self.inner.register_cleanup(hook)
        }
        fn lock_path(&self) -> PathBuf {
            // Reads see the winner too, which is exactly what legacy's
            // post-race `readLock()` returns.
            self.winner_path.clone()
        }
        fn create_lock_file(&self, path: &Path, body: &[u8]) -> std::io::Result<()> {
            if self.creates.fetch_add(1, Ordering::SeqCst) == 1 {
                // This is a real exclusive create, not a fabricated EEXIST.
                self.inner.create_lock_file(path, &self.winner_bytes)?;
            }
            self.inner.create_lock_file(path, body)
        }
    }

    #[test]
    fn exclusive_create_maps_eexist_to_false_and_other_failures_to_err() {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeEnv::new(dir.path(), "s1", 11);
        let lock = ComputerUseLock {
            session_id: "s1".to_owned(),
            pid: 11,
            acquired_at: 1,
        };
        assert_eq!(try_create_exclusive(&*fake, &lock), Ok(true));
        assert_eq!(try_create_exclusive(&*fake, &lock), Ok(false), "EEXIST");
    }

    #[test]
    fn exclusive_create_over_an_unwritable_dir_is_an_error_not_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        // Make the parent a *file*, so create_new cannot succeed for non-EEXIST
        // reasons.
        let blocker = dir.path().join("blocker");
        fs::write(&blocker, b"x").unwrap();
        let fake = FakeEnv::new(&blocker.join("sub"), "s1", 11);
        let lock = ComputerUseLock {
            session_id: "s1".to_owned(),
            pid: 11,
            acquired_at: 1,
        };
        let err = try_create_exclusive(&*fake, &lock).unwrap_err();
        assert!(err.contains("computer-use.lock"), "{err}");
    }

    #[test]
    fn acquire_propagates_a_failed_mkdir_as_err() {
        // Legacy lets the mkdir rejection escape `tryAcquireComputerUseLock`.
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        fs::write(&blocker, b"x").unwrap();
        let fake = FakeEnv::new(&blocker.join("sub"), "s1", 11);
        let err = try_acquire_lock(&*fake, &|| {}).unwrap_err();
        assert!(err.contains("sub") || err.contains("file"), "{err}");
    }

    // ── release ────────────────────────────────────────────────────────────

    #[test]
    fn release_unlinks_returns_true_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let handle = LockHandle::new(env(dir.path(), "s1", 11));
        assert!(handle.try_acquire().unwrap().is_acquired());
        assert!(handle.is_lock_held_locally());
        assert!(handle.release());
        assert!(!handle.lock_path().exists());
        assert!(!handle.is_lock_held_locally());
        assert!(!handle.release(), "subsequent calls return false");
    }

    #[test]
    fn release_logs_the_legacy_line_only_on_success() {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeEnv::new(dir.path(), "s1", 11);
        let handle = LockHandle::new(Arc::clone(&fake) as Arc<dyn LockEnv>);
        handle.try_acquire().unwrap();
        assert!(handle.release());
        assert_eq!(fake.logs(), vec!["Released computer-use lock"]);
        assert!(
            !fake.logs().iter().any(|l| l.starts_with("Recovering")),
            "our own pid is alive, so no recovery path"
        );
    }

    #[test]
    fn release_of_another_sessions_lock_returns_false_and_keeps_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeEnv::new(dir.path(), "s1", 11);
        fake.write_raw(json!({"sessionId": "someone-else", "pid": 55, "acquiredAt": 1}));
        let handle = LockHandle::new(Arc::clone(&fake) as Arc<dyn LockEnv>);
        assert!(!handle.release());
        assert!(fake.exists(), "never delete someone else's lock");
    }

    #[test]
    fn release_drops_the_local_flag_before_the_ownership_check() {
        // The observable ordering of `computerUseLock.ts:203-207`: the unregister
        // happens first, so even a false return means the cheap gate is down.
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeEnv::new(dir.path(), "s1", 11);
        let handle = LockHandle::new(Arc::clone(&fake) as Arc<dyn LockEnv>);
        handle.try_acquire().unwrap();
        assert!(handle.is_lock_held_locally());
        fake.write_raw(json!({"sessionId": "someone-else", "pid": 55, "acquiredAt": 1}));
        assert!(!handle.release());
        assert!(
            !handle.is_lock_held_locally(),
            "flag cleared even though nothing was unlinked"
        );
        assert_eq!(fake.unregistered.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn shutdown_hook_releases_the_lock() {
        // `/exit` mid-tool-call must not leave the next session blocked
        // (`computerUseLock.ts:94-99`).
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeEnv::new(dir.path(), "s1", 11);
        let handle = LockHandle::new(Arc::clone(&fake) as Arc<dyn LockEnv>);
        handle.try_acquire().unwrap();
        assert!(fake.exists());
        assert_eq!(fake.hook_count(), 1);
        fake.run_hooks();
        assert!(!fake.exists(), "the shutdown path released it");
    }

    #[test]
    fn double_acquire_does_not_stack_two_shutdown_hooks() {
        // `registerLockCleanup` unregisters first (`computerUseLock.ts:95-98`).
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeEnv::new(dir.path(), "s1", 11);
        let handle = LockHandle::new(Arc::clone(&fake) as Arc<dyn LockEnv>);
        // Force the fresh path twice by clearing the file in between.
        handle.try_acquire().unwrap();
        assert_eq!(fake.hook_count(), 1);
        fs::remove_file(handle.lock_path()).unwrap();
        handle.try_acquire().unwrap();
        assert_eq!(fake.hook_count(), 1, "previous handler dropped");
        assert!(fake.unregistered.load(Ordering::SeqCst) >= 1);
    }

    #[test]
    fn local_only_gate_is_zero_syscall() {
        // `isLockHeldLocally` must answer without reading disk: delete the file
        // out from under the handle and the gate still says held, while a real
        // check() would say free.
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeEnv::new(dir.path(), "s1", 11);
        let handle = LockHandle::new(Arc::clone(&fake) as Arc<dyn LockEnv>);
        handle.try_acquire().unwrap();
        fs::remove_file(handle.lock_path()).unwrap();
        assert!(handle.is_lock_held_locally());
        assert_eq!(handle.check(), CheckResult::Free);
    }

    // ── handle / process surface ──────────────────────────────────────────

    #[test]
    fn lock_path_joins_the_config_home() {
        let dir = tempfile::tempdir().unwrap();
        let handle = LockHandle::new(env(dir.path(), "s1", 11));
        assert_eq!(
            handle.lock_path(),
            dir.path().join("computer-use.lock"),
            "filename is legacy-verbatim"
        );
    }

    #[test]
    fn handle_clone_shares_the_local_flag() {
        // The process-global getter hands out clones; a release through any of
        // them must clear the state every caller observes.
        let dir = tempfile::tempdir().unwrap();
        let handle = LockHandle::new(env(dir.path(), "s1", 11));
        let other = handle.clone();
        handle.try_acquire().unwrap();
        assert!(other.is_lock_held_locally());
        assert!(other.release());
        assert!(!handle.is_lock_held_locally());
    }

    #[test]
    fn session_id_change_is_observed_on_the_next_call() {
        // Resume/fork mutates the id, so the handle must not cache it.
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeEnv::new(dir.path(), "s1", 11);
        let handle = LockHandle::new(Arc::clone(&fake) as Arc<dyn LockEnv>);
        handle.try_acquire().unwrap();
        fake.set_session("s2");
        assert_eq!(
            handle.check(),
            CheckResult::Blocked {
                by: "s1".to_owned()
            }
        );
    }

    #[test]
    fn process_surface_round_trip_uses_the_installed_handle() {
        let dir = tempfile::tempdir().unwrap();
        let _guard = process_guard();
        clear_process_handle();
        set_process_handle(LockHandle::new(env(dir.path(), "proc-1", 7)));
        assert!(!is_lock_held_locally());
        assert_eq!(check_computer_use_lock(), CheckResult::Free);
        assert!(try_acquire_computer_use_lock().unwrap().is_acquired());
        assert!(is_lock_held_locally());
        assert_eq!(
            check_computer_use_lock(),
            CheckResult::HeldBySelf,
            "same session id on both sides"
        );
        assert!(release_computer_use_lock());
        assert!(!is_lock_held_locally());
        clear_process_handle();
    }

    #[test]
    fn process_blocked_arm_reports_the_other_session() {
        let dir = tempfile::tempdir().unwrap();
        let _guard = process_guard();
        clear_process_handle();
        // Owner keeps its own handle; ours is a different session id whose fake
        // probe reports the owner's pid alive.
        let owner = FakeEnv::with_running(dir.path(), "owner", 4242, vec![4242]);
        try_acquire_lock(&*owner, &|| {}).unwrap();
        let mine = FakeEnv::with_running(dir.path(), "mine", 11, vec![4242]);
        set_process_handle(LockHandle::new(Arc::clone(&mine) as Arc<dyn LockEnv>));
        assert_eq!(
            try_acquire_computer_use_lock().unwrap(),
            AcquireResult::Blocked {
                by: "owner".to_owned()
            }
        );
        assert!(
            !is_lock_held_locally(),
            "a failed acquire never flips the local gate"
        );
        clear_process_handle();
    }

    /// The process-wide environment lock from `test_support`. A module-local
    /// mutex around `CODENESS_CONFIG_DIR` does not serialise against the other
    /// modules that mutate the same variable, which is how two config tests came
    /// to fail under `cargo test --bin codeness` while passing alone.
    fn process_guard() -> std::sync::MutexGuard<'static, ()> {
        crate::test_support::process_env_guard()
    }

    #[test]
    fn system_env_config_home_honours_the_isolation_env_var() {
        let dir = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("CODENESS_CONFIG_DIR");
        let _guard = process_guard();
        // SAFETY: the guard above serialises every test in this binary that
        // writes CODENESS_CONFIG_DIR, the snapshot is taken before the write and
        // restored on every exit path, and the value points at a tempdir so no
        // test can reach the operator's real ~/.codeness.
        unsafe {
            std::env::set_var("CODENESS_CONFIG_DIR", dir.path());
        }
        let home = codeness_config_home();
        // SAFETY: restore the snapshot taken before the write.
        unsafe {
            match previous {
                Some(value) => std::env::set_var("CODENESS_CONFIG_DIR", value),
                None => std::env::remove_var("CODENESS_CONFIG_DIR"),
            }
        }
        assert_eq!(home, dir.path(), "the env var names the directory itself");
    }

    #[test]
    fn system_env_uses_the_shared_process_helpers() {
        let env = SystemLockEnv::new("sys-1");
        env.set_session_id("sys-2");
        assert_eq!(env.session_id(), "sys-2");
        assert_eq!(env.pid(), std::process::id() as i64);
        assert!(env.now_ms() > 0);
        // Liveness is deliberately not asserted here: it delegates to
        // `native_installer::is_process_running` + `SystemProcessProbe`, which
        // that lane's own tests cover. Asserting our pid is alive would make this
        // test depend on the host's process API instead of this module.
        assert!(!env.is_process_running(-1), "the pid <= 1 guard rejects -1");
        assert!(!env.is_process_running(0), "and 0");

        let fired = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&fired);
        let unregister = env.register_cleanup(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(env.cleanup_hook_count(), 1);
        unregister();
        assert_eq!(env.cleanup_hook_count(), 0);
        env.run_cleanup_functions();
        assert_eq!(
            fired.load(Ordering::SeqCst),
            0,
            "unregistered hook never ran"
        );

        let fired2 = Arc::clone(&fired);
        let keep = env.register_cleanup(Arc::new(move || {
            fired2.fetch_add(1, Ordering::SeqCst);
        }));
        env.run_cleanup_functions();
        assert_eq!(fired.load(Ordering::SeqCst), 1, "hooks are taken, not kept");
        env.run_cleanup_functions();
        assert_eq!(fired.load(Ordering::SeqCst), 1, "and a second run is empty");
        // The unregister handle is still live; dropping it without calling is fine.
        drop(keep);
    }

    #[test]
    fn system_handle_round_trip_writes_and_removes_a_real_file() {
        let dir = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("CODENESS_CONFIG_DIR");
        let _guard = process_guard();
        // SAFETY: same reasoning as the config-home test — serialised by the
        // named guard, snapshotted and restored, and pinned to a tempdir.
        unsafe {
            std::env::set_var("CODENESS_CONFIG_DIR", dir.path());
        }
        let env = Arc::new(SystemLockEnv::new("rt-1"));
        let handle = LockHandle::new(env);
        let acquired = handle.try_acquire().unwrap();
        let path = handle.lock_path();
        let body = fs::read_to_string(&path).ok();
        assert!(acquired.is_acquired());
        assert_eq!(path, dir.path().join(LOCK_FILENAME));
        let text = body.expect("lock file written");
        let parsed: serde_json::Value = serde_json::from_str(&text).expect("json body");
        assert_eq!(parsed["sessionId"], "rt-1");
        assert_eq!(parsed["pid"], std::process::id() as i64);
        assert!(parsed["acquiredAt"].is_number());
        let released = handle.release();
        // SAFETY: restore the snapshot.
        unsafe {
            match previous {
                Some(value) => std::env::set_var("CODENESS_CONFIG_DIR", value),
                None => std::env::remove_var("CODENESS_CONFIG_DIR"),
            }
        }
        assert!(released);
        assert!(!path.exists());
    }

    #[test]
    fn is_process_running_semantics_follow_the_legacy_catch() {
        let dir = tempfile::tempdir().unwrap();
        // Only pid 11 is "alive" in this fixture.
        let fake = FakeEnv::with_running(dir.path(), "s1", 11, vec![11]);
        assert!(fake.is_process_running(11));
        assert!(!fake.is_process_running(12));
        assert!(!fake.is_process_running(0), "legacy would probe pid 0");
    }

    #[test]
    fn constants_are_verbatim() {
        assert_eq!(LOCK_FILENAME, "computer-use.lock");
    }
}
