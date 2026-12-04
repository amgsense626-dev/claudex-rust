
//! Port of `src/utils/computerUse/escHotkey.ts`.
//!
//! A global Escape-to-abort. While registered, Escape is consumed system-wide,
//! which is prompt-injection defence: a model-driven action cannot dismiss a
//! permission dialog by pressing Escape. Lifecycle is pinned to the lock —
//! register on a *fresh* acquire (`wrapper.tsx`'s `acquireCuLock`), unregister on
//! release (`cleanup.ts`) — and because the tap's `CFRunLoopSource` sits in
//! `.defaultMode` on the main run loop, the registration holds a drain-pump
//! retain for its whole lifetime.
//!
//! Four behaviours are load-bearing and tested here:
//! 1. darwin-only (`escHotkey.ts:26`) — a non-mac host returns `false` and never
//!    touches the pump or the host;
//! 2. idempotence (`:27`) — a second register returns `true` without a second
//!    `retainPump`, which would otherwise leak a pump reference no release
//!    balances;
//! 3. a `false` from `registerEscape` (`:29-34`) logs and returns `false`
//!    **without** retaining — `CGEvent.tapCreate` failed, usually a missing
//!    Accessibility grant. Computer use still works, just without the abort;
//! 4. `releasePump()` runs in a `finally` (`:43-49`), so a throwing native
//!    `unregister()` still drops the pump and still clears `registered`.
//!
//! [`EscHotkey::notify_expected_escape`] is the hole punched for
//! model-synthesized Escapes: the executor's `key("escape")` calls it before
//! posting the event so the tap does not read the model's own keypress as a user
//! abort. Swift schedules a 100ms decay so a CGEvent that never reaches the
//! callback does not eat the user's next Escape.

use std::sync::{Arc, Mutex};

use crate::computer_use::drain::{PumpState, release_pump, retain_pump};
use crate::computer_use::seams::NativeSurface;

/// `escHotkey.ts:23` — the module-level `registered` flag, plus the two handles
/// the register path needs in order to release them symmetrically.
pub struct EscHotkey {
    state: Mutex<Inner>,
}

struct Inner {
    registered: bool,
    host: Option<Arc<dyn NativeSurface>>,
    pump: Option<Arc<PumpState>>,
    /// The callback the tap holds. Retained so a test can fire the abort exactly
    /// the way the native layer would.
    on_escape: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for EscHotkey {
    fn default() -> Self {
        Self {
            state: Mutex::new(Inner {
                registered: false,
                host: None,
                pump: None,
                on_escape: None,
            }),
        }
    }
}

impl EscHotkey {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `registered` (`escHotkey.ts:23`).
    pub fn is_registered(&self) -> bool {
        self.state().registered
    }

    /// `escHotkey.ts:25-39`.
    ///
    /// Returns whether Escape will abort the turn. `false` off-darwin, or when
    /// the native `registerEscape` reported failure.
    ///
    /// `log` receives the two legacy debug lines verbatim (`[cu-esc] registered`,
    /// `[cu-esc] registerEscape returned false`); the caller routes them to
    /// `logForDebugging`, which is why it is a callback rather than an
    /// `eprintln!` — the level differs between the two sites
    /// (`warn` at `:32`, default at `:37`).
    pub fn register(
        &self,
        host: Arc<dyn NativeSurface>,
        pump: Arc<PumpState>,
        is_darwin: bool,
        on_escape: Arc<dyn Fn() + Send + Sync>,
        mut log: impl FnMut(&str),
    ) -> bool {
        if !is_darwin {
            // `escHotkey.ts:26` — the platform guard runs *before* the
            // `registered` check, so a repeat call off-darwin cannot report a
            // success it never earned.
            return false;
        }
        if self.is_registered() {
            // `escHotkey.ts:27` — true, and critically no second retain.
            return true;
        }
        if !host.register_escape(Arc::clone(&on_escape)) {
            log("[cu-esc] registerEscape returned false");
            return false;
        }
        retain_pump(&pump);
        {
            let mut state = self.state();
            state.registered = true;
            state.host = Some(host);
            state.pump = Some(pump);
            state.on_escape = Some(on_escape);
        }
        log("[cu-esc] registered");
        true
    }

    /// `escHotkey.ts:41-50`.
    ///
    /// The native error is *returned*, not swallowed: this function models the
    /// hotkey module, while `cleanup.ts:70-77` is the caller that swallows (a held
    /// lock blocks the next session, so a NAPI unregister failure must not prevent
    /// the release). What the `finally` guarantees is that the pump reference
    /// drops and the flag clears either way.
    pub fn unregister(&self, mut log: impl FnMut(&str)) -> Result<(), String> {
        if !self.is_registered() {
            // Idempotent — no-ops if registration failed at acquire
            // (`cleanup.ts:69`'s comment).
            return Ok(());
        }
        let (host, pump) = {
            let state = self.state();
            (state.host.clone(), state.pump.clone())
        };

        let mut result = Ok(());
        if let Some(host) = host.as_ref() {
            result = host.unregister_hotkey();
        }
        // `finally` (`escHotkey.ts:45-49`): release, clear, log — even on throw.
        if let Some(pump) = pump {
            release_pump(&pump);
        }
        {
            let mut state = self.state();
            state.registered = false;
            state.host = None;
            state.pump = None;
            state.on_escape = None;
        }
        log("[cu-esc] unregistered");
        result
    }

