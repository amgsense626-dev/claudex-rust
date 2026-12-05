use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

use ratatui::text::Line;
use serde_json::Value;

use super::{band_width, theme::Theme, truncate_to_width};
use crate::api::{EffortReport, ProviderKind};

#[derive(Debug, Default)]
struct Usage {
    used: Option<u64>,
    input: Option<u64>,
    output: Option<u64>,
    request_started: Option<Instant>,
    observed_output: bool,
    final_rate: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct RequestUsage(Arc<Mutex<Usage>>);

fn counts(report: &Value, wire: ProviderKind) -> (Option<u64>, Option<u64>) {
    let mut input = ["input_tokens", "prompt_tokens", "promptTokenCount"]
        .into_iter()
        .find_map(|key| report[key].as_u64());
    // Messages excludes cache reads/writes from input_tokens. OpenAI prompt
    // tokens already include cached input. Gemini rich usage is normalized.
    if matches!(
        wire,
        ProviderKind::Anthropic | ProviderKind::Bedrock | ProviderKind::Vertex
    ) {
        for key in ["cache_read_input_tokens", "cache_creation_input_tokens"] {
            if let Some(cached) = report[key].as_u64() {
                input = Some(input.unwrap_or(0).saturating_add(cached));
            }
        }
    }
    let output = ["output_tokens", "completion_tokens", "candidatesTokenCount"]
        .into_iter()
        .find_map(|key| report[key].as_u64());
    (input, output)
}

impl RequestUsage {
    /// Restore the last measured context without counting it as new traffic.
    pub(super) fn restore(&self, report: Option<&Value>, wire: ProviderKind) {
        let mut usage = self.0.lock().unwrap_or_else(|p| p.into_inner());
        usage.used = report.and_then(|report| {
            let (input, output) = counts(report, wire);
            input.map(|n| n.saturating_add(output.unwrap_or(0)))
        });
    }

    pub(super) fn begin_request(&self, now: Instant) {
        let mut usage = self.0.lock().unwrap_or_else(|p| p.into_inner());
        usage.input = None;
        usage.output = None;
        usage.request_started = Some(now);
        usage.observed_output = false;
        usage.final_rate = None;
    }

    pub(super) fn observe(&self, report: &Value, wire: ProviderKind, _now: Instant) {
        let (input, output) = counts(report, wire);
        let mut usage = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(input) = input {
            usage.input = Some(usage.input.unwrap_or(0).max(input));
        }
        if let Some(output) = output {
            usage.output = Some(usage.output.unwrap_or(0).max(output));
            usage.observed_output = true;
        }
        if let Some(input) = usage.input {
            usage.used = Some(input.saturating_add(usage.output.unwrap_or(0)));
        }
    }

    fn snapshot(&self, now: Instant) -> (Option<u64>, Option<f64>) {
        let usage = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let rate = if let Some(rate) = usage.final_rate {
            Some(rate)
        } else if usage.observed_output {
            match (usage.request_started, usage.output) {
                (Some(started), Some(output)) => {
                    let elapsed = now.saturating_duration_since(started);
                    (elapsed.as_secs_f64() >= 0.1).then_some(output as f64 / elapsed.as_secs_f64())
                }
                _ => None,
            }
        } else {
            None
        };
        (usage.used, rate)
    }

    pub(super) fn finish(&self, now: Instant) {
        let (_, rate) = self.snapshot(now);
        if let Some(rate) = rate {
            let mut usage = self.0.lock().unwrap_or_else(|p| p.into_inner());
            usage.final_rate = Some(rate);
        }
    }

