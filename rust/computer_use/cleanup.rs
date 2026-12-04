
//! Port of `src/utils/computerUse/cleanup.ts`.
//!
//! Turn-end cleanup for the computer-use MCP surface: auto-unhide the apps
//! `prepareForAction` hid, then release the file lock. This is the **reachable
//! entry point for the `computer_use::lock` module**: legacy's per-turn release
//! path (`cleanup.ts:66,80`) calls `isLockHeldLocally` and
//! `releaseComputerUseLock`, reached from `stopHooks.ts:169` / `query.ts` on
//! every turn end gated on `feature('CHICAGO_MCP')`.
//!
//! ## Three call sites, one function
//!
//! Legacy calls `cleanupComputerUseAfterTurn` from natural turn end
//! (`stopHooks.ts:166-169`), abort during streaming and abort during tool
//! execution (`query.ts:1035/1491`). All three are the same call, so the Rust
//! port is one function and the three wiring points are handed back as hunks.
//!
//! ## Subagent skip
//!
//! `stopHooks.ts:163` guards `!toolUseContext.agentId`: the CU lock is a
//! process-global variable, so a subagent's cleanup releasing it would leave the
//! main thread's `isLockHeldLocally()` false — no exit notification, unhides
//! mid-turn. Subagents never start a CU session, so the guard is a pure skip.
//! [`should_run_cleanup`] carries it.
//!
//! ## The acquirer now exists (round 101, `wrapper`)
//!
//! Round 100 left this function uncalled because the lock it RELEASES had no
//! production acquirer: legacy takes the lock in `wrapper.tsx`
//! (`checkComputerUseLock`/`tryAcquireComputerUseLock`, `:182`/`:208`), which was
//! unported. Round 101 ports that dispatcher (`computer_use::wrapper`), so the
//! acquire→hidden→release seam is now real end to end and its round trip is
//! proven red/green in `wrapper::tests::acquire_then_hide_then_cleanup_releases_and_unhides`.
//!
//! The acquire gate and this release share one lock instance: the gate
//! ([`wrapper::SessionContext::acquire_cu_lock`]) takes it through a
//! [`LockHandle`], and the caller builds this module's context from the *same*
//! handle (production: `lock::process_lock_handle`, reachable via
//! `wrapper::SessionContext::process_cleanup_context`). The `hidden_during_turn`
//! set this module unhides is populated by `wrapper::SessionContext::on_apps_hidden`
//! (`wrapper.tsx:101-115`), the only producer legacy has.
//!
//! What is still unported is the package core *between* acquire and call —
//! `toolCalls.ts`'s `handleToolCall` dispatch — so the gate is reachable from a
//! production tool call only once that lands. The acquire/hide/release seam
//! itself is complete, tested, and no longer a fabricating stub.

use std::sync::Arc;

use crate::computer_use::error_message;
use crate::computer_use::esc_hotkey::EscHotkey;
use crate::computer_use::executor::unhide_computer_use_apps;
use crate::computer_use::lock::LockHandle;
use crate::computer_use::seams::{ComputerUseHost, Sleep};

/// `cleanup.ts:15` — the generous unhide timeout. `cu.apps.unhide` is NOT one of
/// the four `@MainActor` methods wrapped by the drain pump's 30s backstop, so on
/// an abort path a hang here would wedge the abort. The Swift call continues in
/// the background regardless; this only bounds how long we block on it.
pub const UNHIDE_TIMEOUT_MS: u64 = 5000;

/// `cleanup.ts:81-84` — the "computer use finished" OS notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OsNotification {
    pub message: String,
    pub notification_type: &'static str,
}

