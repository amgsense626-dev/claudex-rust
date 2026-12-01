//! Hot reload for `<config_dir>/keybindings.json` — the port of legacy's
//! chokidar watcher (`src/keybindings/loadUserBindings.ts:353-450`).
//!
//! ## The gap this closes
//!
//! `InteractiveState::open` reads the file once (`rust/tty.rs:5136`) and nothing
//! re-read it, so a user editing `keybindings.json` mid-session saw no change
//! until restart. Legacy installs
//! `initializeKeybindingWatcher` and reloads on every `add`/`change`/`unlink`.
//!
//! ## What legacy does, and where
//!
//! * Watches the FILE (`chokidar.watch(userPath, …)`, `:386`). `watchDir` is
//!   computed at `:378` only for the pre-check: if the parent is not a
//!   directory, the watcher is never installed and `initialized` is never set
//!   (`:367-378`, `:380`) — so the refusal is permanent for the process.
//! * Refuses outright when customization is gated off (`:357-362`).
//! * Debounces with `awaitWriteFinish: { stabilityThreshold: 500,
//!   pollInterval: 200 }` (`:51`, `:56`, `:389-392`) and `atomic: true`
//!   (`:396`), which coalesces a rename-over into one `change`. `ignoreInitial:
//!   true` (`:388`) means the file as it stands at startup is NOT an event.
//! * `add` and `change` are the same handler (`:398-399`); `unlink` is
//!   `handleDelete` (`:400`).
//! * `handleChange` (`:424-436`) assigns whatever `loadKeybindings()` returned.
//!   For an invalid file that result is `{ defaults, [parse_error] }`
//!   (`:145-199`), so **an invalid edit resolves to the built-in defaults plus a
//!   loud error — the stale custom set is deliberately not kept.** The defaults
//!   are recomputed from code, so the CLI stays usable; only the user's rows go
//!   until the file is fixed.
//! * `handleDelete` (`:439-448`) resets to defaults with no warnings — which is
//!   the same state `loadKeybindings` produces for a missing file (`:174-177`).
//!
//! ## Why this module is shaped the way it is
//!
//! The timing-dependent half is one small struct
//! ([`Watcher::advance`] / [`Watcher::poll`]) and everything the reload
//! *decides* is a pure function ([`reload`], [`warning_notice`]). That is what
//! makes the interesting questions — parse error vs delete, warning text,
//! stability window — testable without a clock.
//!
//! ## No new dependency
//!
//! `Cargo.toml` carries no notify/inotify/watch crate. The TUI loop already
//! polls every 200 ms (`rust/tty.rs:11145`) and already polls a directory on a
//! timer for the `ctrl+T` panels (`PANEL_POLL_INTERVAL`, `rust/tty.rs:11036`),
//! and 200 ms is exactly the cadence legacy's own `awaitWriteFinish` polls at.
//! A second thread plus a platform event backend would add a failure surface
//! beside a loop that already exists, to learn about a single small file.
//!
//! Cost: one `metadata()` per [`FILE_STABILITY_POLL_INTERVAL`] while the TUI is
//! open. Granularity: the signature is `(len, mtime)`. A same-length edit
//! (`ctrl+o` → `ctrl+p`) is still seen because NTFS reports mtime at 100 ns; only
//! a rewrite preserving **both** size and mtime is invisible. Hashing the file
//! would close that at five reads a second, which is a worse trade for a config
//! file this size.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use super::keybindings::{
    self, DisplayPlatform, KeybindingWarning, KeybindingWarningType, LoadedKeybindings, Severity,
};

/// `FILE_STABILITY_THRESHOLD_MS` (`loadUserBindings.ts:51`): how long a change
/// must hold still before it counts.
pub const FILE_STABILITY_THRESHOLD: Duration = Duration::from_millis(500);

/// `FILE_STABILITY_POLL_INTERVAL_MS` (`loadUserBindings.ts:56`): how often the
/// file is re-`stat`ed. Also the floor between two `poll` calls.
pub const FILE_STABILITY_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// What a `stat` saw. `Unreadable` is its own arm rather than a synonym for
/// `Missing`: chokidar is configured `ignorePermissionErrors: true`
/// (`loadUserBindings.ts:395`), so a file we cannot examine must leave the
/// bindings alone, not look like a deletion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Observation {
    Present(FileSignature),
    Missing,
    Unreadable,
}

