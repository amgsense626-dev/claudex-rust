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
    /// When the provider last reported output tokens. The rate is measured to
    /// this instant, not to the render/turn-end clock: time spent after the
    /// stream (tool execution, UI work) is not generation time, and repainting
    /// between usages must not make the shown rate decay.
    last_output_observed: Option<Instant>,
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

/// Compact token capacity for the footer row: `1000000` -> `1M`,
/// `128000` -> `128k`, `~200000` -> `~200k`. A short window stays exact; a
/// non-numeric capacity passes through unchanged.
fn compact_capacity(raw: &str) -> String {
    let (prefix, digits) = raw.strip_prefix('~').map_or(("", raw), |rest| ("~", rest));
    let Ok(count) = digits.parse::<u64>() else {
        return raw.to_owned();
    };
    if count >= 1_000_000 {
        return if count % 1_000_000 == 0 {
            format!("{prefix}{}M", count / 1_000_000)
        } else {
            // One decimal, rounded: 1_500_000 -> `1.5M`, 1_999_999 -> `2.0M`.
            let tenths = count.saturating_add(50_000) / 100_000;
            format!("{prefix}{}.{}M", tenths / 10, tenths % 10)
        };
    }
    if count >= 1_000 {
        return if count % 1_000 == 0 {
            format!("{prefix}{}k", count / 1_000)
        } else {
            format!("{prefix}{}k", count.saturating_add(500) / 1_000)
        };
    }
    raw.to_owned()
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
        usage.last_output_observed = None;
        usage.observed_output = false;
        usage.final_rate = None;
    }

    pub(super) fn observe(&self, report: &Value, wire: ProviderKind, now: Instant) {
        let (input, output) = counts(report, wire);
        let mut usage = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(input) = input {
            usage.input = Some(usage.input.unwrap_or(0).max(input));
        }
        if let Some(output) = output {
            usage.output = Some(usage.output.unwrap_or(0).max(output));
            usage.observed_output = true;
            usage.last_output_observed = Some(now);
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
                    let measured_to = usage.last_output_observed.unwrap_or(now);
                    let elapsed = measured_to.saturating_duration_since(started);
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
        let third = second + std::time::Duration::from_secs(3);
        usage.observe(
            &json!({
                "prompt_tokens":30,
                "completion_tokens":12,
                "prompt_tokens_details":{"cached_tokens":10}
            }),
            ProviderKind::OpenAiChat,
            third,
        );
        assert_eq!(usage.snapshot(third), (Some(42), Some(4.0)));
        usage.finish(third);
        assert_eq!(
            usage.snapshot(second + std::time::Duration::from_secs(13)),
            (Some(42), Some(4.0))
        );
    }

    /// A new request must clear the previous turn's pinned rate and observation
    /// state, or the footer keeps showing the old speed for the new turn.
    #[test]
    fn begin_request_clears_a_pinned_rate_and_restarts_the_window() {
        let usage = RequestUsage::default();
        let start = Instant::now();
        usage.begin_request(start);
        let end = start + std::time::Duration::from_secs(1);
        usage.observe(&json!({"output_tokens":10}), ProviderKind::Anthropic, end);
        usage.finish(end);
        assert_eq!(usage.snapshot(end).1, Some(10.0));
        usage.begin_request(end);
        assert_eq!(
            usage.snapshot(end).1,
            None,
            "the pinned rate belongs to the previous request"
        );
    }

    #[test]
    fn a_finished_turn_commits_its_rate_and_context_into_the_idle_footer() {
        // The idle footer the prompt reads, and the band's clone of it.
        let mut identity = crate::tty::identity::Identity::default();
        let band = RequestFooter::new("Balance", ProviderKind::Anthropic);
        let start = Instant::now();
        band.usage.begin_request(start);
        let finished = start + std::time::Duration::from_secs(2);
        band.usage.observe(
            &json!({"input_tokens":7,"output_tokens":6}),
            ProviderKind::Anthropic,
            finished,
        );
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
        let enabled = crate::env_guard::EnvGuard::set_multiple(&[
            // Clear the host-injected default so an unknown id can still show
            // the `~` conservative marker.
            ("CLAUDE_CODE_MAX_CONTEXT_TOKENS", ""),
            ("CLAUDE_CODE_DISABLE_1M_CONTEXT", "0"),
        ]);
        for (model, wire, expected) in [
            ("gpt-4.1", ProviderKind::OpenAiChat, "1000000"),
            ("o3", ProviderKind::OpenAiChat, "1000000"),
            ("gpt-5", ProviderKind::OpenAiChat, "400000"),
            ("gpt-4o", ProviderKind::OpenAiChat, "128000"),
            ("claude-opus-4-6", ProviderKind::Anthropic, "1000000"),
            ("claude-sonnet-4-6", ProviderKind::Anthropic, "1000000"),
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
        // `EnvGuard`'s test-env mutex is not reentrant: two nested guards on one
        // thread deadlock the whole test binary (and every other test that needs the
        // env lock). Set both variables through one combined guard.
        let _env = crate::env_guard::EnvGuard::set_multiple(&[
            ("CLAUDE_CODE_MAX_CONTEXT_TOKENS", "1000000"),
            ("USER_TYPE", "not-ant"),
        ]);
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
        let observed = now + std::time::Duration::from_secs(2);
        footer.observe(&json!({"input_tokens":7,"output_tokens":6}), observed);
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
                "Context 13/128k",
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

    #[test]
    fn capacity_compacts_millions_and_thousands_readably() {
        for (raw, expected) in [
            ("1000000", "1M"),
            ("1500000", "1.5M"),
            ("128000", "128k"),
            ("200000", "200k"),
            ("~200000", "~200k"),
            ("999", "999"),
            ("—", "—"),
        ] {
            assert_eq!(compact_capacity(raw), expected, "{raw}");
        }
    }

    #[test]
    fn a_million_token_window_and_the_context_field_survive_a_one_row_budget() {
        let now = Instant::now();
        let theme = Theme::from_name("dark");
        // The catalog gives this deployment a 1M window; no env override is
        // needed, so the test documents the catalog path the header now uses.
        let footer = RequestFooter::new("claude-sonnet-4-6", ProviderKind::Anthropic);
        assert_eq!(footer.capacity, "1000000");
        footer.usage.begin_request(now);
        footer.observe(&json!({"input_tokens":999_000,"output_tokens":1000}), now);
        let observed = now + std::time::Duration::from_secs(2);
        let effort = EffortReport::Requested("max".into());
        // At 20 columns the raw `1000000/1000000` would overflow; the compact
        // pair plus the effort field must all still be on the one row.
        for width in [20u16, 24, 40] {
            let rows = footer.rows(&effort, observed, width, 1, &theme);
            assert_eq!(rows.len(), 1);
            let text = rows[0].to_string();
            assert!(
                rows.iter().all(|row| row.width() <= usize::from(width)),
                "{width}: {text:?}"
            );
            assert!(text.contains("/1M"), "{width}: {text:?}");
            if width >= 40 {
                assert!(text.contains("max"), "{width}: {text:?}");
            }
        }
    }

    #[test]
    fn a_cjk_model_id_is_clipped_by_display_width_without_losing_the_context_field() {
        let now = Instant::now();
        let theme = Theme::from_name("dark");
        let footer = RequestFooter::new("模型部署名称很长[128k]", ProviderKind::OpenAiResponses);
        let observed = now;
        let effort = EffortReport::Auto;
        for width in [12u16, 16, 20, 32] {
            let rows = footer.rows(&effort, observed, width, 1, &theme);
            assert!(
                rows.iter().all(|row| row.width() <= usize::from(width)),
                "{width}: {rows:?}"
            );
            let text = rows[0].to_string();
            assert!(
                text.contains("…") || text.contains("/128k"),
                "{width}: {text:?}"
            );
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct RequestFooter {
    model: String,
    wire: ProviderKind,
    pub(super) capacity: String,
    pub(super) usage: RequestUsage,
}

impl RequestFooter {
    pub(super) fn new(model: &str, wire: ProviderKind) -> Self {
        let local = crate::compact::model_context_window(model).max(0) as u64;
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
            // The marker is the user's own number and stays authoritative even
            // when `CLAUDE_CODE_DISABLE_1M_CONTEXT` suppresses the beta gate.
            tokens.to_string()
        } else if local > 0 {
            // `model_context_window` already applied deployment discovery,
            // router-qualified ids and the catalog. Re-reading the descriptor
            // here made the footer disagree with the panel and auto-compact
            // for gateway overrides and router-prefixed ids. The `~` marker
            // survives for ids neither the table nor a deployment knows.
            let known = crate::model_catalog::catalog()
                .lookup_any_known(model)
                .is_some()
                || crate::deployment_limits::context_window_for(None, model).is_some();
            if known {
                local.to_string()
            } else {
                format!("~{local}")
            }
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
        // `1M`/`128k` keeps a million-token window readable in a narrow row;
        // the raw `1000000/1000000` overflowed or elided the very number the
        // field exists to show.
        let capacity = compact_capacity(&self.capacity);
        let label = effort.label();
        let fields = [
            format!("Model {model}"),
            format!("Context {used}/{capacity}"),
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
            let values = format!("{used}/{capacity} · {rate}/s · {compact}");
            let available = room.saturating_sub(band_width(&values) + 3);
            if budget == 1 && available > 0 {
                rows = vec![format!(
                    "{} · {values}",
                    truncate_to_width(&model, available)
                )];
            } else if budget >= 2 {
                rows = vec![
                    truncate_to_width(&format!("{model} · {compact}"), room),
                    truncate_to_width(&format!("{used}/{capacity} · {rate} tok/s avg"), room),
                ];
            } else {
                // One row with no room beside the values: the model id must
                // yield, never the context/effort fields. Truncating the
                // values block still leaves the starting `used/capacity`.
                rows = vec![truncate_to_width(&values, room)];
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
