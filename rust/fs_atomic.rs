
//! One atomic writer for the crate's persistent documents.
//!
//! Before this module there were six near-identical implementations
//! (`config.rs::write_text_atomically`, `plugins.rs::write_atomic`,
//! `tools/task_store.rs::write_atomic`, `doge_config.rs`, `auth.rs`,
//! `model_runtime.rs`). They agreed on the important part — temp file in the
//! destination's own directory, write, fsync, `tempfile::persist` — and drifted
//! on the rest. This is the shared implementation the call sites in this lane
//! use.
//!
//! The commit is `tempfile::persist`, not `fs::rename`: on Windows the crate
//! passes `MOVEFILE_REPLACE_EXISTING`
//! (`tempfile-3.27.0/src/file/imp/windows.rs`, `persist`), so it replaces an
//! existing destination instead of failing on it. A failed persist drops the
//! [`NamedTempFile`](tempfile::NamedTempFile), which unlinks the temp, and the
//! original destination is untouched — the failure never deletes the old file.
//! `fs::rename` here would have to be preceded by a delete to work on Windows,
//! and `remove_file` on a read-only file *succeeds*, which is how a failed
//! commit turns into data loss (measured in `tools/task_store.rs`).
//!
//! Deliberate scope: the writer does not resolve symlinks and does not create
//! the parent directory. `config.rs::write_text_atomically` keeps its own
//! one-level symlink resolution for `settings.json` and passes the resolved
//! target here; callers that need a directory create it first, as they already
//! did.
use anyhow::{Context, Result};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// How [`write_atomic`] should commit one document.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub(crate) struct WriteOptions<'a> {
    /// `false` skips `sync_all`. Default `true`: a crash must leave either the
    /// old document or the new one, never a torn one.
    pub fsync: bool,
    /// Copy the existing destination's permissions (on Windows this is the
    /// read-only bit) onto the temp before the commit. Default `true`, matching
    /// legacy's `file.ts:388-404,429-432` and the previous in-tree writers.
    pub preserve_permissions: bool,
    /// Optional callback run against the temp path after the bytes are written
    /// and flushed, before the commit. This is the seam for an ACL or
    /// ownership policy that a Windows `Permissions` value cannot express.
    pub acl: Option<&'a dyn Fn(&Path) -> io::Result<()>>,
}

impl<'a> Default for WriteOptions<'a> {
    fn default() -> Self {
        Self {
            fsync: true,
            preserve_permissions: true,
            acl: None,
        }
    }
}

/// Atomically replace `path` with `bytes`.
///
/// The temp file is created in the destination's directory, so the final
/// `persist` is a same-volume replace and never an EXDEV copy. Every error
/// carries a path: either the destination (`could not commit …`) or the temp
/// file that failed (`could not write …`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub(crate) fn write_atomic(path: &Path, bytes: &[u8], options: &WriteOptions<'_>) -> Result<()> {
    let parent = destination_parent(path);
    let mut temporary = tempfile::NamedTempFile::new_in(&parent).with_context(|| {
        format!(
            "could not create a temporary file beside {} in {}",
            path.display(),
            parent.display()
        )
    })?;

    if options.preserve_permissions {
        if let Ok(existing) = fs::metadata(path) {
            // Best-effort, like `auth.rs:766-774`: a temp that cannot carry the
            // flag must not fail the write. On Windows this is the read-only
            // bit; on Unix it carries the mode bits.
            let _ = temporary.as_file().set_permissions(existing.permissions());
        }
    }

    {
        use std::io::Write;
        temporary
            .write_all(bytes)
            .with_context(|| format!("could not write {}", temporary.path().display()))?;
    }

    if options.fsync {
        temporary
            .as_file()
            .sync_all()
            .with_context(|| format!("could not flush {}", path.display()))?;
    }

    if let Some(acl) = options.acl {
        acl(temporary.path()).with_context(|| {
            format!(
                "could not apply ACL to temporary file {}",
                temporary.path().display()
            )
        })?;
    }

    // `persist` is the atomic commit. A failure drops `temporary` (unlinking it)
    // and leaves `path` exactly as it was.
    temporary
        .persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("could not commit {}", path.display()))?;
    Ok(())
}

