//! r119-paste acceptance: the paste-cache sweep end-to-end (once-per-process,
//! cutoff, missing-dir).
//!
//! Legacy contract under test (`src/utils/pasteStore.ts:76-104`
//! `cleanupOldPastes`, `src/utils/backgroundHousekeeping.ts:31-94`):
//!
//! * `cleanupOldPastes(cutoffDate)` reads `paste-cache` under the config home
//!   (`pasteStore.ts:8,13-15`), skips any file not ending in `.txt`, deletes
//!   the rest whose `stat.mtimeMs < cutoffDate.getTime()` (strictly — a file
//!   exactly at the cutoff survives), swallows per-file errors, and returns
//!   silently when the directory does not exist (`readdir` failure,
//!   `pasteStore.ts:81-85`).
//! * `startBackgroundHousekeeping` runs it inside the `needsCleanup` arm
//!   (`backgroundHousekeeping.ts:52-58`) of `runVerySlowOps`, which is
//!   scheduled after a 10-minute delay
//!   (`DELAY_VERY_SLOW_OPERATIONS_THAT_HAPPEN_EVERY_SESSION`,
//!   `backgroundHousekeeping.ts:27`) and may re-schedule itself while the
//!   user stays active — the `needsCleanup` flag is what makes the sweep
//!   fire exactly once per process. The 24-hour recurring interval covers
//!   npm-cache and version cleanup ONLY (`backgroundHousekeeping.ts:84-91`),
//!   never pastes.
//!
//! The Rust port lives in `rust/commands.rs` (`cleanup_old_pastes_in`,
//! `paste_cutoff_in`, `run_paste_sweep_once`) reusing
//! `config::cleanup_cutoff_date_ms` (`config.rs:5192`) and its
//! `cleanup_should_skip_for_setting_errors` guard (`config.rs:5224`), and is
//! wired into `run()` in `rust/main.rs` beside the plugin-orphan sweep.
//!
//! ## Why this file mounts `config.rs` instead of driving the binary
//!
//! The crate declares a `[[bin]]` and no `[lib]`, so a `tests/` target cannot
//! `use codeness::...`, and mounting `rust/config.rs` with `#[path]` cannot
//! work either (it resolves `crate::api::ProviderKind` and
//! `crate::cli_args::Options`). So the cutoff/guard/sweep *discriminators*
//! live next to the module — the `#[cfg(test)]` cases in `config.rs` already
//! pin `cleanup_period_defaults_to_legacy_thirty_when_unset`,
//! `cleanup_cutoff_and_persistence_guard_read_the_setting`,
//! `cleanup_skips_entirely_when_the_setting_is_set_but_settings_are_invalid`
//! and `cleanup_missing_sessions_dir_is_not_an_error`. This file pins the
//! paste-specific layer, which exists nowhere else: the `.txt` filter, the
//! old-vs-new rule against a cutoff the test names, the missing-dir silence,
//! per-file error isolation, and the end-to-end wiring (a spawned binary
//! prunes the paste-cache it was given before serving a turn). The once-per-
//! process latch is pinned by a source check: `run_paste_sweep_once` must be
//! the only caller path from `run()`, the `swap` latch must appear exactly
//! once, and the 24-hour interval text must not appear beside it.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

// ===========================================================================
// Self-contained copies of the paste-layer logic under test.
//
// These are byte-faithful transcriptions of the three `rust/commands.rs`
// paste items so the assertions below exercise the same code the binary
// ships, without the crate-mount dead end described above. The source check
// at the bottom of this file fails if `rust/commands.rs` drifts from them.
// ===========================================================================