    /// `escHotkey.ts:52-55` — no-op when not registered, so the executor can call
    /// it on every bare-Escape keypress with no platform check of its own.
    pub fn notify_expected_escape(&self) {
        if !self.is_registered() {
            return;
        }
        if let Some(host) = self.state().host.clone() {
            host.notify_expected_escape();
        }
    }

    /// Fire the registered Escape callback, the way the CGEventTap would.
    /// Returns false when nothing is registered. Production never calls this;
    /// the tests use it to prove the abort callback is the one that was passed
    /// in, and that it survives registration.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn fire_escape(&self) -> bool {
        // Clone then drop the guard before calling: `std::sync::Mutex` is not
        // reentrant, and the callback is free to call back into this type (the
        // production callback aborts the turn, which reaches `cleanup`).
        let callback = {
            let state = self.state();
            if !state.registered {
                return false;
            }
            state.on_escape.clone()
        };
        match callback {
            Some(cb) => {
                cb();
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer_use::seams::Recorder;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Log(Vec<String>);
    impl Log {
        fn sink(&mut self) -> impl FnMut(&str) {
            move |line: &str| self.0.push(line.to_owned())
        }
    }

    fn recorder() -> Arc<Recorder> {
        Recorder::new()
    }

    fn count_hits() -> (Arc<AtomicUsize>, Arc<dyn Fn() + Send + Sync>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let shared = Arc::clone(&hits);
        let cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            shared.fetch_add(1, Ordering::SeqCst);
        });
        (hits, cb)
    }

    #[test]
    fn off_darwin_register_is_false_and_touches_nothing() {
        // `escHotkey.ts:26`.
        let rec = recorder();
        let pump = Arc::new(PumpState::new());
        let hotkey = EscHotkey::new();
        let (_, cb) = count_hits();
        let mut log = Log(Vec::new());
        assert!(
            !hotkey.register(
                Arc::clone(&rec) as Arc<dyn NativeSurface>,
                Arc::clone(&pump),
                false,
                cb,
                log.sink()
            ),
            "non-mac hosts report no Escape abort"
        );
        assert_eq!(rec.names(), Vec::<String>::new(), "no native call at all");
        assert_eq!(pump.pending(), 0, "no pump retain");
        assert!(!hotkey.is_registered());
        assert!(log.0.is_empty(), "no log on the platform guard");
    }