/// The cheap identity of a file version: its length and modification time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileSignature {
    pub len: u64,
    pub modified: Option<SystemTime>,
}

/// A settled change, after the stability window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchEvent {
    /// A create or a modify — legacy routes both to `handleChange`
    /// (`loadUserBindings.ts:398-399`).
    Changed,
    /// An unlink — `handleDelete` (`loadUserBindings.ts:400`, `:439-448`).
    Deleted,
}

/// The file as it stands right now, in the shape [`reload`] wants.
///
/// `Ok(None)` is "the file is not there" (legacy's `isENOENT` arm), `Err` is
/// "it is there but could not be read" — the two arms legacy keeps apart at
/// `loadUserBindings.ts:174-177` and `:179-191`.
pub type FileRead = Result<Option<String>, String>;

/// Reload the binding table from a file read. Pure: no clock, no filesystem.
///
/// The **current** bindings are not an input, and that is the legacy behaviour
/// rather than an omission. `loadKeybindings` always recomputes
/// `[...defaults, ...userParsed]` from scratch (`loadUserBindings.ts:161-170`),
/// and `handleChange` stores that result wholesale (`:426-430`). Feeding the old
/// table in could only add a keep-stale arm legacy does not have, and that arm's
/// failure mode — a table that is silently one edit out of date — is worse than
/// the visible `parse_error` it would replace.
pub fn reload(read: FileRead, enabled: bool, platform: DisplayPlatform) -> LoadedKeybindings {
    match read {
        // Present: exactly the file path `loadKeybindings` takes, including the
        // parse-error and wrong-shape arms.
        Ok(contents) => keybindings::load_keybindings(contents.as_deref(), enabled, platform),
        // Read failure that is not "missing". Legacy returns the defaults plus
        // `Failed to parse keybindings.json: <reason>` (`:179-191`). Gated like
        // every other arm: an external user never sees user-file warnings.
        Err(reason) => {
            if !enabled {
                return keybindings::load_keybindings(None, false, platform);
            }
            LoadedKeybindings {
                bindings: keybindings::default_bindings(),
                user_bindings: Vec::new(),
                warnings: vec![KeybindingWarning::new(
                    KeybindingWarningType::ParseError,
                    Severity::Error,
                    format!("Failed to parse keybindings.json: {reason}"),
                )],
            }
        }
    }
}

/// The one-line notification legacy raises for a warning list
/// (`useKeybindingWarnings`, `src/keybindings/KeybindingProviderSetup.tsx:59-110`).
///
/// `None` is legacy's `removeNotification('keybinding-config-warning')`: with no
/// warnings the row is *cleared*, not left standing. The caller needs that
/// distinction, which is why this returns an `Option` and not an empty string.
///
/// Colouring (`error` if any error, else `warning`) and legacy's 60 s timeout
/// are properties of its notification queue; this port has no queue, so the
/// notice is published into the status row (see
/// [`super::InteractiveState::apply_keybindings_reload`]).
pub fn warning_notice(warnings: &[KeybindingWarning]) -> Option<String> {
    if warnings.is_empty() {
        return None;
    }
    let errors = warnings
        .iter()
        .filter(|warning| warning.severity == Severity::Error)
        .count();
    let others = warnings
        .iter()
        .filter(|warning| warning.severity == Severity::Warning)
        .count();
    // `plural` from `src/utils/stringUtils.ts:32-38` is `n === 1 ? word : word +
    // 's'`, and the three arms are the ones `useKeybindingWarnings` composes.
    let plural = |count: usize, word: &str| -> String {
        if count == 1 {
            word.to_owned()
        } else {
            format!("{word}s")
        }
    };
    let message = match (errors, others) {
        (0, 0) => return None,
        (0, warnings) => format!(
            "Found {warnings} keybinding {}",
            plural(warnings, "warning")
        ),
        (errors, 0) => format!("Found {errors} keybinding {}", plural(errors, "error")),
        (errors, warnings) => format!(
            "Found {errors} keybinding {} and {warnings} {}",
            plural(errors, "error"),
            plural(warnings, "warning")
        ),
    };
    Some(format!("{message} \u{b7} /doctor for details"))
}

