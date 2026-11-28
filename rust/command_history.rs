//! Enhanced command history system with SQLite storage, fuzzy search, and statistics.
//!
//! Provides persistent command history with:
//! - Database storage of command executions with metadata
//! - Fuzzy search across history
//! - Execution statistics (frequency, success rate, timing)
//! - Export/import functionality
//! - Integration with existing RecordLocalCommand flow

use anyhow::{Context, Result};
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::Arc;

mod database;
mod export;
mod fuzzy_search;
mod statistics;

pub use database::{CommandEntry, CommandRecord};
pub use export::{export_history, import_history};
pub use fuzzy_search::{fuzzy_search, SearchOptions};
pub use statistics::{CommandStats, get_top_commands};

/// Main command history manager with thread-safe database access.
#[derive(Clone)]
pub struct CommandHistory {
    db: Arc<Mutex<database::Database>>,
}

impl CommandHistory {
    /// Open or create command history database at the given path.
    pub fn open(db_path: impl AsRef<Path>) -> Result<Self> {
        let db = database::Database::open(db_path)?;
        Ok(Self {
            db: Arc::new(Mutex::new(db)),
        })
    }

    /// Record a command execution.
    pub fn record(
        &self,
        command: impl Into<String>,
        duration_ms: Option<i64>,
        exit_code: Option<i32>,
        output_preview: Option<String>,
        cwd: Option<String>,
        session_id: Option<String>,
    ) -> Result<i64> {
        let mut db = self.db.lock();
        db.insert_command(command, duration_ms, exit_code, output_preview, cwd, session_id)
    }

    /// Search command history with fuzzy matching.
    pub fn search(&self, query: &str, options: SearchOptions) -> Result<Vec<CommandEntry>> {
        let db = self.db.lock();
        let entries = db.search_commands(query, options.limit)?;
        drop(db);

        fuzzy_search::filter_and_rank(entries, query, options)
    }

    /// Get recent command history.
    pub fn recent(&self, limit: usize) -> Result<Vec<CommandEntry>> {
        let db = self.db.lock();
        db.get_recent(limit)
    }

    /// Get command statistics.
    pub fn get_stats(&self, command_pattern: &str) -> Result<Option<CommandStats>> {
        let db = self.db.lock();
        db.get_command_stats(command_pattern)
    }

    /// Get top N most frequently used commands.
    pub fn top_commands(&self, limit: usize) -> Result<Vec<CommandStats>> {
        let db = self.db.lock();
        db.get_top_commands(limit)
    }

    /// Export entire history to JSON.
    pub fn export_to_file(&self, path: impl AsRef<Path>) -> Result<()> {
        let db = self.db.lock();
        let entries = db.get_all_commands()?;
        drop(db);
        export::export_history(&entries, path)
    }

    /// Import history from JSON file.
    pub fn import_from_file(&self, path: impl AsRef<Path>) -> Result<usize> {
        let entries = export::import_history(path)?;
        let mut db = self.db.lock();
        let mut imported = 0;
        for entry in entries {
            if db.insert_command(
                entry.command,
                entry.duration_ms,
                entry.exit_code,
                entry.output_preview,
                entry.cwd,
                entry.session_id,
            ).is_ok() {
                imported += 1;
            }
        }
        Ok(imported)
    }

    /// Clear all history.
    pub fn clear(&self) -> Result<()> {
        let mut db = self.db.lock();
        db.clear_all()
    }

    /// Get total command count.
    pub fn count(&self) -> Result<i64> {
        let db = self.db.lock();
        db.count_commands()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_record_and_retrieve() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let history = CommandHistory::open(&db_path).unwrap();

        let id = history.record(
            "cargo build",
            Some(1500),
            Some(0),
            Some("Finished dev".to_string()),
            Some("/workspace".to_string()),
            Some("session1".to_string()),
        ).unwrap();

        assert!(id > 0);

        let recent = history.recent(10).unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].command, "cargo build");
        assert_eq!(recent[0].exit_code, Some(0));
    }

    #[test]
    fn test_fuzzy_search() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let history = CommandHistory::open(&db_path).unwrap();

        history.record("cargo build", None, None, None, None, None).unwrap();
        history.record("cargo test", None, None, None, None, None).unwrap();
        history.record("git commit", None, None, None, None, None).unwrap();

        let results = history.search("crg", SearchOptions::default()).unwrap();
        assert_eq!(results.len(), 2);
        assert!(results[0].command.contains("cargo"));
    }

    #[test]
    fn test_statistics() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let history = CommandHistory::open(&db_path).unwrap();

        for _ in 0..5 {
            history.record("cargo build", Some(1000), Some(0), None, None, None).unwrap();
        }
        for _ in 0..2 {
            history.record("cargo build", Some(2000), Some(1), None, None, None).unwrap();
        }

        let top = history.top_commands(10).unwrap();
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].total_runs, 7);
        assert_eq!(top[0].success_runs, 5);
        assert_eq!(top[0].failed_runs, 2);
    }
}