    /// Carry another tracker's measured context and output rate into this one.
    ///
    /// The band's chrome owns a *clone* of the idle footer, so the turn's
    /// `Usage` events land there; `restore` alone only knows the context (it
    /// has no timing) and would leave the idle `Output avg` at `—`. `finish`
    /// pins the turn's rate first, then this copies the pair across.
    pub(super) fn commit(&self, from: &Self, now: Instant) {
        let (used, rate) = from.snapshot(now);
        let mut usage = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if used.is_some() {
            usage.used = used;
        }
        if let Some(rate) = rate {
            usage.final_rate = Some(rate);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn output_rate_uses_generation_time_not_prompt_size() {
        let usage = RequestUsage::default();
        let wire = ProviderKind::Anthropic;
        let start = Instant::now();
        assert_eq!(usage.snapshot(start), (None, None));
        usage.restore(Some(&json!({"input_tokens":30,"output_tokens":6})), wire);
        assert_eq!(usage.snapshot(start), (Some(36), None));
        usage.begin_request(start);
        usage.observe(
            &json!({
                "input_tokens":1_000_000,
                "cache_read_input_tokens":30,
                "output_tokens":20
            }),
            wire,
            start,
        );
        let first_second = start + std::time::Duration::from_secs(1);
        usage.observe(
            &json!({
                "input_tokens":1_000_000,
                "cache_read_input_tokens":30,
                "output_tokens":20
            }),
            wire,
            first_second,
        );
        assert_eq!(usage.snapshot(first_second), (Some(1_000_050), Some(20.0)));

        let second = start + std::time::Duration::from_secs(2);
        usage.observe(
            &json!({
                "input_tokens":1_000_000,
                "cache_read_input_tokens":30,
                "output_tokens":40
            }),
            wire,
            second,
        );
        assert_eq!(usage.snapshot(second), (Some(1_000_070), Some(20.0)));

        usage.begin_request(second);
        usage.observe(
            &json!({
                "prompt_tokens":30,
                "completion_tokens":12,
                "prompt_tokens_details":{"cached_tokens":10}
            }),
            ProviderKind::OpenAiChat,
            second,
        );
        assert_eq!(usage.snapshot(second), (Some(42), None));
        let third = second + std::time::Duration::from_secs(3);
        assert_eq!(usage.snapshot(third), (Some(42), Some(4.0)));
        usage.finish(third);
        assert_eq!(
            usage.snapshot(second + std::time::Duration::from_secs(13)),
            (Some(42), Some(4.0))
        );
    }

    #[test]
    fn a_finished_turn_commits_its_rate_and_context_into_the_idle_footer() {
        // The idle footer the prompt reads, and the band's clone of it.
        let mut identity = crate::tty::identity::Identity::default();
        let band = RequestFooter::new("Balance", ProviderKind::Anthropic);
        let start = Instant::now();
        band.usage.begin_request(start);
        band.usage.observe(
            &json!({"input_tokens":7,"output_tokens":6}),
            ProviderKind::Anthropic,
            start,
        );
        let finished = start + std::time::Duration::from_secs(2);
        band.usage.finish(finished);

        // Before the commit the idle footer is the untouched default: `—`.
        let theme = Theme::from_name("dark");
        let effort = EffortReport::Auto;
        let before = identity
            .request_footer()
            .rows(&effort, finished, 80, 4, &theme)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(before.contains("Output avg — tok/s"), "{before}");

        identity.commit_turn_usage(&band, finished);
        let after = identity
            .request_footer()
            .rows(&effort, finished, 80, 4, &theme)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(after.contains("Output avg 3.0 tok/s"), "{after}");
        // `rows` collapses to the value-only form at a small row budget; both
        // spellings carry `input + output` for the same 13.
        assert!(after.contains("Context 13/"), "{after}");
    }

    /// The capacity line reports the deployment's real window: the catalog's
    /// per-model value for a known id, the marker for a suffixed one (even with
    /// the 1M beta disabled, which only strips beta HEADERS from the wire), and
    /// the conservative default for an unknown id.
    #[test]
    fn capacity_reports_the_real_window_not_a_shared_default() {
        // `EnvGuard` already takes the process-wide test-env lock internally;
        // holding `process_env_guard()` as well would deadlock (the mutex is
        // not reentrant).
        let enabled = crate::env_guard::EnvGuard::remove("CLAUDE_CODE_DISABLE_1M_CONTEXT");
        for (model, wire, expected) in [
            ("gpt-4.1", ProviderKind::OpenAiChat, "1000000"),
            ("o3", ProviderKind::OpenAiChat, "1000000"),
            ("gpt-5", ProviderKind::OpenAiChat, "400000"),
            ("gpt-4o", ProviderKind::OpenAiChat, "128000"),
            ("claude-opus-4-6", ProviderKind::Anthropic, "200000"),
            ("claude-opus-4-6[1m]", ProviderKind::Anthropic, "1000000"),
            ("totally-unknown", ProviderKind::Anthropic, "~200000"),
        ] {
            assert_eq!(
                RequestFooter::new(model, wire).capacity,
                expected,
                "{model} {wire:?}"
            );
        }
        drop(enabled);
        let _disabled = crate::env_guard::EnvGuard::set("CLAUDE_CODE_DISABLE_1M_CONTEXT", "1");
        assert_eq!(
            RequestFooter::new("claude-opus-4-6[1m]", ProviderKind::Anthropic).capacity,
            "1000000",
            "the beta switch must not hide a 1M deployment's capacity"
        );
    }

    #[test]
    fn capacity_honours_max_context_tokens_without_ant_gate() {
        let _max =
            crate::env_guard::EnvGuard::set("CLAUDE_CODE_MAX_CONTEXT_TOKENS", "1000000");
        let _user = crate::env_guard::EnvGuard::remove("USER_TYPE");
        assert_eq!(
            RequestFooter::new("totally-unknown", ProviderKind::Anthropic).capacity,
            "1000000"
        );
    }

    #[test]
    fn all_reported_fields_fit_a_wide_row_and_wrap_on_a_narrow_screen() {
        let now = Instant::now();
        let theme = Theme::from_name("dark");
        let footer = RequestFooter::new("部署[128k]", ProviderKind::OpenAiResponses);
        let effort = EffortReport::Requested("max".into());
        footer.usage.begin_request(now);
        footer.observe(&json!({"input_tokens":7,"output_tokens":6}), now);
        let observed = now + std::time::Duration::from_secs(2);
        for (width, budget) in [(125, 1), (48, 3), (30, 4)] {
            let rows = footer.rows(&effort, observed, width, budget, &theme);
            let text = rows
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            assert!(rows.len() <= budget && rows.iter().all(|row| row.width() <= width as usize));
            for expected in [
                "Model 部署[128k]",
                "Context 13/128000",
                "Output avg 3.0 tok/s",
                "Effort max requested",
            ] {
                assert!(
                    text.contains(expected),
                    "{expected} missing at {width}: {text}"
                );
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct RequestFooter {
    model: String,
    wire: ProviderKind,
    capacity: String,
    pub(super) usage: RequestUsage,
}

impl RequestFooter {
    pub(super) fn new(model: &str, wire: ProviderKind) -> Self {
        let local = crate::compact::model_context_window(model).max(0) as u64;
        let descriptor = crate::model_catalog::catalog().lookup_known(model, wire);
        // An explicit `[<n>k]`/`[<n>m]` suffix is the user's own number and wins
        // over the table. It is read from the marker itself, NOT from
        // `model_context_window`: that helper keeps legacy's
        // `CLAUDE_CODE_DISABLE_1M_CONTEXT` gate for the auto-compact decision,
        // but the switch only removes the 1M BETA from the wire (the request
        // still carries the whole window), and the capacity line reports what
        // the deployment can hold, not which beta headers are sent. Reading the
        // gated helper here showed a 1M deployment as 200k whenever the beta was
        // off.
        // `CLAUDE_CODE_MAX_CONTEXT_TOKENS` is the user's explicit declaration
        // of the real window and is honoured for every user (legacy's
        // `USER_TYPE=ant` gate left 1M gateway/custom models reading as the
        // 200k default here while the panel already showed more).
        // `model_context_window` puts it ahead of the suffix and the catalog,
        // so the capacity line agrees with the panel and the compact budget.
        let has_override = std::env::var("CLAUDE_CODE_MAX_CONTEXT_TOKENS")
            .ok()
            .and_then(|s| crate::compact::js_parse_int_radix10(&s))
            .is_some_and(|n| n > 0);
        let capacity = if has_override {
            local.to_string()
        } else if let Some(tokens) = crate::model_tiers::context_suffix_tokens(model) {
            tokens.to_string()
        } else if let Some(descriptor) = descriptor {
            descriptor.context_window.to_string()
        } else {
            format!("~{local}")
        };
        Self {
            model: model.to_owned(),
            wire,
            capacity,
            usage: RequestUsage::default(),
        }
    }

    pub(super) fn set_model(&mut self, model: &str, wire: ProviderKind) {
        if self.model != model || self.wire != wire {
            let mut next = Self::new(model, wire);
            next.usage = self.usage.clone();
            next.usage.begin_request(Instant::now());
            next.usage.restore(None, wire);
            *self = next;
        }
    }

    pub(super) fn observe(&self, report: &Value, now: Instant) {
        self.usage.observe(report, self.wire, now);
    }

    pub(super) fn wire(&self) -> ProviderKind {
        self.wire
    }

    /// Keep fields together on wrapping rows. If the available height only
    /// admits one row, spend the cells on all four values before long labels.
    pub(super) fn rows(
        &self,
        effort: &EffortReport,
        now: Instant,
        width: u16,
        budget: usize,
        theme: &Theme,
    ) -> Vec<Line<'static>> {
        if budget == 0 || width == 0 {
            return Vec::new();
        }
        let inset = super::ui::design::content_inset(width);
        let indent = " ".repeat(inset);
        let room = usize::from(width).saturating_sub(inset);
        let (used, rate) = self.usage.snapshot(now);
        let used = used.map_or_else(|| "—".into(), |n| n.to_string());
        let rate = rate.map_or_else(|| "—".into(), |n| format!("{n:.1}"));
        let model: String = self.model.chars().filter(|c| !c.is_control()).collect();
        let label = effort.label();
        let fields = [
            format!("Model {model}"),
            format!("Context {used}/{}", self.capacity),
            format!("Output avg {rate} tok/s"),
            format!("Effort {label}"),
        ];
        let mut rows = Vec::<String>::new();
        for field in fields {
            if let Some(last) = rows
                .last_mut()
                .filter(|last| band_width(last) + 3 + band_width(&field) <= room)
            {
                last.push_str(" · ");
                last.push_str(&field);
            } else {
                rows.push(truncate_to_width(&field, room));
            }
        }
        if rows.len() > budget {
            let compact = effort.requested_level().unwrap_or(&label);
            let values = format!("{used}/{} · {rate}/s · {compact}", self.capacity);
            let available = room.saturating_sub(band_width(&values) + 3);
            if budget == 1 && available > 0 {
                rows = vec![format!(
                    "{} · {values}",
                    truncate_to_width(&model, available)
                )];
            } else if budget >= 2 {
                rows = vec![
                    truncate_to_width(&format!("{model} · {compact}"), room),
                    truncate_to_width(
                        &format!("{used}/{} · {rate} tok/s avg", self.capacity),
                        room,
                    ),
                ];
            } else {
                rows = vec![truncate_to_width(&format!("{compact} · {model}"), room)];
            }
        }
        rows.into_iter()
            .map(|text| {
                Line::styled(
                    format!("{indent}{text}"),
                    theme.style("inactive").unwrap_or_default(),
                )
            })
            .collect()
    }
}
