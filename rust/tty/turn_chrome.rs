use std::{
    io::{self, Write},
    time::{Duration, Instant},
};

use ratatui::text::{Line, Span};

use super::{
    BandKind, LiveBand, TurnFrame, colour, theme::Theme, truncate_to_width, write_styled_line,
};

#[derive(Clone, Debug)]
pub(super) struct TurnChrome {
    pub mode: Option<Line<'static>>,
    pub cycle_shortcut: String,
    pub effort: crate::api::EffortReport,
    pub footer: super::request_footer::RequestFooter,
    live_effort: Option<super::pending_effort::PendingEffort>,
    pub started: Instant,
    pub thinking: Option<Instant>,
    pub duration_enabled: bool,
    prior_tokens: u64,
    request_tokens: Option<u64>,
}

pub(super) fn publish_request_effort(
    live: &super::pending_effort::PendingEffort,
    report: &crate::api::EffortReport,
) {
    if let Ok(mut slot) = super::band_slot().lock()
        && let Some(chrome) = slot.as_mut().and_then(|band| band.turn_chrome.as_mut())
    {
        chrome.request_effort(live, report);
    }
}

fn duration(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

impl TurnChrome {
    pub fn new(state: &super::InteractiveState, now: Instant) -> Self {
        Self {
            mode: super::ui::permission_mode_segment(state),
            cycle_shortcut: super::ui::shortcut(state, "chat:cycleMode", "Chat", "shift+tab"),
            effort: state.identity.effort.clone(),
            footer: state.identity.request_footer().into_owned(),
            live_effort: None,
            started: now,
            thinking: None,
            prior_tokens: 0,
            request_tokens: None,
            duration_enabled: crate::commands::config_value("showTurnDuration")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
        }
    }

    fn request_effort(
        &mut self,
        live: &super::pending_effort::PendingEffort,
        report: &crate::api::EffortReport,
    ) {
        self.effort = report.clone();
        self.live_effort = Some(live.clone());
    }

    pub fn next_request(&mut self, now: Instant) {
        self.footer.usage.begin_request(now);
        self.prior_tokens = self
            .prior_tokens
            .saturating_add(self.request_tokens.take().unwrap_or(0));
    }

    pub fn usage(&mut self, usage: &serde_json::Value, now: Instant) {
        self.footer.observe(usage, now);
        if let Some(n) = ["output_tokens", "completion_tokens", "candidatesTokenCount"]
            .into_iter()
            .find_map(|key| usage.get(key)?.as_u64())
        {
            self.request_tokens = Some(n);
        }
    }

    pub fn restart(&mut self, now: Instant) {
        self.started = now;
        self.thinking = None;
        self.prior_tokens = 0;
        self.request_tokens = None;
    }

    pub fn status(
        &self,
        frame: &TurnFrame,
        now: Instant,
        width: usize,
        theme: &Theme,
    ) -> Line<'static> {
        let lead = truncate_to_width(
            &super::ui::busy_footer_text(frame.spinner, &frame.verb),
            width,
        );
        let mut parts = vec![duration(now.saturating_duration_since(self.started))];
        if let Some(next) = self
            .live_effort
            .as_ref()
            .and_then(|live| live.next_change())
        {
            parts.push(format!("next request: {next}"));
        }
        if self.request_tokens.is_some() || self.prior_tokens > 0 {
            let n = self
                .prior_tokens
                .saturating_add(self.request_tokens.unwrap_or(0));
            parts.push(if n < 1000 {
                format!("↓ {n} tokens")
            } else {
                format!("↓ {:.1}k tokens", n as f64 / 1000.0)
            });
        }
        let dim = theme.style("inactive").unwrap_or_default();
        let mut line = Line::from(Span::styled(
            lead,
            theme.style("claude").unwrap_or_default(),
        ));
        let room = width.saturating_sub(line.width());
        let mut shown = String::new();
        let mut used = 3; // space and parentheses
        for part in parts {
            let separator = if shown.is_empty() { "" } else { " · " };
            let needed = super::band_width(&part) + super::band_width(separator);
            if used + needed <= room {
                used += needed;
                shown.push_str(separator);
                shown.push_str(&part);
            }
        }
        if !shown.is_empty() {
            line.spans.push(Span::styled(format!(" ({shown})"), dim));
        }
        line
    }

    pub(super) fn controls(&self, width: usize) -> Line<'static> {
        let indent = " ".repeat(super::ui::design::content_inset(
            u16::try_from(width).unwrap_or(u16::MAX),
        ));
        let room = width.saturating_sub(indent.len());
        let mut line = self.mode.clone().unwrap_or_default();
        if line.width() > room {
            let label = line.to_string();
            let short = label.split(" (").next().unwrap_or(&label);
            let short = if super::band_width(short) <= room {
                short
            } else {
                short.trim_start_matches(|c: char| !c.is_alphabetic())
            };
            line = Line::styled(truncate_to_width(short, room), line.spans[0].style);
        }
        line.spans.insert(0, Span::raw(indent));
        line
    }

    pub fn duration_line(&self) -> Option<String> {
        let elapsed = self.started.elapsed();
        (self.duration_enabled && elapsed > Duration::from_secs(30))
            .then(|| format!("✻ Worked for {}", duration(elapsed)))
    }
}