/// The directory a sibling temp file belongs in. An empty parent (a bare file
/// name) means the current directory, mirroring `Path::new(".")`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn destination_parent(path: &Path) -> PathBuf {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn scratch_dir(tag: &str) -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix(&format!("claudex-fs-atomic-{tag}-"))
            .tempdir()
            .unwrap()
    }

    #[test]
    fn writes_and_replaces_without_leaving_a_temp_file() {
        let dir = scratch_dir("replace");
        let target = dir.path().join("document.json");

        write_atomic(&target, b"first", &WriteOptions::default()).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"first");

        write_atomic(&target, b"second", &WriteOptions::default()).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"second");

        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .filter(|name| name != "document.json")
            .collect();
        assert!(leftovers.is_empty(), "temp residue: {leftovers:?}");
    }

    /// DISCRIMINATES: a failed commit must leave the old bytes intact and remove
    /// the temp. A read-only destination makes `MOVEFILE_REPLACE_EXISTING`
    /// return `ERROR_ACCESS_DENIED` (measured; see
    /// `config.rs::a_failed_settings_commit_leaves_the_original_file_intact`).
    #[cfg(windows)]
    #[test]
    fn failed_commit_preserves_the_old_file_and_names_the_path() {
        let dir = scratch_dir("failed-commit");
        let target = dir.path().join("settings.json");
        write_atomic(&target, b"original", &WriteOptions::default()).unwrap();

        let permissions = fs::metadata(&target).unwrap().permissions();
        let mut blocked = permissions.clone();
        blocked.set_readonly(true);
        fs::set_permissions(&target, blocked).unwrap();

        let error = write_atomic(&target, b"replacement", &WriteOptions::default())
            .expect_err("a read-only destination must fail the commit");
        let message = format!("{error:#}");
        assert!(message.contains("could not commit"), "{message}");
        assert!(
            message.contains(&target.display().to_string()),
            "the error must name the destination: {message}"
        );
        assert_eq!(fs::read(&target).unwrap(), b"original");

        fs::set_permissions(&target, permissions).unwrap();
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .filter(|name| name != "settings.json")
            .collect();
        assert!(leftovers.is_empty(), "temp residue: {leftovers:?}");
    }

    #[test]
    fn acl_callback_sees_the_written_temp_before_the_commit() {
        let dir = scratch_dir("acl");
        let target = dir.path().join("secure.json");
        let observed = RefCell::new(Vec::new());

        let callback = |temp: &Path| -> std::io::Result<()> {
            assert!(temp.exists(), "the temp exists when the ACL runs");
            assert_eq!(fs::read(temp).unwrap(), b"secret");
            observed.borrow_mut().push(temp.to_path_buf());
            Ok(())
        };
        let options = WriteOptions {
            acl: Some(&callback),
            ..WriteOptions::default()
        };
        write_atomic(&target, b"secret", &options).unwrap();

        assert_eq!(observed.borrow().len(), 1);
        let temp_path = observed.borrow()[0].clone();
        assert_eq!(fs::read(&target).unwrap(), b"secret");
        assert!(
            !temp_path.exists(),
            "the temp is consumed by the commit, not copied"
        );
    }

    #[test]
    fn fsync_can_be_disabled_without_changing_the_bytes() {
        let dir = scratch_dir("no-fsync");
        let target = dir.path().join("no-fsync.txt");
        let options = WriteOptions {
            fsync: false,
            ..WriteOptions::default()
        };
        write_atomic(&target, b"durable enough for this test", &options).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"durable enough for this test");
    }

    #[test]
    fn a_missing_parent_is_reported_with_the_destination_path() {
        let dir = scratch_dir("missing-parent");
        let target = dir.path().join("absent").join("document.json");
        let error = write_atomic(&target, b"x", &WriteOptions::default())
            .expect_err("a missing parent must fail");
        let message = format!("{error:#}");
        assert!(
            message.contains("document.json") || message.contains("absent"),
            "{message}"
        );
    }
}