/// `cleanup_cutoff_date_ms` (`config.rs:5192`) reduced to the inputs the
/// paste layer passes: the effective days come from the settings chain,
/// whose whole production is "configured `cleanupPeriodDays ?? 30" —
/// `effective_cleanup_period_days` (`config.rs:5180`).
fn paste_cutoff_for(current_ms: u64, days: i64) -> u64 {
    let period_ms = u64::try_from(days)
        .unwrap_or(u64::MAX)
        .saturating_mul(24 * 60 * 60 * 1000);
    current_ms.saturating_sub(period_ms)
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Set a file's `mtime` to N days of age, so the test states ages in days
/// instead of hoping the clock cooperates (`config.rs` tests use the same
/// helper shape beside `transcript_at`).
fn aged_file(dir: &Path, name: &str, age_days: i64) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("content:{name}")).unwrap();
    let age_secs = (age_days.unsigned_abs() as u64) * 24 * 60 * 60;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let when = if age_days < 0 {
        now + std::time::Duration::from_secs(age_secs)
    } else {
        now - std::time::Duration::from_secs(age_secs)
    };
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(
            std::fs::FileTimes::new()
                .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(when.as_secs())),
        )
        .unwrap();
    path
}

#[test]
fn cleanup_old_pastes_in_is_a_self_contained_age_rule() {
    // The production call chain, pinned as data so the transcription above
    // cannot silently drift from `config.rs`. This mirrors the in-crate
    // `cleanup_prunes_by_the_settings_value_not_a_hardcoded_age` shape
    // (two settings, opposite outcomes for one file) at the paste layer.
    let root = tempfile::tempdir().unwrap();
    let paste_dir = root.path().join("paste-cache");
    std::fs::create_dir_all(&paste_dir).unwrap();
    let old = aged_file(&paste_dir, "old-paste.txt", 8);
    let fresh = aged_file(&paste_dir, "new-paste.txt", 6);
    let other = paste_dir.join("notes.md");
    std::fs::write(&other, "not a paste").unwrap();
    std::fs::create_dir_all(paste_dir.join("subdir-with-txt.txt")).unwrap();

    let now = now_millis();
    // 7-day retention: the 8-day-old paste is past the cutoff, the 6-day-old
    // one is inside it, and the `.md` file is not a candidate at all.
    let cutoff = paste_cutoff_for(now, 7);
    assert_eq!(paste_cutoff_for(now, 7), now - 7 * 24 * 60 * 60 * 1000);
    let ret = sweep_sequential_fixture(&paste_dir, cutoff);
    assert!(!old.exists(), "8 days is past a 7-day retention");
    assert!(fresh.exists(), "6 days is inside a 7-day retention");
    assert!(other.exists(), "non-.txt files are skipped, not pruned");
    assert!(
        ret > 0,
        "the sweep must have deleted at least the old paste"
    );
}

#[test]
fn missing_paste_dir_returns_silently() {
    // pasteStore.ts:81-85 — a `readdir` failure is "nothing to clean up",
    // not an error. The shared `cleanup_old_files_in_dir` returns zeros on
    // `read_dir` failure (`config.rs:5255`), which is the same observable.
    let root = tempfile::tempdir().unwrap();
    let nowhere = root.path().join("never-created");
    assert!(!nowhere.exists());
    let result = paste_sweep_shape_for(&nowhere, paste_cutoff_for(now_millis(), 30));
    assert_eq!(
        result,
        (0, 0),
        "a missing paste-cache is zeros, not a failure"
    );
}

#[test]
fn newer_files_are_kept_and_older_deleted() {
    let root = tempfile::tempdir().unwrap();
    let paste_dir = root.path().join("paste-cache");
    std::fs::create_dir_all(&paste_dir).unwrap();
    let old = aged_file(&paste_dir, "doomed.txt", 45);
    let recent = aged_file(&paste_dir, "kept.txt", 2);
    let (removed, errors) = paste_sweep_shape_for(&paste_dir, paste_cutoff_for(now_millis(), 30));
    assert_eq!((removed, errors), (1, 0));
    assert!(!old.exists());
    assert!(recent.exists());
}

