use super::*;
use crate::session::{Session, SessionStore};
use crate::stats_aggregate::{
    ModelUsage, ProcessOptions, StatsClock, get_all_session_files, process_session_files,
    processed_stats_to_claude_code_stats,
};
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
};

/// Date filters select sessions by start day, never by the date of their last response.
#[derive(Clone, Debug, Default)]
pub(super) struct NativeStats {
    pub sessions: u64,
    pub messages: u64,
    pub checkpoints: u64,
    pub unmetered: u64,
    pub usage: BTreeMap<String, ModelUsage>,
}

impl NativeStats {
    fn add(&mut self, session: &Session) {
        self.sessions += 1;
        self.messages += session.messages.len() as u64;
        self.checkpoints += session.checkpoints.len() as u64;
        // Forks inherit the parent's accounting snapshot; it is not independent usage.
        let buckets = session
            .metadata
            .cost_state
            .as_ref()
            .map(|cost| &cost.model_usage);
        if session.forked_from.is_some() || buckets.is_none_or(|b| b.is_empty()) {
            if session.forked_from.is_some()
                || session.metadata.last_usage.is_some()
                || session
                    .metadata
                    .cost_state
                    .as_ref()
                    .is_some_and(|s| !s.is_empty())
                || !session.messages.is_empty()
                || session.rich_history.iter().any(|m| m.role == "assistant")
            {
                self.unmetered += 1;
            }
            return;
        }
        for (name, model) in buckets.into_iter().flatten() {
            let key = if name.trim().is_empty() {
                "(unattributed)"
            } else {
                name
            };
            let entry = self.usage.entry(key.to_owned()).or_default();
            entry.input_tokens = entry.input_tokens.saturating_add(model.input_tokens);
            entry.output_tokens = entry.output_tokens.saturating_add(model.output_tokens);
            entry.cache_read_input_tokens = entry
                .cache_read_input_tokens
                .saturating_add(model.cache_read_input_tokens);
            entry.cache_creation_input_tokens = entry
                .cache_creation_input_tokens
                .saturating_add(model.cache_creation_input_tokens);
            entry.cost_usd += model.cost_usd;
        }
    }

    pub fn total_tokens(&self) -> u64 {
        super::report::total_tokens(&self.usage)
    }
}

#[derive(Clone, Debug)]
pub(super) struct Sources {
    native: [NativeStats; 3],
    legacy_home: Option<PathBuf>,
    // A persisted legacy cache may contain the mirrors too. When exclusions are
    // needed, aggregate the remaining originals instead of subtracting estimates.
    originals: Option<Vec<PathBuf>>,
    pub native_unavailable: bool,
}

fn index(range: StatsDateRange) -> usize {
    match range {
        StatsDateRange::All => 0,
        StatsDateRange::SevenDays => 1,
        StatsDateRange::ThirtyDays => 2,
    }
}

impl Sources {
    pub fn load(store: Option<&SessionStore>, legacy_home: Option<PathBuf>) -> Self {
        let mut native: [NativeStats; 3] = Default::default();
        let from7 = SystemClock.range_start_date(7);
        let from30 = SystemClock.range_start_date(30);
        let mut ids = HashSet::new();
        let native_unavailable = store.is_none_or(|store| {
            store
                .visit_for_stats(|session| {
                    // Imports are projections of an authoritative JSONL, not extra Rust sessions.
                    if session.metadata.migration_source.is_some() {
                        return;
                    }
                    let Some(time) = i64::try_from(session.created_at)
                        .ok()
                        .and_then(chrono::DateTime::from_timestamp_millis)
                    else {
                        return;
                    };
                    let day = crate::stats_aggregate::to_date_string(&time);
                    native[0].add(&session);
                    if day >= from7 {
                        native[1].add(&session);
                    }
                    if day >= from30 {
                        native[2].add(&session);
                    }
                    ids.insert(session.id);
                })
                .is_err()
        });
        let originals = legacy_home
            .as_ref()
            .filter(|_| !ids.is_empty())
            .and_then(|home| {
                let mut files = get_all_session_files(&home.join("projects"));
                let count = files.len();
                files.retain(|f| {
                    f.parent()
                        .and_then(Path::file_name)
                        .is_some_and(|p| p == "subagents")
                        || !f
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .is_some_and(|id| ids.contains(id))
                });
                (files.len() != count).then_some(files)
            });
        Self {
            native,
            legacy_home,
            originals,
            native_unavailable,
        }
    }

    pub fn native(&self, range: StatsDateRange) -> &NativeStats {
        &self.native[index(range)]
    }

