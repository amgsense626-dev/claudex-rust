
//! Port of `src/utils/computerUse/inputLoader.ts`.
//!
//! Legacy's module exports a discriminated union — `{isSupported: false}` or the
//! full `ComputerUseInputAPI` — and the loader throws the moment it sees the
//! false arm, so every downstream caller gets a bare API without re-checking
//! (`inputLoader.ts:12-16`). Two things are ported: that one-time narrowing, and
//! the memoization behind it.
//!
//! The `COMPUTER_USE_INPUT_NODE_PATH` note at `inputLoader.ts:9-11` is a
//! `require()` resolution detail (a path baked by `build-with-plugins.ts` on
//! darwin targets, falling through to the `prebuilds/` path otherwise) with no
//! Rust analogue, so it is not represented.
//!
//! What is *not* delivered by anything in this lane: a working keypress. The
//! module's own doc comment says `key()`/`keys()` dispatch enigo work onto
//! `DispatchQueue.main` and block a tokio worker on a channel, which hangs unless
//! the caller is inside `drainRunLoop`. The executor honours that contract and it
//! is tested here — but the calls go to a recorder, never to a real input sink.
//!
//! ## Reachability (measured, round 120)
//!
//! `inputLoader.ts:22-29` loads `@ant/computer-use-input`, whose only legacy
//! consumer was the darwin backend (`platforms/darwin.ts:22`). That backend is
//! deleted with the non-Windows targets, and a measurement of this tree finds
//! **no other caller** of [`InputLoader`], [`input_loader`],
//! [`install_input_loader`] or [`INPUT_UNSUPPORTED`] outside this file, so the
//! Windows executor's input goes through `platforms::PlatformInput` and the
//! win32 scripts instead. What remains here is the loader *contract* with its
//! own tests; nothing in production installs the slot on this target.

use std::sync::{Arc, OnceLock};

use crate::computer_use::seams::InputSink;

/// `inputLoader.ts:27` — verbatim.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const INPUT_UNSUPPORTED: &str = "@ant/computer-use-input is not supported on this platform";

/// Narrowed, memoized input handle.
#[derive(Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct InputLoader {
    inner: OnceLock<Result<Arc<dyn InputSink>, String>>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl InputLoader {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Self {
        Self::default()
    }

    /// `requireComputerUseInput()` for a module that reported itself supported.
    /// The `Ok`/`Err` result is cached after the first call, exactly as legacy's
    /// `cached` assignment inside the `if (!input.isSupported) throw` shape
    /// caches only the success path.
    pub fn from_module(is_supported: bool, sink: Arc<dyn InputSink>) -> Self {
        let loader = Self::default();
        let _ = loader.inner.set(if is_supported {
            Ok(sink)
        } else {
            Err(INPUT_UNSUPPORTED.to_owned())
        });
        loader
    }

    /// `inputLoader.ts:22-30`.
    pub fn require(&self) -> Result<Arc<dyn InputSink>, String> {
        match self.inner.get() {
            None => Err(INPUT_UNSUPPORTED.to_owned()),
            Some(Ok(sink)) => Ok(Arc::clone(sink)),
            Some(Err(message)) => Err(message.clone()),
        }
    }

    /// Whether the narrowing succeeded, which is what `isSupported` meant.
    pub fn is_supported(&self) -> bool {
        matches!(self.inner.get(), Some(Ok(_)))
    }
}

/// The process-wide handle slot (`inputLoader.ts:6`'s module-level `cached`).
/// Empty until a caller installs one, which is why [`input_loader`] returns the
/// legacy error instead of panicking: a fresh [`InputLoader`] reports
/// unsupported.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn process_slot() -> &'static OnceLock<Arc<InputLoader>> {
    static SLOT: OnceLock<OnceLock<Arc<InputLoader>>> = OnceLock::new();
    SLOT.get_or_init(OnceLock::new)
}

/// The installed handle, or a shared empty one.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn input_loader() -> Arc<InputLoader> {
    static EMPTY: OnceLock<Arc<InputLoader>> = OnceLock::new();
    match process_slot().get() {
        Some(loader) => Arc::clone(loader),
        None => Arc::clone(EMPTY.get_or_init(|| Arc::new(InputLoader::new()))),
    }
}