    #[test]
    fn register_retains_the_pump_once_and_logs() {
        // `escHotkey.ts:28-38`.
        let rec = recorder();
        let pump = Arc::new(PumpState::new());
        let hotkey = EscHotkey::new();
        let (hits, cb) = count_hits();
        let mut log = Log(Vec::new());
        assert!(hotkey.register(
            Arc::clone(&rec) as Arc<dyn NativeSurface>,
            Arc::clone(&pump),
            true,
            cb,
            log.sink()
        ));
        assert_eq!(rec.names(), vec!["hotkey.registerEscape"]);
        assert_eq!(
            pump.pending(),
            1,
            "the tap's CFRunLoopSource needs the pump"
        );
        assert!(pump.is_running());
        assert_eq!(log.0, vec!["[cu-esc] registered"]);
        assert!(hotkey.is_registered());

        // Escape actually reaches the callback wrapper.tsx passed in
        // (`tuc().abortController.abort()`).
        assert!(hotkey.fire_escape());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn double_register_is_true_without_a_second_retain() {
        // `escHotkey.ts:27` — the leak this prevents is a pump reference the
        // single unregister cannot balance.
        let rec = recorder();
        let pump = Arc::new(PumpState::new());
        let hotkey = EscHotkey::new();
        let (_, cb) = count_hits();
        let mut log = Log(Vec::new());
        assert!(hotkey.register(
            Arc::clone(&rec) as Arc<dyn NativeSurface>,
            Arc::clone(&pump),
            true,
            Arc::clone(&cb),
            log.sink()
        ));
        assert!(hotkey.register(
            rec as Arc<dyn NativeSurface>,
            Arc::clone(&pump),
            true,
            cb,
            log.sink()
        ));
        assert_eq!(pump.pending(), 1, "still one reference");
        assert_eq!(pump.start_count(), 1);
        assert_eq!(log.0.len(), 1, "the second call logs nothing");
    }

    #[test]
    fn failed_tap_create_does_not_retain_and_warns_with_the_legacy_line() {
        // `escHotkey.ts:29-34` — `registerEscape` returned false.
        let rec = recorder();
        rec.script("hotkey.registerEscape", serde_json::json!(false));
        let pump = Arc::new(PumpState::new());
        let hotkey = EscHotkey::new();
        let (_, cb) = count_hits();
        let mut log = Log(Vec::new());
        assert!(!hotkey.register(
            rec.clone() as Arc<dyn NativeSurface>,
            Arc::clone(&pump),
            true,
            cb,
            log.sink()
        ));
        assert_eq!(pump.pending(), 0, "no retain on a failed tap");
        assert!(!hotkey.is_registered());
        assert_eq!(log.0, vec!["[cu-esc] registerEscape returned false"]);
        assert!(!hotkey.fire_escape(), "nothing to fire");
    }

    #[test]
    fn unregister_releases_the_pump_and_logs() {
        let rec = recorder();
        let pump = Arc::new(PumpState::new());
        let hotkey = EscHotkey::new();
        let (_, cb) = count_hits();
        let mut log = Log(Vec::new());
        hotkey.register(
            Arc::clone(&rec) as Arc<dyn NativeSurface>,
            Arc::clone(&pump),
            true,
            cb,
            log.sink(),
        );
        assert!(hotkey.unregister(log.sink()).is_ok());
        assert_eq!(pump.pending(), 0);
        assert!(!pump.is_running());
        assert!(!hotkey.is_registered());
        assert_eq!(log.0, vec!["[cu-esc] registered", "[cu-esc] unregistered"]);
        assert!(rec.names().contains(&"hotkey.unregister".to_owned()));
    }

    #[test]
    fn unregister_is_idempotent() {
        // `cleanup.ts:69` — "no-ops if registration failed at acquire".
        let hotkey = EscHotkey::new();
        let mut log = Log(Vec::new());
        assert!(hotkey.unregister(log.sink()).is_ok());
        assert!(log.0.is_empty(), "nothing registered, nothing logged");
    }

    #[test]
    fn a_throwing_native_unregister_still_drops_the_pump() {
        // The `finally` at `escHotkey.ts:43-49`: the error propagates (this module
        // is not the one that swallows) but the pump and flag are clean.
        let rec = recorder();
        let pump = Arc::new(PumpState::new());
        let hotkey = EscHotkey::new();
        let (_, cb) = count_hits();
        let mut log = Log(Vec::new());
        hotkey.register(
            Arc::clone(&rec) as Arc<dyn NativeSurface>,
            Arc::clone(&pump),
            true,
            cb,
            log.sink(),
        );
        rec.script_error("hotkey.unregister", "NAPI blew up");
        let err = hotkey.unregister(log.sink()).unwrap_err();
        assert_eq!(err, "NAPI blew up");
        assert_eq!(pump.pending(), 0, "pump released despite the throw");
        assert!(!pump.is_running());
        assert!(!hotkey.is_registered());
        assert_eq!(log.0.last().unwrap(), "[cu-esc] unregistered");
    }

    #[test]
    fn notify_expected_escape_is_a_noop_until_registered() {
        // `escHotkey.ts:53`.
        let rec = recorder();
        let hotkey = EscHotkey::new();
        hotkey.notify_expected_escape();
        assert!(rec.names().is_empty());

        let pump = Arc::new(PumpState::new());
        let (_, cb) = count_hits();
        let mut log = Log(Vec::new());
        hotkey.register(
            Arc::clone(&rec) as Arc<dyn NativeSurface>,
            pump,
            true,
            cb,
            log.sink(),
        );
        hotkey.notify_expected_escape();
        assert_eq!(
            rec.names(),
            vec!["hotkey.registerEscape", "hotkey.notifyExpectedEscape"]
        );
    }

    #[test]
    fn a_re_register_after_unregister_works_again() {
        let rec = recorder();
        let pump = Arc::new(PumpState::new());
        let hotkey = EscHotkey::new();
        let mut log = Log(Vec::new());
        let (_, cb) = count_hits();
        hotkey.register(
            Arc::clone(&rec) as Arc<dyn NativeSurface>,
            Arc::clone(&pump),
            true,
            Arc::clone(&cb),
            log.sink(),
        );
        // `hotkey.unregister` returns a Result; the ok path is what this test
        // exercises, so the value is explicitly discarded rather than dropped
        // unexamined.
        assert!(hotkey.unregister(log.sink()).is_ok());
        assert!(hotkey.register(
            rec as Arc<dyn NativeSurface>,
            Arc::clone(&pump),
            true,
            cb,
            log.sink()
        ));
        assert_eq!(pump.pending(), 1);
        assert_eq!(pump.start_count(), 2, "the interval was restarted");
    }

    #[test]
    fn off_darwin_unregister_still_works_on_a_stale_flag() {
        // Sequence the platform guard makes impossible on one host but which the
        // type must survive: unregister when nothing is held.
        let hotkey = EscHotkey::new();
        let mut log = Log(Vec::new());
        assert!(hotkey.unregister(log.sink()).is_ok());
        assert!(hotkey.escape_callback_is_none());
    }

    impl EscHotkey {
        fn escape_callback_is_none(&self) -> bool {
            self.state().on_escape.is_none()
        }
    }
}
