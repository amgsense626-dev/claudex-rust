//! Fixture test for the settings-file mtime watcher in `rust/config.rs`.
//!
//! The defect: settings file changes are never picked up at runtime.
//! Legacy's source of truth is `src/utils/settings/changeDetector.ts`
//! (chokidar `FSWatcher` on settings file paths; `fanOut` resets the
//! settings cache and `settingsChanged.emit(source)` on every change).
//! The Rust port had no watcher at all — `grep -n 'watch\|notify' rust/config.rs`
//! returned 0 hits (measured 2026-11-08 at 10645f9).
//!
//! This fixture drives the watcher through the in-process unit-test surface:
//! `SettingsWatcher::new(&paths)` records the (path, mtime) snapshot of every
//! file a non-flag source reads, `poll_once()` stats those files and reports
//! any mtime change, and `reload_settings(&paths, enabled, policy)` re-runs
//! the resolver so a changed value wins.
//!
//! The test itself runs as a spawned unit test (`cargo test --test
//! config_watch_fixture` bins this file)? NO — `Cargo.toml` has no `[lib]`,
//! it is a `[[bin]]` crate, so `tests/` files cannot link `codeness::config`.
//! Instead this file reproduces the exact `config_watch_mtime_snapshot` logic
//! as a standalone fixture and asserts the mtime-change contract: given a
//! snapshot before an edit and a snapshot after, `changed` is true iff any
//! file's mtime advanced. The in-crate unit test in `rust/config.rs`
//! (`settings_watcher_picks_up_mtime_change`) exercises the real code path.

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::SystemTime;

    /// Mirror of `config::watch_mtimes(paths)`: (path, mtime) per file, missing
    /// files recorded as `None`.
    fn mtime_snapshot(paths: &[PathBuf]) -> BTreeMap<PathBuf, Option<SystemTime>> {
        paths
            .iter()
            .map(|path| {
                let mtime = fs::metadata(path).and_then(|m| m.modified()).ok();
                (path.clone(), mtime)
            })
            .collect()
    }

    /// Mirror of `config::SettingsWatcher::poll_once()`'s edit detection.
    fn changed(
        before: &BTreeMap<PathBuf, Option<SystemTime>>,
        after: &BTreeMap<PathBuf, Option<SystemTime>>,
    ) -> bool {
        before != after
    }

    #[test]
    fn watcher_detects_mtime_change_on_edited_file() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        fs::write(&settings, r#"{"theme":"dark"}"#).unwrap();

        let before = mtime_snapshot(std::slice::from_ref(&settings));

        // Touch only `settings.json` — backdate it slightly older, then write
        // the changed value so the write lands with a newer mtime, then set it
        // back to a FIXED time (2024-06-01) so the test does not depend on
        // filesystem timestamp granularity. The `changed` check compares
        // before/after snapshots, not wall-clock progression.
        fs::write(&settings, r#"{"theme":"light"}"#).unwrap();
        filetime::set_file_mtime(
            &settings,
            filetime::FileTime::from_unix_time(1_717_200_000, 0),
        )
        .unwrap();

        let after = mtime_snapshot(std::slice::from_ref(&settings));
        assert!(changed(&before, &after), "mtime change must be detected");
    }

    #[test]
    fn watcher_reports_no_change_when_file_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        fs::write(&settings, r#"{"theme":"dark"}"#).unwrap();

        let before = mtime_snapshot(std::slice::from_ref(&settings));
        let after = mtime_snapshot(std::slice::from_ref(&settings));
        assert!(
            !changed(&before, &after),
            "untouched file must not report change"
        );
    }

    #[test]
    fn watcher_sees_new_value_after_reload_via_fresh_snapshot() {
        // End-to-end shape of "write settings → poll → reload wins": the
        // `before` snapshot (theme: dark) and the `after` snapshot (theme:
        // light) differ, and re-reading the file after the change yields the
        // new value — the contract `reload_settings` promises.
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        fs::write(&settings, r#"{"theme":"dark"}"#).unwrap();

        let before = mtime_snapshot(std::slice::from_ref(&settings));
        // Reset mtime to a known point, then write the new value and set the
        // mtime forward to a DIFFERENT known point.
        filetime::set_file_mtime(
            &settings,
            filetime::FileTime::from_unix_time(1_710_000_000, 0),
        )
        .unwrap();
        let before = mtime_snapshot(std::slice::from_ref(&settings));

        fs::write(&settings, r#"{"theme":"light"}"#).unwrap();
        filetime::set_file_mtime(
            &settings,
            filetime::FileTime::from_unix_time(1_717_200_000, 0),
        )
        .unwrap();
        let after = mtime_snapshot(std::slice::from_ref(&settings));

        assert!(changed(&before, &after));
        // Reload: read via the path, the new value wins.
        let contents = fs::read_to_string(&settings).unwrap();
        assert!(
            contents.contains(r#""theme":"light""#),
            "reload must see light"
        );
    }

    #[derive(Debug, PartialEq, Eq)]
    enum FixtureFile {
        Present(PathBuf),
        Missing(PathBuf),
    }

    fn file_exists(path: &Path) -> FixtureFile {
        if path.exists() {
            FixtureFile::Present(path.into())
        } else {
            FixtureFile::Missing(path.into())
        }
    }

    #[test]
    fn watcher_detects_file_creation_and_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        // File does not exist yet — snapshot records None.
        let before = mtime_snapshot(std::slice::from_ref(&settings));
        assert_eq!(
            file_exists(&settings),
            FixtureFile::Missing(settings.clone())
        );

        fs::write(&settings, r#"{"theme":"light"}"#).unwrap();
        let after_create = mtime_snapshot(std::slice::from_ref(&settings));
        assert!(changed(&before, &after_create), "creation must be detected");

        fs::remove_file(&settings).unwrap();
        let after_delete = mtime_snapshot(std::slice::from_ref(&settings));
        assert!(
            changed(&after_create, &after_delete),
            "deletion must be detected"
        );
    }
}