/// Install the process-wide input handle. Returns false if one is already set —
/// legacy's `if (cached) return cached` semantics.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn install_input_loader(loader: Arc<InputLoader>) -> bool {
    process_slot().set(loader).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer_use::seams::{KeyAction, Recorder, UnavailableInput};

    /// Serialise every test that touches [`process_slot`].
    ///
    /// cargo runs one target's tests on threads inside a single process, so a
    /// process-global `OnceLock` is shared state between them, and `input_loader()`
    /// reads exactly the slot that `install_input_loader()` writes. Two calls to the
    /// accessor can therefore straddle a sibling's install and compare two *different*
    /// `Arc`s — the failure this guard removes. `install_returns_false_once_the_slot_is_taken`
    /// is the writer; `process_loader_accessor_is_stable` is the reader; neither can be
    /// made order-proof on its own, because the slot is write-once and cannot be reset
    /// between tests, so the isolation has to be the critical section.
    ///
    /// Poison is deliberately swallowed: a sibling that panics while holding this guard
    /// must not turn into a second, unrelated red in the same run.
    fn slot_guard() -> std::sync::MutexGuard<'static, ()> {
        static GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());
        GUARD
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `unwrap_err` needs `T: Debug`, and the sink is a trait object.
    fn require_err(loader: &InputLoader) -> String {
        match loader.require() {
            Err(message) => message,
            Ok(_) => panic!("expected the legacy 'not supported' error"),
        }
    }

    #[test]
    fn unsupported_module_throws_the_legacy_text() {
        // `inputLoader.ts:26-28`.
        let loader = InputLoader::from_module(false, Arc::new(UnavailableInput));
        assert_eq!(
            require_err(&loader),
            "@ant/computer-use-input is not supported on this platform"
        );
        assert!(!loader.is_supported());
    }

    #[test]
    fn never_loaded_is_treated_as_unsupported() {
        // An empty `cached` means the module was never required; the caller must
        // not see a null sink.
        let loader = InputLoader::new();
        assert_eq!(require_err(&loader), INPUT_UNSUPPORTED);
        assert!(!loader.is_supported());
    }

    #[test]
    fn supported_module_narrows_to_a_bare_sink_and_memoizes() {
        let rec = Recorder::new() as Arc<dyn InputSink>;
        let loader = InputLoader::from_module(true, Arc::clone(&rec));
        assert!(loader.is_supported());
        let a = loader.require().unwrap();
        let b = loader.require().unwrap();
        assert!(Arc::ptr_eq(&a, &b), "`return (cached = input)`");
        assert!(Arc::ptr_eq(&a, &rec));
    }

    #[test]
    fn the_narrowed_sink_needs_no_support_check_at_the_call_site() {
        // The point of the union narrowing: `executor.ts` calls `input.key(...)`
        // directly.
        let rec = Recorder::new();
        let loader = InputLoader::from_module(true, Arc::clone(&rec) as Arc<dyn InputSink>);
        let sink = loader.require().unwrap();
        sink.key("a", KeyAction::Press).unwrap();
        assert_eq!(rec.trace(), vec!["key(\"a\", \"press\")"]);
    }

    #[test]
    fn install_returns_false_once_the_slot_is_taken() {
        let _slot = slot_guard();
        // Order-independent: `install` reports whether it won the slot, and it is
        // `OnceLock::set`, which cannot succeed twice in the process.
        let first = Arc::new(InputLoader::from_module(true, Arc::new(UnavailableInput)));
        let _ = install_input_loader(Arc::clone(&first));
        assert!(
            !install_input_loader(first),
            "the slot is already taken, so no further install can win"
        );
    }

    #[test]
    fn process_loader_accessor_is_stable() {
        let _slot = slot_guard();
        let a = input_loader();
        let b = input_loader();
        assert!(Arc::ptr_eq(&a, &b));
    }

    #[test]
    fn constant_is_verbatim() {
        assert_eq!(
            INPUT_UNSUPPORTED,
            "@ant/computer-use-input is not supported on this platform"
        );
    }
}