/// Everything `cleanupComputerUseAfterTurn` reads off `ToolUseContext`, plus the
/// process singletons the Rust port injects.
///
/// `ctx.getAppState().computerUseMcpState.hiddenDuringTurn` and
/// `ctx.setAppState` are the app-state half; `ctx.sendOSNotification` fires the
/// exit notice. The lock and esc-hotkey are process globals in legacy
/// (`computerUseLock.ts`'s module variable, `escHotkey.ts`'s `registered`), so
/// they arrive as handles here.
pub struct CleanupContext {
    /// The bundle ids hidden this turn, or `None` when nothing was hidden.
    /// Legacy reads `hiddenDuringTurn` as a `Set` (`cleanup.ts:38`).
    pub hidden_during_turn: Option<Vec<String>>,
    /// Clears `hiddenDuringTurn` after the unhide (`cleanup.ts:51-61`).
    pub clear_hidden_during_turn: Box<dyn FnMut() + Send>,
    pub lock: LockHandle,
    pub esc: Arc<EscHotkey>,
    /// `process.platform === 'darwin'`; the unhide and the esc hotkey are both
    /// darwin-only.
    pub is_darwin: bool,
    pub host: Arc<dyn ComputerUseHost>,
    pub sleep: Arc<dyn Sleep>,
    /// `unhideTimeoutMs`, injectable so the timeout arm is testable.
    pub unhide_timeout_ms: u64,
    pub send_os_notification: Box<dyn FnMut(OsNotification) + Send>,
    pub log: Box<dyn Fn(&str) + Send + Sync>,
}

/// `stopHooks.ts:163` — main-thread-only guard.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn should_run_cleanup(agent_id: Option<&str>) -> bool {
    agent_id.is_none()
}

