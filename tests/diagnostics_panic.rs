// `diagnostics.rs` now shares the debug-log writer with the product crate, so
// this isolated mount needs the same two module roots it names.
mod config {
    use std::path::{Path, PathBuf};

    pub fn home_dir() -> Option<PathBuf> {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    }

    pub fn is_env_truthy(value: &str) -> bool {
        matches!(
            value.to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    }

    pub fn normalize_path_nfc(path: &Path) -> PathBuf {
        path.to_path_buf()
    }
}

#[path = "../rust/error_log.rs"]
mod error_log;

#[path = "../rust/diagnostics.rs"]
mod diagnostics;

#[test]
fn panic_hook_appends_an_uncaught_exception_record() {
    // The `#[path]` mount also compiles `diagnostics::tests` into this crate,
    // so this process is NOT single-test: take the module's env lock, which
    // serialises with `unhandled_rejection_is_drained_as_a_legacy_error_entry`.
    let _env = diagnostics::diagnostics_env_lock();
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("nested").join("diagnostics.jsonl");
    unsafe {
        std::env::set_var(diagnostics::DIAGNOSTICS_FILE_ENV, &path);
    }
    diagnostics::install_panic_hook();

    let caught = std::panic::catch_unwind(|| panic!("diagnostics-hook-test-marker"));
    assert!(caught.is_err());

    let text = std::fs::read_to_string(&path).expect("hook wrote a log file");
    let entry = text
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("valid JSONL"))
        .find(|entry| {
            entry["data"]["error_message"]
                .as_str()
                .is_some_and(|message| message.contains("diagnostics-hook-test-marker"))
        })
        .expect("panic entry");

    assert_eq!(entry["level"], "error");
    assert_eq!(entry["event"], "uncaught_exception");
    assert_eq!(entry["data"]["error_name"], "panic");

    unsafe {
        std::env::remove_var(diagnostics::DIAGNOSTICS_FILE_ENV);
    }
}
