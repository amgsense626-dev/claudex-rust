use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use ratatui::text::Line;
use serde_json::Value;

use super::{band_width, theme::Theme, truncate_to_width};
use crate::api::{EffortReport, ProviderKind};

const RATE_WINDOW: Duration = Duration::from_secs(10);

#[derive(Debug, Default)]
struct Usage {
    used: Option<u64>,
    input: Option<u64>,
    output: Option<u64>,
    observed_input: bool,
    arrivals: VecDeque<(Instant, u64)>,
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

    pub(super) fn begin_request(&self) {
        let mut usage = self.0.lock().unwrap_or_else(|p| p.into_inner());
        usage.input = None;
        usage.output = None;
    }

    pub(super) fn observe(&self, report: &Value, wire: ProviderKind, now: Instant) {
        let (input, output) = counts(report, wire);
        let mut usage = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(input) = input {
            let previous = usage.input.unwrap_or(0);
            let delta = input.saturating_sub(previous);
            usage.input = Some(previous.max(input));
            usage.observed_input = true;
            if delta > 0 {
                usage.arrivals.push_back((now, delta));
            }
        }
        usage.output = output.or(usage.output);
        if let Some(input) = usage.input {
            usage.used = Some(input.saturating_add(usage.output.unwrap_or(0)));
        }
    }

    fn snapshot(&self, now: Instant) -> (Option<u64>, Option<f64>) {
        let mut usage = self.0.lock().unwrap_or_else(|p| p.into_inner());
        while usage
            .arrivals
            .front()
            .is_some_and(|(time, _)| now.saturating_duration_since(*time) >= RATE_WINDOW)
        {
            usage.arrivals.pop_front();
        }
        let total = usage
            .arrivals
            .iter()
            .fold(0u64, |sum, (_, n)| sum.saturating_add(*n));
        (
            usage.used,
            usage
                .observed_input
                .then_some(total as f64 / RATE_WINDOW.as_secs_f64()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ten_second_input_rate_deduplicates_updates_and_expires_during_idle() {
        let usage = RequestUsage::default();
        let wire = ProviderKind::Anthropic;
        let start = Instant::now();
        assert_eq!(usage.snapshot(start), (None, None));
        usage.restore(Some(&json!({"input_tokens":30,"output_tokens":6})), wire);
        assert_eq!(usage.snapshot(start), (Some(36), None));
        usage.begin_request();
        usage.observe(
            &json!({"input_tokens":7,"cache_read_input_tokens":30}),
            wire,
            start,
        );
        let second = start + Duration::from_secs(1);
        usage.observe(
            &json!({"input_tokens":7,"cache_read_input_tokens":30,"output_tokens":6}),
            wire,
            second,
        );
        assert_eq!(usage.snapshot(second), (Some(43), Some(3.7)));
        usage.begin_request();
        usage.observe(&json!({"prompt_tokens":30,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":10}}), ProviderKind::OpenAiChat, second);
        assert_eq!(usage.snapshot(second), (Some(33), Some(6.7)));
        assert_eq!(usage.snapshot(start + RATE_WINDOW), (Some(33), Some(3.0)));
        assert_eq!(usage.snapshot(second + RATE_WINDOW), (Some(33), Some(0.0)));
    }

    #[test]
    fn all_reported_fields_fit_a_wide_row_and_wrap_on_a_narrow_screen() {
        let now = Instant::now();
        let theme = Theme::from_name("dark");
        let footer = RequestFooter::new("部署[128k]", ProviderKind::OpenAiResponses);
        let effort = EffortReport::Requested("max".into());
        footer.observe(&json!({"input_tokens":7,"output_tokens":6}), now);
        for (width, budget) in [(125, 1), (48, 3), (30, 4)] {
            let rows = footer.rows(&effort, now, width, budget, &theme);
            let text = rows
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            assert!(rows.len() <= budget && rows.iter().all(|row| row.width() <= width as usize));
            for expected in [
                "Model 部署[128k]",
                "Context 13/128000",
                "Input (10s) 0.7 tok/s",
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
        let has_suffix = !crate::model_tiers::split_context_suffix(model).1.is_empty()
            && !crate::config::env_truthy("CLAUDE_CODE_DISABLE_1M_CONTEXT");
        let has_override = std::env::var("USER_TYPE").as_deref() == Ok("ant")
            && std::env::var("CLAUDE_CODE_MAX_CONTEXT_TOKENS")
                .ok()
                .and_then(|s| crate::compact::js_parse_int_radix10(&s))
                .is_some_and(|n| n > 0);
        let capacity = if has_suffix || has_override {
            local.to_string()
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
            next.usage.begin_request();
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
            format!("Input (10s) {rate} tok/s"),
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
                        &format!("{used}/{} · {rate} tok/s (10s)", self.capacity),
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