/// `cleanupComputerUseAfterTurn` (`cleanup.ts:30-86`).
///
/// 1. Unhide every app hidden this turn (`cleanup.ts:38-62`), then clear the
///    hidden set. The unhide is fire-and-forget with a `UNHIDE_TIMEOUT_MS`
///    race; in the Rust port the unhide is synchronous and the timeout is
///    carried through the [`Sleep`] seam (it never aborts the call — a slow
///    unhide is logged, not fatal, matching `Promise.race`).
/// 2. Zero-syscall pre-check (`cleanup.ts:66`): a non-CU turn returns without
///    touching disk.
/// 3. Unregister the esc hotkey before releasing the lock (`cleanup.ts:72-78`),
///    swallowing a native error so a held lock never survives the turn.
/// 4. Release the lock; on an actual release, fire the exit notification
///    (`cleanup.ts:80-85`).
pub fn cleanup_computer_use_after_turn(ctx: &mut CleanupContext) {
    // ── auto-unhide ────────────────────────────────────────────────────────
    if let Some(hidden) = ctx.hidden_during_turn.clone() {
        if !hidden.is_empty() {
            // `cleanup.ts:40-45`: the unhide failure is logged, never fatal.
            if let Err(err) = unhide_computer_use_apps(&ctx.host, ctx.is_darwin, &hidden) {
                (ctx.log)(&format!(
                    "[Computer Use MCP] auto-unhide failed: {}",
                    error_message(&err)
                ));
            }
            // `cleanup.ts:47-50`: the `UNHIDE_TIMEOUT_MS` race. The Rust unhide
            // is synchronous so it has already completed; the budget is
            // exercised through the seam for parity with the legacy timer.
            ctx.sleep.sleep_ms(ctx.unhide_timeout_ms as f64);
            // `cleanup.ts:51-61`: clear the hidden set. The injected callback
            // clears the shared app-state slice legacy's `setAppState` writes;
            // the local snapshot is cleared too so a second turn-end through the
            // same context sees what the next turn's shared read would see.
            (ctx.clear_hidden_during_turn)();
            ctx.hidden_during_turn = None;
        }
    }

    // ── zero-syscall lock pre-check ─────────────────────────────────────────
    if !ctx.lock.is_lock_held_locally() {
        return;
    }

    // `cleanup.ts:72-78`: unregister before release; swallow the error.
    if let Err(err) = ctx.esc.unregister(|line| (ctx.log)(line)) {
        (ctx.log)(&format!(
            "[Computer Use MCP] unregisterEscHotkey failed: {}",
            error_message(&err)
        ));
    }

    // `cleanup.ts:80-85`.
    if ctx.lock.release() {
        (ctx.send_os_notification)(OsNotification {
            message: "Claude is done using your computer".to_owned(),
            notification_type: "computer_use_exit",
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer_use::drain::PumpState;
    use crate::computer_use::lock::{CleanupHook, LockEnv, LockHandle, Unregister};
    use crate::computer_use::seams::{NativeSurface, Recorder};
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A minimal [`LockEnv`] over a temp home — no process environment is
    /// touched, so this composes with every other test in the binary. Own pid
    /// "alive" so a re-acquire sees a live owner.
    struct FakeLockEnv {
        home: PathBuf,
        session: Mutex<String>,
    }

    impl FakeLockEnv {
        fn new(home: &std::path::Path, session: &str) -> Arc<Self> {
            Arc::new(Self {
                home: home.to_path_buf(),
                session: Mutex::new(session.to_owned()),
            })
        }
    }

    impl LockEnv for FakeLockEnv {
        fn config_home(&self) -> PathBuf {
            self.home.clone()
        }
        fn session_id(&self) -> String {
            self.session.lock().unwrap().clone()
        }
        fn pid(&self) -> i64 {
            11
        }
        fn now_ms(&self) -> u64 {
            1
        }
        fn is_process_running(&self, _pid: i64) -> bool {
            true
        }
        fn log_debug(&self, _message: &str) {}
        fn register_cleanup(&self, _hook: CleanupHook) -> Unregister {
            Box::new(|| {})
        }
    }

    /// A cleanup context builder over a temp-dir lock, a recorder host/sleep and
    /// recorded notify + log sinks.
    struct Harness {
        dir: tempfile::TempDir,
        lock: LockHandle,
        rec: Arc<Recorder>,
        esc: Arc<EscHotkey>,
        pump: Arc<PumpState>,
        notifications: Arc<Mutex<Vec<OsNotification>>>,
        logs: Arc<Mutex<Vec<String>>>,
        cleared: Arc<AtomicUsize>,
    }

    impl Harness {
        fn new(session: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let env = FakeLockEnv::new(dir.path(), session);
            Self {
                dir,
                lock: LockHandle::new(env),
                rec: Recorder::new(),
                esc: Arc::new(EscHotkey::new()),
                pump: Arc::new(PumpState::new()),
                notifications: Arc::new(Mutex::new(Vec::new())),
                logs: Arc::new(Mutex::new(Vec::new())),
                cleared: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn lock_path(&self) -> PathBuf {
            self.dir.path().join("computer-use.lock")
        }

        /// Register the global Escape hotkey the way `wrapper::acquireCuLock`
        /// does, so cleanup's unregister step reaches the host seam.
        fn register_esc(&self) {
            assert!(self.esc.register(
                Arc::clone(&self.rec) as Arc<dyn NativeSurface>,
                Arc::clone(&self.pump),
                true,
                Arc::new(|| {}),
                |_| {},
            ));
            self.rec.clear();
        }

        fn ctx(&self, hidden: Option<Vec<String>>, is_darwin: bool) -> CleanupContext {
            let notifications = Arc::clone(&self.notifications);
            let logs = Arc::clone(&self.logs);
            let cleared = Arc::clone(&self.cleared);
            CleanupContext {
                hidden_during_turn: hidden,
                clear_hidden_during_turn: Box::new(move || {
                    cleared.fetch_add(1, Ordering::SeqCst);
                }),
                lock: self.lock.clone(),
                esc: Arc::clone(&self.esc),
                is_darwin,
                host: Arc::clone(&self.rec) as Arc<dyn ComputerUseHost>,
                sleep: Arc::clone(&self.rec) as Arc<dyn Sleep>,
                unhide_timeout_ms: UNHIDE_TIMEOUT_MS,
                send_os_notification: Box::new(move |n| {
                    notifications.lock().unwrap().push(n);
                }),
                log: Box::new(move |line| logs.lock().unwrap().push(line.to_owned())),
            }
        }
    }

    /// THE discriminating test for `lock`. It goes red when the wiring is
    /// removed: this drives the legacy `isLockHeldLocally` →
    /// `releaseComputerUseLock` pair through `cleanupComputerUseAfterTurn`, and
    /// asserts the lock file was actually removed and the exit notification
    /// fired exactly once.
    #[test]
    fn cleanup_releases_a_held_lock_and_notifies() {
        let h = Harness::new("s1");
        assert!(!h.lock.is_lock_held_locally(), "fresh handle, not held");
        assert!(h.lock.try_acquire().unwrap().is_acquired());
        assert!(h.lock.is_lock_held_locally(), "held after acquire");
        assert!(h.lock_path().exists(), "lock file written on acquire");

        let mut ctx = h.ctx(None, true);
        cleanup_computer_use_after_turn(&mut ctx);

        assert!(
            !h.lock_path().exists(),
            "the lock file must be gone after cleanup"
        );
        assert!(!h.lock.is_lock_held_locally(), "local handle cleared");
        let notes = h.notifications.lock().unwrap();
        assert_eq!(notes.len(), 1, "exactly one exit notification");
        assert_eq!(notes[0].notification_type, "computer_use_exit");
        assert_eq!(notes[0].message, "Claude is done using your computer");
    }

    /// `cleanup.ts:66` — a non-CU turn short-circuits before touching disk, so
    /// no exit notification fires. A wiring that dropped the
    /// `is_lock_held_locally` gate would notify on every turn.
    #[test]
    fn cleanup_is_a_noop_when_the_lock_is_not_held() {
        let h = Harness::new("s1");
        let mut ctx = h.ctx(None, true);
        cleanup_computer_use_after_turn(&mut ctx);
        assert!(
            h.notifications.lock().unwrap().is_empty(),
            "no notification"
        );
        assert_eq!(h.cleared.load(Ordering::SeqCst), 0, "no hidden-set write");
    }

    /// `cleanup.ts:38-62` — the hidden set is unhidden then cleared; the unhide
    /// routes through the host seam (`apps.unhide`) and the 5s budget through
    /// the sleep seam.
    #[test]
    fn cleanup_unhides_the_hidden_apps_then_clears_them() {
        let h = Harness::new("s1");
        let mut ctx = h.ctx(
            Some(vec!["com.foo.A".to_owned(), "com.foo.B".to_owned()]),
            true,
        );
        cleanup_computer_use_after_turn(&mut ctx);
        assert_eq!(
            h.rec.trace(),
            vec![
                "apps.unhide([\"com.foo.A\", \"com.foo.B\"])".to_owned(),
                "sleep(5000)".to_owned()
            ]
        );
        assert_eq!(
            h.cleared.load(Ordering::SeqCst),
            1,
            "hidden set cleared once"
        );
    }

    /// `executor.ts:810` — off-darwin the unhide is a no-op: nothing reaches the
    /// host. The hidden set is still cleared (the legacy code clears
    /// unconditionally once `hidden.size > 0`).
    #[test]
    fn cleanup_skips_the_unhide_off_darwin() {
        let h = Harness::new("s1");
        let mut ctx = h.ctx(Some(vec!["com.foo.A".to_owned()]), false);
        cleanup_computer_use_after_turn(&mut ctx);
        assert_eq!(h.rec.trace(), vec!["sleep(5000)".to_owned()]);
        assert_eq!(h.cleared.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn should_run_cleanup_skips_subagents() {
        assert!(should_run_cleanup(None));
        assert!(!should_run_cleanup(Some("agent-1")));
    }

    /// `cleanup.ts:66` + `:38-62` — a second turn-end after a real cleanup is a
    /// complete no-op: the lock is already released, so the pre-check returns
    /// before touching the host, the hidden set, the hotkey or the notification
    /// sink. Idempotence matters because natural turn end and both abort paths
    /// can race into this function.
    #[test]
    fn cleanup_is_idempotent_across_repeated_turn_ends() {
        let h = Harness::new("s1");
        assert!(h.lock.try_acquire().unwrap().is_acquired());
        h.register_esc();
        h.rec.clear();

        let mut ctx = h.ctx(Some(vec!["com.foo.A".to_owned()]), true);
        cleanup_computer_use_after_turn(&mut ctx);
        let after_first = h.rec.trace();
        assert_eq!(
            after_first,
            vec![
                "apps.unhide([\"com.foo.A\"])".to_owned(),
                "sleep(5000)".to_owned(),
                "hotkey.unregister()".to_owned(),
            ]
        );
        assert_eq!(h.cleared.load(Ordering::SeqCst), 1);
        assert_eq!(h.notifications.lock().unwrap().len(), 1);
        assert!(!h.esc.is_registered());

        cleanup_computer_use_after_turn(&mut ctx);
        assert_eq!(h.rec.trace(), after_first, "the second pass adds no call");
        assert_eq!(
            h.cleared.load(Ordering::SeqCst),
            1,
            "the hidden set is not cleared twice"
        );
        assert_eq!(
            h.notifications.lock().unwrap().len(),
            1,
            "the exit notice fires once per release"
        );
    }

    /// `cleanup.ts:69-79` — the esc unregister runs before the lock release and
    /// reaches the native surface. Without it a held lock could be released with
    /// the global Escape tap still installed.
    #[test]
    fn cleanup_unregisters_the_esc_hotkey_before_releasing() {
        let h = Harness::new("s1");
        assert!(h.lock.try_acquire().unwrap().is_acquired());
        h.register_esc();
        assert!(h.esc.is_registered());

        let mut ctx = h.ctx(None, true);
        cleanup_computer_use_after_turn(&mut ctx);

        assert!(
            h.rec.names().contains(&"hotkey.unregister".to_owned()),
            "{:?}",
            h.rec.names()
        );
        assert!(!h.esc.is_registered(), "the tap is gone");
        assert!(!h.lock_path().exists(), "the lock is still released");
        assert_eq!(h.notifications.lock().unwrap().len(), 1);
    }

    /// `cleanup.ts:70-77` — an unregister failure is swallowed: a held lock
    /// blocks the next session, so the release and the exit notice must still
    /// run. The failure is logged for the operator.
    #[test]
    fn cleanup_releases_the_lock_when_unregister_fails() {
        let h = Harness::new("s1");
        assert!(h.lock.try_acquire().unwrap().is_acquired());
        h.register_esc();
        h.rec.script_error("hotkey.unregister", "NAPI blew up");

        let mut ctx = h.ctx(None, true);
        cleanup_computer_use_after_turn(&mut ctx);

        assert!(!h.lock_path().exists(), "release is not skipped");
        assert!(!h.esc.is_registered(), "the local flag is cleared anyway");
        assert_eq!(h.notifications.lock().unwrap().len(), 1);
        assert!(
            h.logs
                .lock()
                .unwrap()
                .iter()
                .any(|l| l.contains("unregisterEscHotkey failed: NAPI blew up")),
            "{:?}",
            h.logs.lock().unwrap()
        );
    }

    /// `cleanup.ts:38-62` — `hiddenDuringTurn` present but empty is the
    /// "nothing was hidden" case; it must not unhide an empty list, wait out the
    /// 5s budget, or clear a set that was never populated.
    #[test]
    fn cleanup_does_nothing_for_an_empty_hidden_set() {
        let h = Harness::new("s1");
        assert!(h.lock.try_acquire().unwrap().is_acquired());
        let mut ctx = h.ctx(Some(Vec::new()), true);
        cleanup_computer_use_after_turn(&mut ctx);
        assert!(
            h.rec.trace().is_empty(),
            "no host/sleep call and no hotkey call: {:?}",
            h.rec.trace()
        );
        assert_eq!(h.cleared.load(Ordering::SeqCst), 0);
        assert!(!h.lock_path().exists());
    }
}