/// The file watcher: one `stat` per [`FILE_STABILITY_POLL_INTERVAL`], a
/// stability window of [`FILE_STABILITY_THRESHOLD`], and nothing else.
///
/// Held by [`super::run_tui`] beside the panels' poll timer, because it is the
/// same kind of thing: a piece of external state the frame depends on that the
/// keyboard will never tell us about.
#[derive(Debug)]
pub struct Watcher {
    path: Option<PathBuf>,
    /// The version currently *in force* — what the loaded table was built from.
    /// `ignoreInitial: true` is this field: the first observation becomes the
    /// baseline and raises no event.
    baseline: Option<Observation>,
    /// A change seen but not yet stable: the value it settled on, and when we
    /// first saw that value.
    pending: Option<(Observation, Instant)>,
    last_poll: Option<Instant>,
}

impl Watcher {
    /// Start watching `path`.
    ///
    /// Disabled in the three cases legacy refuses in, and for the same reason
    /// each is permanent for the process: customization gated off
    /// (`loadUserBindings.ts:357-362`), no resolvable path, or a parent that is
    /// not a directory (`:367-378` — `initialized` is set only after that check
    /// passes, so the refusal is never retried).
    pub fn start(enabled: bool, path: Option<PathBuf>) -> Self {
        let path = match (enabled, path) {
            (true, Some(path)) => {
                let parent_ok = path.parent().map(|parent| parent.is_dir()).unwrap_or(false);
                if parent_ok { Some(path) } else { None }
            }
            _ => None,
        };
        Self {
            path,
            baseline: None,
            pending: None,
            last_poll: None,
        }
    }

    /// A watcher that never fires. Used where there is no TUI session to reload
    /// into, and by tests that want the disabled arm explicitly.
    #[cfg(test)]
    pub fn disabled() -> Self {
        Self::start(false, None)
    }

    #[cfg(test)]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Whether this watcher can produce events at all.
    #[cfg(test)]
    pub fn is_watching(&self) -> bool {
        self.path.is_some()
    }

    /// The stability machine, with the clock and the filesystem taken out.
    ///
    /// Models chokidar's `awaitWriteFinish`: a change starts a window; the
    /// window restarts at any *new* value; the event fires once the observed
    /// value has held for [`FILE_STABILITY_THRESHOLD`]. Returning to the value
    /// already in force cancels the pending event, because a file that ends up
    /// byte-identical to what is loaded has nothing to reload.
    pub fn advance(&mut self, observed: Observation, now: Instant) -> Option<WatchEvent> {
        // A file we cannot examine tells us nothing (chokidar's
        // `ignorePermissionErrors: true`). Leave the window where it is.
        if observed == Observation::Unreadable {
            return None;
        }
        // `ignoreInitial: true`: the first thing we see is the baseline.
        let Some(baseline) = self.baseline else {
            self.baseline = Some(observed);
            return None;
        };
        // Back to what is already loaded: nothing to do, and any pending change
        // is abandoned.
        if observed == baseline {
            self.pending = None;
            return None;
        }
        match &mut self.pending {
            Some((target, since)) if *target == observed => {
                if now.saturating_duration_since(*since) < FILE_STABILITY_THRESHOLD {
                    return None;
                }
                self.pending = None;
                self.baseline = Some(observed);
                Some(match observed {
                    Observation::Missing => WatchEvent::Deleted,
                    _ => WatchEvent::Changed,
                })
            }
            // A different value arrived inside the window: restart it here.
            Some(pending) => {
                pending.0 = observed;
                pending.1 = now;
                None
            }
            None => {
                self.pending = Some((observed, now));
                None
            }
        }
    }

    /// The only I/O in this module: one `stat`, throttled to
    /// [`FILE_STABILITY_POLL_INTERVAL`], then [`Self::advance`].
    pub fn poll(&mut self, now: Instant) -> Option<WatchEvent> {
        let path = self.path.clone()?;
        if self
            .last_poll
            .is_some_and(|at| now.saturating_duration_since(at) < FILE_STABILITY_POLL_INTERVAL)
        {
            return None;
        }
        self.last_poll = Some(now);
        self.advance(observe(&path), now)
    }