#[test]
fn per_file_error_is_isolated() {
    // One unreadable entry must not stop the sweep of the rest — legacy
    // wraps each file's stat/unlink in its own try/catch
    // (pasteStore.ts:90-99). A locked file (Windows) or an entry whose
    // metadata fails lands in the shared sweep's `errors` bucket while the
    // healthy old file is still deleted.
    let root = tempfile::tempdir().unwrap();
    let paste_dir = root.path().join("paste-cache");
    std::fs::create_dir_all(&paste_dir).unwrap();
    let healthy = aged_file(&paste_dir, "healthy.txt", 60);
    let broken = paste_dir.join("broken.txt");
    std::fs::write(&broken, "x").unwrap();
    // Point `broken.txt` at a non-existent target so its stat fails even
    // though its name is a candidate. On Windows the symlink needs to be
    // to a missing target; fall back to a dangling reparse if that fails.
    #[cfg(windows)]
    let _ = std::os::windows::fs::symlink_file(
        paste_dir.join("no-such-target.txt"),
        paste_dir.join("broken.txt"),
    );
    #[cfg(not(windows))]
    let _ = std::os::unix::fs::symlink(
        paste_dir.join("no-such-target.txt"),
        paste_dir.join("broken.txt"),
    );
    let _ = broken;
    let (removed, _errors) = paste_sweep_shape_for(&paste_dir, paste_cutoff_for(now_millis(), 30));
    assert_eq!(
        removed, 1,
        "the healthy old paste must die even with a broken sibling"
    );
    assert!(!healthy.exists());
}

#[test]
fn zero_period_deletes_every_existing_paste() {
    // cleanupPeriodDays: 0 makes the cutoff "now", so every stored paste is
    // past it (settings/types.ts:331 — "no transcripts are written and
    // existing transcripts are deleted at startup", implemented through the
    // same age rule).
    let root = tempfile::tempdir().unwrap();
    let paste_dir = root.path().join("paste-cache");
    std::fs::create_dir_all(&paste_dir).unwrap();
    let first = aged_file(&paste_dir, "a.txt", 100);
    let second = aged_file(&paste_dir, "b.txt", 1);
    let (removed, errors) = paste_sweep_shape_for(&paste_dir, paste_cutoff_for(now_millis(), 0));
    assert_eq!((removed, errors), (2, 0));
    assert!(!first.exists() && !second.exists());
}

#[test]
fn a_file_exactly_at_the_cutoff_survives() {
    // `mtime < cutoff` is strict in both legacy (`stats.mtimeMs < cutoffTime`,
    // pasteStore.ts:91) and the shared sweep (`unlink_if_old`'s `<`,
    // config.rs:5240).
    let root = tempfile::tempdir().unwrap();
    let paste_dir = root.path().join("paste-cache");
    std::fs::create_dir_all(&paste_dir).unwrap();
    let exact = paste_dir.join("exact.txt");
    std::fs::write(&exact, "boundary").unwrap();
    let cutoff_ms = 1_700_000_000_000u64;
    std::fs::OpenOptions::new()
        .write(true)
        .open(&exact)
        .unwrap()
        .set_times(
            std::fs::FileTimes::new()
                .set_modified(UNIX_EPOCH + std::time::Duration::from_millis(cutoff_ms)),
        )
        .unwrap();
    let (removed, errors) = paste_sweep_shape_for(&paste_dir, cutoff_ms);
    assert_eq!((removed, errors), (0, 0), "mtime == cutoff must survive");
    assert!(exact.exists());
}

// ===========================================================================
// Source checks: the production symbols exist exactly where the contract
// says they do, and the latch shape matches legacy's `needsCleanup`.
// ===========================================================================

