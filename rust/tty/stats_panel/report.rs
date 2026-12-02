use super::{StatsDialogState, format_number, sources::NativeStats};
use crate::stats_aggregate::ModelUsage;
use std::collections::BTreeMap;

pub(super) fn total_tokens(models: &BTreeMap<String, ModelUsage>) -> u64 {
    models.values().fold(0u64, |sum, usage| {
        sum.saturating_add(usage.input_tokens)
            .saturating_add(usage.output_tokens)
    })
}

pub(super) fn model_line(name: &str, usage: &ModelUsage) -> String {
    let name = crate::tty::clean_multiline_text(name).replace(['\n', '\t'], " ");
    format!(
        "{name}: In: {} · Out: {}",
        format_number(usage.input_tokens),
        format_number(usage.output_tokens)
    )
}

impl NativeStats {
    pub(super) fn token_line(&self) -> String {
        let label = if self.unmetered == 0 {
            "Total tokens"
        } else {
            "Recorded tokens"
        };
        format!(
            "{label}: {} (input + output)",
            format_number(self.total_tokens())
        )
    }

    pub(super) fn missing_totals(&self) -> Option<String> {
        (self.unmetered > 0).then(|| {
            let count = super::plural(self.unmetered, "session", "sessions");
            format!("{count} without independent token totals")
        })
    }
}

impl StatsDialogState {
    pub(super) fn source_name(&self) -> &'static str {
        if self.showing_native {
            "Rust sessions"
        } else {
            "Legacy logs"
        }
    }

    pub(in crate::tty) fn request_copy(&mut self) -> String {
        self.copy_requested = true;
        self.copy_report()
    }

    fn copy_report(&self) -> String {
        let mut lines = vec![format!("{} · {}", self.source_name(), self.range_label())];
        let models = if self.showing_native
            && let Some(sources) = &self.sources
        {
            if sources.native_unavailable {
                lines.push("Rust session store unavailable".into());
                return lines.join("\n");
            }
            let stats = sources.native(self.range);
            lines.extend([
                "All projects · By session start date".to_owned(),
                format!("Sessions: {}", format_number(stats.sessions)),
                format!("Messages: {}", format_number(stats.messages)),
                format!("Checkpoints: {}", format_number(stats.checkpoints)),
                stats.token_line(),
            ]);
            lines.extend(stats.missing_totals());
            &stats.usage
        } else {
            lines.extend([
                format!("Sessions: {}", format_number(self.stats.total_sessions)),
                format!("Messages: {}", format_number(self.stats.total_messages)),
                format!(
                    "Total tokens: {} (input + output)",
                    format_number(total_tokens(&self.stats.model_usage))
                ),
            ]);
            &self.stats.model_usage
        };
        if !models.is_empty() {
            lines.push("Models:".into());
            lines.extend(models.iter().map(|(name, usage)| model_line(name, usage)));
        }
        lines.join("\n")
    }
}