impl LiveBand {
    pub(super) fn finish_thinking<W: Write>(&mut self, out: &mut W) -> io::Result<()> {
        let Some(start) = self.turn_chrome.as_mut().and_then(|c| c.thinking.take()) else {
            return Ok(());
        };
        self.erase(out)?;
        self.printed = None;
        self.text.clear();
        self.wrapped_rows.take();
        self.kind = BandKind::Assistant;
        let text = truncate_to_width(
            &format!(
                "  Thought for {} (ctrl+o to expand)",
                duration(start.elapsed())
            ),
            usize::from(self.width),
        );
        write_styled_line(
            &Line::styled(text, self.theme.style("inactive").unwrap_or_default()),
            colour::level(),
            out,
        )?;
        out.write_all(b"\r\n\r\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_usage_and_effort_are_derived_from_this_turn_only() {
        let now = Instant::now();
        let mut chrome = TurnChrome {
            mode: None,
            effort: crate::api::EffortReport::Requested("high".into()),
            footer: super::super::request_footer::RequestFooter::new(
                "model",
                crate::api::ProviderKind::OpenAiChat,
            ),
            live_effort: None,
            started: now,
            thinking: None,
            cycle_shortcut: "shift+tab".into(),
            duration_enabled: true,
            prior_tokens: 0,
            request_tokens: None,
        };
        let frame = TurnFrame {
            show_status: true,
            tip: None,
            started_at: now,
            ticked_at: now,
            spinner: 0,
            verb: "Working".into(),
        };
        let theme = Theme::from_name("dark");
        let status = |chrome: &TurnChrome| {
            chrome
                .status(&frame, now + Duration::from_secs(63), 90, &theme)
                .to_string()
        };
        assert!(status(&chrome).ends_with("(1m 3s)"));
        chrome.usage(&serde_json::json!({"output_tokens": 8}), now);
        chrome.usage(&serde_json::json!({"output_tokens": 12}), now);
        chrome.next_request(now);
        chrome.usage(&serde_json::json!({"completion_tokens": 3}), now);
        assert!(status(&chrome).contains("↓ 15 tokens"));
        assert!(!status(&chrome).contains("effort"));
        chrome.thinking = Some(now);
        assert_eq!(chrome.effort.requested_level(), Some("high"));
        use super::super::pending_effort::{EffortMirror, PendingEffort, RequestEffort};
        use crate::api::{EffortReport, RichOptions};
        let live = PendingEffort::default();
        let mirror = || {
            EffortMirror::new(
                RequestEffort {
                    level: Some("high".into()),
                    ..Default::default()
                },
                None,
                false,
                |options| {
                    options
                        .reasoning_effort
                        .clone()
                        .map_or(EffortReport::Auto, EffortReport::Requested)
                },
            )
        };
        let mut request = RichOptions::default();
        chrome.request_effort(&live, &live.snapshot(mirror(), &mut request));
        live.command("low");
        let waiting = status(&chrome);
        assert!(
            chrome.effort.requested_level() == Some("high")
                && waiting.contains("next request: low requested"),
            "{waiting}"
        );
        assert!(!waiting.contains("low effort requested"));
        chrome.request_effort(&live, &live.snapshot(mirror(), &mut request));
        assert_eq!(chrome.effort.requested_level(), Some("low"));
        assert!(!status(&chrome).contains("next request"));
        chrome.started = now - Duration::from_secs(63);
        assert_eq!(
            chrome.duration_line().as_deref(),
            Some("✻ Worked for 1m 3s")
        );
        chrome.restart(now);
        assert!(!status(&chrome).contains("tokens"));
        assert!(chrome.duration_line().is_none());
    }
}
