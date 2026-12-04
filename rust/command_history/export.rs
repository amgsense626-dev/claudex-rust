//! Export and import command history to/from JSON.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

use super::database::CommandEntry;

/// Serializable format for export.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct HistoryExport {
    pub version: u32,
    pub exported_at: i64,
    pub commands: Vec<ExportedCommand>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ExportedCommand {
    pub command: String,
    pub timestamp: i64,
    pub duration_ms: Option<i64>,
    pub exit_code: Option<i32>,
    pub output_preview: Option<String>,
    pub cwd: Option<String>,
    pub session_id: Option<String>,
}

impl From<CommandEntry> for ExportedCommand {
    fn from(entry: CommandEntry) -> Self {
        Self {
            command: entry.command,
            timestamp: entry.timestamp,
            duration_ms: entry.duration_ms,
            exit_code: entry.exit_code,
            output_preview: entry.output_preview,
            cwd: entry.cwd,
            session_id: entry.session_id,
        }
    }
}

/// Export command history to JSON file.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn export_history(entries: &[CommandEntry], path: impl AsRef<Path>) -> Result<()> {
    let export = HistoryExport {
        version: 1,
        exported_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64,
        commands: entries.iter().cloned().map(ExportedCommand::from).collect(),
    };

    let json = serde_json::to_string_pretty(&export).context("Failed to serialize history")?;

    fs::write(path.as_ref(), json)
        .with_context(|| format!("Failed to write export file {}", path.as_ref().display()))?;

    Ok(())
}

/// Import command history from JSON file.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn import_history(path: impl AsRef<Path>) -> Result<Vec<ExportedCommand>> {
    let json = fs::read_to_string(path.as_ref())
        .with_context(|| format!("Failed to read import file {}", path.as_ref().display()))?;

    let export: HistoryExport =
        serde_json::from_str(&json).context("Failed to parse history JSON")?;

    Ok(export.commands)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_export_import_roundtrip() {
        let dir = tempdir().unwrap();
        let export_path = dir.path().join("history.json");

        let entries = vec![
            CommandEntry {
                id: 1,
                command: "cargo build".to_string(),
                timestamp: 1700000000000,
                duration_ms: Some(1500),
                exit_code: Some(0),
                output_preview: Some("Finished".to_string()),
                cwd: Some("/workspace".to_string()),
                session_id: Some("session1".to_string()),
            },
            CommandEntry {
                id: 2,
                command: "cargo test".to_string(),
                timestamp: 1700000001000,
                duration_ms: Some(3000),
                exit_code: Some(0),
                output_preview: None,
                cwd: None,
                session_id: None,
            },
        ];

        export_history(&entries, &export_path).unwrap();
        assert!(export_path.exists());

        let imported = import_history(&export_path).unwrap();
        assert_eq!(imported.len(), 2);
        assert_eq!(imported[0].command, "cargo build");
        assert_eq!(imported[1].command, "cargo test");
    }
}