    /// Read the file for a settled event. Not pure (it touches the disk), and
    /// deliberately trivial: every decision it feeds is in [`reload`].
    pub fn read(&self) -> FileRead {
        let Some(path) = self.path.as_deref() else {
            return Ok(None);
        };
        match std::fs::read_to_string(path) {
            Ok(contents) => Ok(Some(contents)),
            // Deleted between the event and the read: legacy's `isENOENT` arm.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }
}

/// `stat` the file into an [`Observation`].
fn observe(path: &Path) -> Observation {
    match std::fs::metadata(path) {
        Ok(metadata) => Observation::Present(FileSignature {
            len: metadata.len(),
            modified: metadata.modified().ok(),
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Observation::Missing,
        Err(_) => Observation::Unreadable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOWS: DisplayPlatform = DisplayPlatform::Windows;

    fn signature(len: u64) -> Observation {
        Observation::Present(FileSignature {
            len,
            modified: None,
        })
    }

    // -------------------------------------------------------------------
    // The stability machine. `advance` takes `now`, so these run with no
    // clock and no disk.
    // -------------------------------------------------------------------

    #[test]
    fn the_file_as_it_stands_at_startup_is_not_an_event() {
        let mut watcher = Watcher::start(true, Some(PathBuf::from("x/keybindings.json")));
        let now = Instant::now();
        // `ignoreInitial: true` -- the first observation is the baseline.
        assert_eq!(watcher.advance(signature(10), now), None);
        // ... and re-observing it, however long later, stays silent.
        assert_eq!(
            watcher.advance(signature(10), now + Duration::from_secs(30)),
            None
        );
    }

    #[test]
    fn a_change_fires_only_after_it_holds_still_for_the_threshold() {
        let mut watcher = Watcher::start(true, Some(PathBuf::from("x/keybindings.json")));
        let start = Instant::now();
        assert_eq!(watcher.advance(signature(10), start), None);

        // Seen, but the window has only just opened.
        assert_eq!(watcher.advance(signature(11), start), None);
        assert_eq!(
            watcher.advance(
                signature(11),
                start + FILE_STABILITY_THRESHOLD - Duration::from_millis(1)
            ),
            None,
            "the event fired before the file was stable"
        );
        assert_eq!(
            watcher.advance(signature(11), start + FILE_STABILITY_THRESHOLD),
            Some(WatchEvent::Changed)
        );
        // Settled: the new value is the baseline, and it does not fire twice.
        assert_eq!(
            watcher.advance(signature(11), start + Duration::from_secs(10)),
            None
        );
    }

    #[test]
    fn a_second_change_inside_the_window_restarts_it() {
        let mut watcher = Watcher::start(true, Some(PathBuf::from("x/keybindings.json")));
        let start = Instant::now();
        watcher.advance(signature(10), start);

        // Two writes 300 ms apart -- a write-then-fsync style burst.
        watcher.advance(signature(11), start);
        assert_eq!(
            watcher.advance(signature(12), start + Duration::from_millis(300)),
            None
        );
        // 500 ms after the FIRST write, but only 200 after the second: still
        // unstable, and the target is now 12, not 11.
        assert_eq!(
            watcher.advance(signature(12), start + Duration::from_millis(500)),
            None,
            "the window was not restarted by the second write"
        );
        assert_eq!(
            watcher.advance(
                signature(12),
                start + Duration::from_millis(300) + FILE_STABILITY_THRESHOLD
            ),
            Some(WatchEvent::Changed)
        );
    }

    #[test]
    fn reverting_to_the_loaded_value_cancels_the_pending_event() {
        let mut watcher = Watcher::start(true, Some(PathBuf::from("x/keybindings.json")));
        let start = Instant::now();
        watcher.advance(signature(10), start);
        watcher.advance(signature(11), start);
        // The editor rewrote and then put the old bytes back.
        assert_eq!(
            watcher.advance(signature(10), start + Duration::from_millis(100)),
            None
        );
        // Nothing fires later, however long we keep looking.
        assert_eq!(
            watcher.advance(signature(10), start + Duration::from_secs(5)),
            None,
            "a revert still reloaded"
        );
        // And the window is genuinely gone, not merely deferred: the next real
        // change starts a fresh one.
        assert_eq!(
            watcher.advance(signature(12), start + Duration::from_secs(6)),
            None
        );
        assert_eq!(
            watcher.advance(
                signature(12),
                start + Duration::from_secs(6) + FILE_STABILITY_THRESHOLD
            ),
            Some(WatchEvent::Changed)
        );
    }

    #[test]
    fn a_create_deletion_and_recreate_each_settle_into_their_own_event() {
        let mut watcher = Watcher::start(true, Some(PathBuf::from("x/keybindings.json")));
        let start = Instant::now();
        // Startup with no file at all: `None` is the baseline, silently.
        assert_eq!(watcher.advance(Observation::Missing, start), None);
        // `add` (loadUserBindings.ts:398) is a change.
        watcher.advance(signature(10), start + Duration::from_millis(200));
        assert_eq!(
            watcher.advance(
                signature(10),
                start + Duration::from_millis(200) + FILE_STABILITY_THRESHOLD
            ),
            Some(WatchEvent::Changed)
        );
        // `unlink` (loadUserBindings.ts:400) is a deletion.
        watcher.advance(Observation::Missing, start + Duration::from_secs(1));
        assert_eq!(
            watcher.advance(
                Observation::Missing,
                start + Duration::from_secs(1) + FILE_STABILITY_THRESHOLD
            ),
            Some(WatchEvent::Deleted)
        );
        // And a re-create is a change again.
        watcher.advance(signature(10), start + Duration::from_secs(2));
        assert_eq!(
            watcher.advance(
                signature(10),
                start + Duration::from_secs(2) + FILE_STABILITY_THRESHOLD
            ),
            Some(WatchEvent::Changed)
        );
    }

    #[test]
    fn an_unreadable_file_neither_fires_nor_wipes_the_baseline() {
        let mut watcher = Watcher::start(true, Some(PathBuf::from("x/keybindings.json")));
        let start = Instant::now();
        watcher.advance(signature(10), start);
        // chokidar runs `ignorePermissionErrors: true`: a `stat` we are not
        // allowed is not news, and must not read as a delete.
        assert_eq!(watcher.advance(Observation::Unreadable, start), None);
        assert_eq!(
            watcher.advance(Observation::Unreadable, start + Duration::from_secs(10)),
            None
        );
        // The baseline is intact, so returning to it is still silent.
        assert_eq!(
            watcher.advance(signature(10), start + Duration::from_secs(11)),
            None
        );
    }

    #[test]
    fn a_gated_off_or_unresolvable_watcher_never_polls() {
        let now = Instant::now();
        let mut gated = Watcher::start(false, Some(PathBuf::from("x/keybindings.json")));
        assert!(!gated.is_watching());
        assert_eq!(gated.poll(now), None);
        assert_eq!(gated.poll(now + Duration::from_secs(10)), None);

        let mut no_path = Watcher::start(true, None);
        assert!(!no_path.is_watching());
        assert_eq!(no_path.poll(now), None);

        // A parent that is not a directory: legacy refuses at
        // `loadUserBindings.ts:367-378` and never retries.
        let mut bad_parent =
            Watcher::start(true, Some(PathBuf::from("definitely-not-a-dir/x.json")));
        assert!(!bad_parent.is_watching());
        assert_eq!(bad_parent.poll(now), None);
    }

    #[test]
    fn poll_is_throttled_to_the_stability_poll_interval() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("keybindings.json");
        std::fs::write(&path, "{}").unwrap();
        let mut watcher = Watcher::start(true, Some(path.clone()));
        let start = Instant::now();
        // First poll establishes the baseline (and does stat).
        assert_eq!(watcher.poll(start), None);
        std::fs::write(&path, "{\"bindings\":[]}").unwrap();
        // Inside the interval the observation is not even taken.
        assert_eq!(
            watcher.poll(start + FILE_STABILITY_POLL_INTERVAL - Duration::from_millis(1)),
            None
        );
        // At the interval it is, and the window opens.
        watcher.poll(start + FILE_STABILITY_POLL_INTERVAL);
        assert_eq!(
            watcher.poll(start + FILE_STABILITY_POLL_INTERVAL + FILE_STABILITY_THRESHOLD),
            Some(WatchEvent::Changed)
        );
    }

    // -------------------------------------------------------------------
    // The reload. Pure: a [`FileRead`] in, a table out.
    // -------------------------------------------------------------------

    fn bindings_for(loaded: &LoadedKeybindings, action: &str) -> Option<String> {
        keybindings::get_binding_display_text(action, "Global", &loaded.bindings)
    }

    const REBIND: &str = r#"{
  "bindings": [
    { "context": "Global", "bindings": { "ctrl+g": "app:toggleTodos" } }
  ]
}"#;

    #[test]
    fn a_clean_file_merges_over_the_defaults() {
        let loaded = reload(Ok(Some(REBIND.to_owned())), true, WINDOWS);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(
            bindings_for(&loaded, "app:toggleTodos").as_deref(),
            Some("ctrl+g"),
            "the user's row did not win"
        );
        // The default table is still whole underneath.
        assert!(
            keybindings::get_binding_display_text("chat:submit", "Chat", &loaded.bindings)
                .is_some()
        );
        assert_eq!(loaded.user_bindings.len(), 1);
    }

    /// The decision the brief calls out: an invalid edit must NOT keep the stale
    /// custom set. Legacy resolves to defaults + one `parse_error`
    /// (`loadUserBindings.ts:145-199`), and so must this.
    #[test]
    fn an_invalid_edit_resolves_to_defaults_and_a_loud_error() {
        let loaded = reload(Ok(Some("{ not json".to_owned())), true, WINDOWS);
        assert!(
            loaded.user_bindings.is_empty(),
            "the stale user rows survived an invalid file"
        );
        assert_eq!(
            loaded.bindings.len(),
            keybindings::default_bindings().len(),
            "the table is not the default one"
        );
        assert_eq!(loaded.warnings.len(), 1);
        assert_eq!(loaded.warnings[0].severity, Severity::Error);
        assert_eq!(loaded.warnings[0].kind, KeybindingWarningType::ParseError);
        assert!(
            loaded.warnings[0]
                .message
                .starts_with("Failed to parse keybindings.json:")
        );

        // Wrong envelope and wrong block shape are the same outcome, with
        // legacy's own messages.
        let unwrapped = reload(Ok(Some("{}".to_owned())), true, WINDOWS);
        assert_eq!(
            unwrapped.warnings[0].message,
            "keybindings.json must have a \"bindings\" array"
        );
        assert!(unwrapped.user_bindings.is_empty());
        let bad_shape = reload(Ok(Some(r#"{"bindings": {}}"#.to_owned())), true, WINDOWS);
        assert_eq!(
            bad_shape.warnings[0].message,
            "\"bindings\" must be an array"
        );
    }

    /// A delete and a never-existed file converge, and neither is a warning:
    /// legacy's `handleDelete` emits `{defaults, []}` (`:447`) and
    /// `loadKeybindings`'s ENOENT arm returns the same (`:174-177`).
    #[test]
    fn a_deleted_file_is_defaults_with_no_warning() {
        let deleted = reload(Ok(None), true, WINDOWS);
        assert!(deleted.user_bindings.is_empty());
        assert!(deleted.warnings.is_empty(), "{:?}", deleted.warnings);
        assert_eq!(
            deleted.bindings.len(),
            keybindings::default_bindings().len()
        );
    }

    #[test]
    fn a_read_failure_is_defaults_plus_the_legacy_parse_error() {
        let loaded = reload(Err("permission denied".to_owned()), true, WINDOWS);
        assert!(loaded.user_bindings.is_empty());
        assert_eq!(loaded.warnings.len(), 1);
        assert_eq!(loaded.warnings[0].severity, Severity::Error);
        assert_eq!(
            loaded.warnings[0].message,
            "Failed to parse keybindings.json: permission denied"
        );
    }

    /// The customization gate wins over the file in every arm, exactly as
    /// `loadKeybindings` short-circuits at `:137-141`.
    #[test]
    fn a_gated_off_reload_never_reads_user_rows_or_warns() {
        for read in [
            Ok(Some(REBIND.to_owned())),
            Ok(None),
            Err("nope".to_owned()),
        ] {
            let loaded = reload(read, false, WINDOWS);
            assert!(loaded.user_bindings.is_empty());
            assert!(loaded.warnings.is_empty());
            assert_eq!(loaded.bindings.len(), keybindings::default_bindings().len());
        }
    }

    // -------------------------------------------------------------------
    // The notification.
    // -------------------------------------------------------------------

    fn warning(severity: Severity) -> KeybindingWarning {
        KeybindingWarning::new(KeybindingWarningType::ParseError, severity, "m".to_owned())
    }

    #[test]
    fn the_notice_is_legacys_three_shapes_or_a_clear() {
        // `useKeybindingWarnings`: no warnings -> removeNotification, which is
        // `None` here, not an empty row.
        assert_eq!(warning_notice(&[]), None);

        assert_eq!(
            warning_notice(&[warning(Severity::Error)]).as_deref(),
            Some("Found 1 keybinding error \u{b7} /doctor for details")
        );
        assert_eq!(
            warning_notice(&[warning(Severity::Warning), warning(Severity::Warning)]).as_deref(),
            Some("Found 2 keybinding warnings \u{b7} /doctor for details")
        );
        assert_eq!(
            warning_notice(&[
                warning(Severity::Error),
                warning(Severity::Error),
                warning(Severity::Warning),
            ])
            .as_deref(),
            Some("Found 2 keybinding errors and 1 warning \u{b7} /doctor for details")
        );
    }

    /// The notice a real invalid file produces, end to end through [`reload`].
    #[test]
    fn a_broken_file_surfaces_the_notice_a_clean_one_clears() {
        let broken = reload(Ok(Some("not json".to_owned())), true, WINDOWS);
        assert_eq!(
            warning_notice(&broken.warnings).as_deref(),
            Some("Found 1 keybinding error \u{b7} /doctor for details")
        );
        let fixed = reload(Ok(Some(REBIND.to_owned())), true, WINDOWS);
        assert_eq!(warning_notice(&fixed.warnings), None);
        // And the fix actually took: the table moved.
        assert_eq!(
            bindings_for(&fixed, "app:toggleTodos").as_deref(),
            Some("ctrl+g")
        );
    }

    // -------------------------------------------------------------------
    // The disk half: one explicit deadline, never sleep-and-hope.
    // -------------------------------------------------------------------

    /// Poll the real watcher until it reports something, or the deadline. The
    /// deadline is an assertion, not a fixed sleep: the test is as fast as the
    /// event and fails loudly if the event never comes.
    fn wait_for(watcher: &mut Watcher, deadline: Duration) -> Option<WatchEvent> {
        let started = Instant::now();
        while started.elapsed() < deadline {
            if let Some(event) = watcher.poll(Instant::now()) {
                return Some(event);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }

    #[test]
    fn the_watcher_sees_a_write_and_an_unlink_on_a_real_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("keybindings.json");
        std::fs::write(&path, "{\"bindings\":[]}").unwrap();

        let mut watcher = Watcher::start(true, Some(path.clone()));
        assert!(watcher.is_watching());
        // The startup version is the baseline (`ignoreInitial: true`).
        assert_eq!(watcher.poll(Instant::now()), None);

        std::fs::write(&path, REBIND).unwrap();
        assert_eq!(
            wait_for(&mut watcher, Duration::from_secs(5)),
            Some(WatchEvent::Changed),
            "the watcher never noticed a write within 5s"
        );
        // The read is the one `reload` consumes, and it sees the new bytes.
        let read = watcher.read();
        assert_eq!(read, Ok(Some(REBIND.to_owned())));

        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            wait_for(&mut watcher, Duration::from_secs(5)),
            Some(WatchEvent::Deleted),
            "the watcher never noticed the unlink within 5s"
        );
        assert_eq!(watcher.read(), Ok(None));
    }

    #[test]
    fn a_disabled_watcher_does_no_io_and_reports_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("keybindings.json");
        std::fs::write(&path, "{}").unwrap();
        let mut watcher = Watcher::disabled();
        std::fs::write(&path, REBIND).unwrap();
        assert_eq!(wait_for(&mut watcher, Duration::from_millis(800)), None);
        assert_eq!(watcher.read(), Ok(None));
        assert!(watcher.path().is_none());
    }
}