    pub fn legacy(&self, range: StatsDateRange) -> ClaudeCodeStats {
        if let Some(files) = &self.originals {
            let from_date = match range {
                StatsDateRange::All => None,
                StatsDateRange::SevenDays => Some(SystemClock.range_start_date(7)),
                StatsDateRange::ThirtyDays => Some(SystemClock.range_start_date(30)),
            };
            return processed_stats_to_claude_code_stats(
                &process_session_files(
                    files,
                    &ProcessOptions {
                        from_date,
                        to_date: None,
                    },
                    &SystemClock,
                ),
                &SystemClock,
            );
        }
        self.legacy_home
            .as_ref()
            .map(|home| {
                load_legacy_stats_from(
                    &home.join("projects"),
                    &home.join("stats-cache.json"),
                    range,
                )
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{SessionCostState, SessionModelUsage};
    use std::fs;

    fn log(dir: &Path, id: &str, tokens: u64) {
        let dir = dir.join("projects").join("project");
        fs::create_dir_all(&dir).unwrap();
        let row = serde_json::json!({"type":"assistant", "timestamp":Utc::now().to_rfc3339(), "message":{"model":"legacy-model","content":[],"usage":{"output_tokens":tokens}}});
        fs::write(dir.join(format!("{id}.jsonl")), row.to_string()).unwrap();
    }

    #[test]
    fn fresh_store_and_invalid_records_do_not_invent_sessions() {
        let root = tempfile::tempdir().unwrap();
        let store = SessionStore::new_with_legacy_home(root.path(), None).unwrap();
        fs::write(store.root().join("broken.json"), "{bad").unwrap();
        let load = || Sources::load(Some(&store), None);
        assert_eq!(load().native(StatsDateRange::All).sessions, 0);
        let fresh = store.create(None);
        store.save(&fresh).unwrap();
        let sources = load();
        for range in [
            StatsDateRange::All,
            StatsDateRange::SevenDays,
            StatsDateRange::ThirtyDays,
        ] {
            let stats = sources.native(range);
            assert_eq!(
                (
                    stats.sessions,
                    stats.messages,
                    stats.total_tokens(),
                    stats.unmetered
                ),
                (1, 0, 0, 0)
            );
        }
        let dialog = StatsDialogState::from_sources(sources);
        let text = ui::plain_rows(&dialog.render(100, &Theme::default()).buffer).join("\n");
        assert!(
            text.contains("Rust sessions")
                && text.contains("Sessions: 1")
                && text.contains("Total tokens: 0"),
            "{text}"
        );
    }

    #[test]
    fn missing_model_and_inherited_or_missing_buckets_do_not_fabricate_totals() {
        let mut session = Session::new(None);
        session.metadata.cost_state = Some(SessionCostState {
            model_usage: BTreeMap::from([(
                String::new(),
                SessionModelUsage {
                    input_tokens: 9,
                    ..Default::default()
                },
            )]),
            ..Default::default()
        });
        let mut stats = NativeStats::default();
        stats.add(&session);
        stats.add(&session.fork(None).unwrap());
        session.metadata.cost_state = Some(SessionCostState {
            total_cost_usd: 1.0,
            ..Default::default()
        });
        stats.add(&session);
        assert_eq!(
            (stats.sessions, stats.total_tokens(), stats.unmetered),
            (3, 9, 2)
        );
        assert_eq!(stats.usage["(unattributed)"].input_tokens, 9);
        let rows = native_lines(&stats, StatsTab::Overview, 0, &Theme::default());
        let text = rows
            .iter()
            .map(Line::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("Recorded tokens: 9") && !text.contains("Total tokens:"),
            "{text}"
        );
    }

    #[test]
    fn native_and_legacy_keep_distinct_totals_across_ranges() {
        let root = tempfile::tempdir().unwrap();
        let store = SessionStore::new_with_legacy_home(root.path(), None).unwrap();
        let legacy = root.path().join("legacy");
        let mut native = store.create(None);
        native.created_at = (Utc::now() - Duration::days(14)).timestamp_millis() as u64;
        native.metadata.last_usage = Some(serde_json::json!({"output_tokens":999}));
        native.metadata.cost_state = Some(SessionCostState {
            model_usage: BTreeMap::from([(
                "rust-model".into(),
                SessionModelUsage {
                    input_tokens: 10,
                    output_tokens: 4,
                    ..Default::default()
                },
            )]),
            ..Default::default()
        });
        store.save(&native).unwrap();
        log(&legacy, &native.id, 999);
        let mut imported = store.create(None);
        imported.metadata.migration_source = Some("old.jsonl".into());
        store.save(&imported).unwrap();
        log(&legacy, &imported.id, 32);
        let mut no_model = store.create(None);
        no_model.metadata.last_usage = Some(serde_json::json!({"output_tokens":772}));
        store.save(&no_model).unwrap();
        let sources = Sources::load(Some(&store), Some(legacy));
        for (range, count, tokens) in [
            (StatsDateRange::All, 2, 14),
            (StatsDateRange::SevenDays, 1, 0),
            (StatsDateRange::ThirtyDays, 2, 14),
        ] {
            let stats = sources.native(range);
            assert_eq!(
                (stats.sessions, stats.total_tokens(), stats.unmetered),
                (count, tokens, 1)
            );
            let old = sources.legacy(range);
            assert_eq!(old.total_sessions, 1);
            assert_eq!(old.model_usage["legacy-model"].output_tokens, 32);
        }
        let mut dialog = StatsDialogState::from_sources(sources);
        dialog.next_tab();
        let draw = |d: &StatsDialogState| {
            ui::plain_rows(&d.render(100, &Theme::default()).buffer).join("\n")
        };
        assert!(draw(&dialog).contains("rust-model: In: 10 · Out: 4"));
        dialog.cycle_range();
        assert!(!draw(&dialog).contains("rust-model"));
        dialog.toggle_source();
        assert!(draw(&dialog).contains("legacy-model"));
        dialog.cycle_range();
        dialog.toggle_source();
        assert!(draw(&dialog).contains("rust-model"));
    }
}
