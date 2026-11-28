//! SQLite database layer for command history storage.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use super::statistics::CommandStats;

const SCHEMA_VERSION: i32 = 1;

/// A single command entry in the history.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandEntry {
    pub id: i64,
    pub command: String,
    pub timestamp: i64,
    pub duration_ms: Option<i64>,
    pub exit_code: Option<i32>,
    pub output_preview: Option<String>,
    pub cwd: Option<String>,
    pub session_id: Option<String>,
}

/// Command data for recording (without ID/timestamp).
#[derive(Clone, Debug, PartialEq)]
pub struct CommandRecord {
    pub command: String,
    pub duration_ms: Option<i64>,
    pub exit_code: Option<i32>,
    pub output_preview: Option<String>,
    pub cwd: Option<String>,
    pub session_id: Option<String>,
}

/// SQLite database connection and operations.
pub struct Database {
    conn: Connection,
}

impl Database {
    /// Open or create database at the given path.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path.as_ref())
            .context("Failed to open command history database")?;

        let mut db = Self { conn };
        db.initialize()?;
        Ok(db)
    }

    /// Initialize schema if needed.
    fn initialize(&mut self) -> Result<()> {
        // Check schema version
        self.conn.execute(
            "CREATE TABLE IF NOT EXISTS schema_info (
                version INTEGER PRIMARY KEY
            )",
            [],
        )?;

        let current_version: Option<i32> = self
            .conn
            .query_row("SELECT version FROM schema_info", [], |row| row.get(0))
            .optional()?;

        if current_version.is_none() {
            self.create_schema()?;
            self.conn.execute(
                "INSERT INTO schema_info (version) VALUES (?1)",
                params![SCHEMA_VERSION],
            )?;
        }

        Ok(())
    }

    /// Create initial database schema.
    fn create_schema(&mut self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE commands (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                command TEXT NOT NULL,
                timestamp INTEGER NOT NULL,
                duration_ms INTEGER,
                exit_code INTEGER,
                output_preview TEXT,
                cwd TEXT,
                session_id TEXT
            );

            CREATE INDEX idx_timestamp ON commands(timestamp);
            CREATE INDEX idx_command ON commands(command);
            CREATE INDEX idx_session ON commands(session_id);

            CREATE TABLE command_stats (
                command_hash TEXT PRIMARY KEY,
                command_pattern TEXT NOT NULL,
                total_runs INTEGER DEFAULT 0,
                success_runs INTEGER DEFAULT 0,
                failed_runs INTEGER DEFAULT 0,
                avg_duration_ms INTEGER,
                last_run INTEGER,
                first_run INTEGER
            );

            CREATE INDEX idx_total_runs ON command_stats(total_runs DESC);
            CREATE INDEX idx_last_run ON command_stats(last_run DESC);",
        )?;

        Ok(())
    }

    /// Insert a command into the history.
    pub fn insert_command(
        &mut self,
        command: impl Into<String>,
        duration_ms: Option<i64>,
        exit_code: Option<i32>,
        output_preview: Option<String>,
        cwd: Option<String>,
        session_id: Option<String>,
    ) -> Result<i64> {
        let command = command.into();
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;

        // Insert into commands table
        self.conn.execute(
            "INSERT INTO commands (command, timestamp, duration_ms, exit_code, output_preview, cwd, session_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                command,
                timestamp,
                duration_ms,
                exit_code,
                output_preview,
                cwd,
                session_id,
            ],
        )?;

        let id = self.conn.last_insert_rowid();

        // Update statistics
        self.update_stats(&command, duration_ms, exit_code, timestamp)?;

        Ok(id)
    }

    /// Update command statistics.
    fn update_stats(
        &mut self,
        command: &str,
        duration_ms: Option<i64>,
        exit_code: Option<i32>,
        timestamp: i64,
    ) -> Result<()> {
        let pattern = normalize_command(command);
        let hash = command_hash(&pattern);

        // Check if stats exist
        let exists: bool = self
            .conn
            .query_row(
                "SELECT 1 FROM command_stats WHERE command_hash = ?1",
                params![hash],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);

        if exists {
            // Update existing stats
            let success = exit_code == Some(0);
            self.conn.execute(
                "UPDATE command_stats
                 SET total_runs = total_runs + 1,
                     success_runs = success_runs + ?1,
                     failed_runs = failed_runs + ?2,
                     avg_duration_ms = CASE
                         WHEN ?3 IS NOT NULL THEN
                             COALESCE((avg_duration_ms * total_runs + ?3) / (total_runs + 1), ?3)
                         ELSE avg_duration_ms
                     END,
                     last_run = ?4
                 WHERE command_hash = ?5",
                params![
                    if success { 1 } else { 0 },
                    if success { 0 } else { 1 },
                    duration_ms,
                    timestamp,
                    hash,
                ],
            )?;
        } else {
            // Insert new stats
            let success = exit_code == Some(0);
            self.conn.execute(
                "INSERT INTO command_stats
                 (command_hash, command_pattern, total_runs, success_runs, failed_runs, avg_duration_ms, last_run, first_run)
                 VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6, ?6)",
                params![
                    hash,
                    pattern,
                    if success { 1 } else { 0 },
                    if success { 0 } else { 1 },
                    duration_ms,
                    timestamp,
                ],
            )?;
        }

        Ok(())
    }

    /// Get recent commands.
    pub fn get_recent(&self, limit: usize) -> Result<Vec<CommandEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, command, timestamp, duration_ms, exit_code, output_preview, cwd, session_id
             FROM commands
             ORDER BY timestamp DESC
             LIMIT ?1",
        )?;

        let entries = stmt
            .query_map(params![limit as i64], |row| {
                Ok(CommandEntry {
                    id: row.get(0)?,
                    command: row.get(1)?,
                    timestamp: row.get(2)?,
                    duration_ms: row.get(3)?,
                    exit_code: row.get(4)?,
                    output_preview: row.get(5)?,
                    cwd: row.get(6)?,
                    session_id: row.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(entries)
    }

    /// Search commands by partial match.
    pub fn search_commands(&self, query: &str, limit: usize) -> Result<Vec<CommandEntry>> {
        let pattern = format!("%{}%", query);
        let mut stmt = self.conn.prepare(
            "SELECT id, command, timestamp, duration_ms, exit_code, output_preview, cwd, session_id
             FROM commands
             WHERE command LIKE ?1
             ORDER BY timestamp DESC
             LIMIT ?2",
        )?;

        let entries = stmt
            .query_map(params![pattern, limit as i64], |row| {
                Ok(CommandEntry {
                    id: row.get(0)?,
                    command: row.get(1)?,
                    timestamp: row.get(2)?,
                    duration_ms: row.get(3)?,
                    exit_code: row.get(4)?,
                    output_preview: row.get(5)?,
                    cwd: row.get(6)?,
                    session_id: row.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(entries)
    }

    /// Get command statistics.
    pub fn get_command_stats(&self, command_pattern: &str) -> Result<Option<CommandStats>> {
        let hash = command_hash(command_pattern);

        let result = self
            .conn
            .query_row(
                "SELECT command_pattern, total_runs, success_runs, failed_runs, avg_duration_ms, last_run, first_run
                 FROM command_stats
                 WHERE command_hash = ?1",
                params![hash],
                |row| {
                    Ok(CommandStats {
                        command_pattern: row.get(0)?,
                        total_runs: row.get(1)?,
                        success_runs: row.get(2)?,
                        failed_runs: row.get(3)?,
                        avg_duration_ms: row.get(4)?,
                        last_run: row.get(5)?,
                        first_run: row.get(6)?,
                    })
                },
            )
            .optional()?;

        Ok(result)
    }

    /// Get top N most frequently used commands.
    pub fn get_top_commands(&self, limit: usize) -> Result<Vec<CommandStats>> {
        let mut stmt = self.conn.prepare(
            "SELECT command_pattern, total_runs, success_runs, failed_runs, avg_duration_ms, last_run, first_run
             FROM command_stats
             ORDER BY total_runs DESC, last_run DESC
             LIMIT ?1",
        )?;

        let stats = stmt
            .query_map(params![limit as i64], |row| {
                Ok(CommandStats {
                    command_pattern: row.get(0)?,
                    total_runs: row.get(1)?,
                    success_runs: row.get(2)?,
                    failed_runs: row.get(3)?,
                    avg_duration_ms: row.get(4)?,
                    last_run: row.get(5)?,
                    first_run: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(stats)
    }

    /// Get all commands (for export).
    pub fn get_all_commands(&self) -> Result<Vec<CommandEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, command, timestamp, duration_ms, exit_code, output_preview, cwd, session_id
             FROM commands
             ORDER BY timestamp ASC",
        )?;

        let entries = stmt
            .query_map([], |row| {
                Ok(CommandEntry {
                    id: row.get(0)?,
                    command: row.get(1)?,
                    timestamp: row.get(2)?,
                    duration_ms: row.get(3)?,
                    exit_code: row.get(4)?,
                    output_preview: row.get(5)?,
                    cwd: row.get(6)?,
                    session_id: row.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(entries)
    }

    /// Count total commands.
    pub fn count_commands(&self) -> Result<i64> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM commands", [], |row| row.get(0))?;
        Ok(count)
    }

    /// Clear all history.
    pub fn clear_all(&mut self) -> Result<()> {
        self.conn.execute("DELETE FROM commands", [])?;
        self.conn.execute("DELETE FROM command_stats", [])?;
        Ok(())
    }
}

/// Normalize command for pattern matching (strip arguments, paths, etc).
fn normalize_command(command: &str) -> String {
    // Extract the base command (first word)
    command
        .trim()
        .split_whitespace()
        .next()
        .unwrap_or(command)
        .to_string()
}

/// Compute SHA256 hash of command pattern.
fn command_hash(pattern: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(pattern.as_bytes());
    format!("{:x}", hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_database_creation() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let _db = Database::open(&db_path).unwrap();
        assert!(db_path.exists());
    }

    #[test]
    fn test_insert_and_retrieve() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let mut db = Database::open(&db_path).unwrap();

        let id = db
            .insert_command("cargo build", Some(1500), Some(0), None, None, None)
            .unwrap();
        assert!(id > 0);

        let recent = db.get_recent(10).unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].command, "cargo build");
    }

    #[test]
    fn test_statistics() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let mut db = Database::open(&db_path).unwrap();

        for _ in 0..3 {
            db.insert_command("cargo build", Some(1000), Some(0), None, None, None)
                .unwrap();
        }
        db.insert_command("cargo build", Some(2000), Some(1), None, None, None)
            .unwrap();

        let stats = db.get_command_stats("cargo").unwrap().unwrap();
        assert_eq!(stats.total_runs, 4);
        assert_eq!(stats.success_runs, 3);
        assert_eq!(stats.failed_runs, 1);
    }

    #[test]
    fn test_normalize_command() {
        assert_eq!(normalize_command("cargo build --release"), "cargo");
        assert_eq!(normalize_command("  git commit -m 'msg'  "), "git");
        assert_eq!(normalize_command("ls"), "ls");
    }
}