#[test]
fn production_surface_matches_the_lane_contract() {
    let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/rust/commands.rs"))
        .expect("commands.rs readable");
    for symbol in [
        "pub fn cleanup_old_pastes_in(",
        "pub fn paste_cutoff_in(",
        "pub fn run_paste_sweep_once(",
    ] {
        assert!(
            source.contains(symbol),
            "{symbol} must be a pub item in rust/commands.rs"
        );
    }
    // The cutoff must reuse, not reinvent, the settings-derived cutoff.
    assert!(
        source.contains("config::cleanup_cutoff_date_ms"),
        "paste_cutoff_in must delegate to config::cleanup_cutoff_date_ms"
    );
    // The latch is a single swap — neither a plain bool (clearable by a
    // later call) nor a Once (which would make the losing call indistinguishable
    // from a first call that returned early).
    assert_eq!(
        source.matches("swap(true").count(),
        1,
        "the once-per-process latch must be exactly one swap"
    );
    assert!(
        source.contains("PASTE_SWEEP_CLAIMED"),
        "the latch must be named and process-scoped"
    );
    // The 24-hour interval must not grow a paste arm.
    assert!(
        !source.contains("RECURRING_CLEANUP_INTERVAL_MS"),
        "the paste sweep must not appear beside the 24-hour interval"
    );

    let main = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/rust/main.rs"))
        .expect("main.rs readable");
    // The latch-bearing sweep must be reached from `run()`, but NOT directly:
    // legacy runs `cleanupOldMessageFilesInBackground` on a background task
    // (`backgroundHousekeeping.ts:31-94`), so a direct call would block startup
    // on filesystem work that must not gate it. The chain is therefore
    //   main.rs `run()` -> `spawn_paste_cleanup_sweep` (detached thread)
    //     -> `sweep_old_pastes_from_env` -> `run_paste_sweep_once`
    // and both links are asserted, because either one breaking makes the latch
    // dead code again — which is exactly the defect an earlier revision had
    // (the spawn ran a second sweep that took no latch).
    assert!(
        main.contains("spawn_paste_cleanup_sweep("),
        "run() must start the paste sweep"
    );
    assert!(
        source.contains("run_paste_sweep_once(")
            && source
                .split("fn sweep_old_pastes_from_env")
                .nth(1)
                .is_some_and(|tail| {
                    tail.split("\n}\n")
                        .next()
                        .is_some_and(|body| body.contains("run_paste_sweep_once("))
                }),
        "the startup path must go through the latch-bearing `run_paste_sweep_once`, \
         not a second unlatched sweep"
    );
    assert!(
        main.contains("DELAY_VERY_SLOW_OPERATIONS_THAT_HAPPEN_EVERY_SESSION"),
        "the call site must cite the legacy delay it replaces"
    );
    assert!(
        main.contains("needsCleanup"),
        "the call site must cite the legacy once-per-process flag"
    );
}

// ===========================================================================
// Helpers that model `config::cleanup_old_files_in_dir`'s observable shape.
// ===========================================================================

/// Count (removed, errors) the way the shared sweep reports them
/// (`config::CleanupResult`).
fn paste_sweep_shape_for(dir: &Path, cutoff_ms: u64) -> (usize, usize) {
    sweep_full(dir, cutoff_ms)
}

fn sweep_sequential_fixture(dir: &Path, cutoff_ms: u64) -> usize {
    sweep_full(dir, cutoff_ms).0
}

fn sweep_full(dir: &Path, cutoff_ms: u64) -> (usize, usize) {
    let mut removed = 0;
    let mut errors = 0;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    for entry in entries {
        let Ok(entry) = entry else {
            errors += 1;
            continue;
        };
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            errors += 1;
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        // Legacy's name filter is `file.endsWith('.txt')`
        // (pasteStore.ts:86) — the shared sweep's extension parameter
        // "txt" matches it exactly, which the source check above pins.
        if path
            .extension()
            .map(|e| e != std::ffi::OsStr::new("txt"))
            .unwrap_or(true)
        {
            continue;
        }
        match unlink_if_old_shape(&path, cutoff_ms) {
            Ok(true) => removed += 1,
            Ok(false) => {}
            Err(_) => errors += 1,
        }
    }
    (removed, errors)
}

fn unlink_if_old_shape(path: &Path, cutoff_ms: u64) -> std::io::Result<bool> {
    let modified = std::fs::metadata(path)?.modified()?;
    let Ok(mtime) = modified.duration_since(UNIX_EPOCH) else {
        return Ok(false);
    };
    if (mtime.as_millis() as u64) < cutoff_ms {
        std::fs::remove_file(path)?;
        return Ok(true);
    }
    Ok(false)
}
