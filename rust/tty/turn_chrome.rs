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
    pub effort: Option<String>,
    live_effort: Option<super::pending_effort::PendingEffort>,
    pub started: Instant,
    pub thinking: Option<Instant>,
    pub duration_enabled: bool,
    prior_tokens: u64,
    request_tokens: Option<u64>,
}

fn requested_level(report: &crate::api::EffortReport) -> Option<String> {
    report.requested_level().map(str::to_owned)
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
            effort: requested_level(&state.identity.effort),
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
        self.effort = requested_level(report);
        self.live_effort = Some(live.clone());
    }

    pub fn next_request(&mut self) {
        self.prior_tokens = self
            .prior_tokens
            .saturating_add(self.request_tokens.take().unwrap_or(0));
    }

    pub fn usage(&mut self, usage: &serde_json::Value) {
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
        key_below: bool,
        theme: &Theme,
    ) -> Line<'static> {
        let verb = format!(
            "{} {}…",
            super::ui::spinner(frame.spinner),
            frame.verb.trim_end_matches('…')
        );
        let key = frame.interrupt_key.as_str();
        let interrupt = format!("{key} to interrupt");
        let short = format!("{key} stop");
        // Reserve an entire actionable label before spending cells on the verb or telemetry.
        let hint = if key_below || key.is_empty() {
            None
        } else {
            [interrupt.as_str(), short.as_str(), key]
                .into_iter()
                .find(|hint| super::band_width(hint) + 4 <= width)
                .or_else(|| (super::band_width(key) <= width).then_some(key))
        };
        let reserved = hint.map_or(0, |h| super::band_width(h) + 3);
        let lead = truncate_to_width(&verb, width.saturating_sub(reserved));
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
        if self.thinking.is_some()
            && let Some(effort) = &self.effort
        {
            parts.push(format!("{effort} effort requested"));
        }
        let dim = theme.style("inactive").unwrap_or_default();
        let mut line = Line::from(Span::styled(
            lead,
            theme.style("claude").unwrap_or_default(),
        ));
        let room = width.saturating_sub(line.width() + reserved);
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
        if let Some(hint) = hint {
            let separator = if line.width() == 0 { "" } else { " · " };
            line.spans.push(Span::styled(
                format!("{separator}{hint}"),
                theme.style("suggestion").unwrap_or_default(),
            ));
        }
        line
    }

    pub(super) fn controls(
        &self,
        frame: &TurnFrame,
        width: usize,
        multiline: bool,
        theme: &Theme,
    ) -> (Line<'static>, bool) {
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
        let mut has_key = false;
        if !multiline && !frame.interrupt_key.is_empty() {
            let key = frame.interrupt_key.as_str();
            let full = format!("{key} to interrupt");
            let stop = format!("{key} stop");
            let gap = if line.width() == 0 { "" } else { " · " };
            let free = room.saturating_sub(line.width() + super::band_width(gap));
            if let Some(hint) = [full.as_str(), stop.as_str(), key]
                .into_iter()
                .find(|s| super::band_width(s) <= free)
            {
                line.spans.push(Span::styled(
                    format!("{gap}{hint}"),
                    theme.style("suggestion").unwrap_or_default(),
                ));
                has_key = true;
            }
        }
        line.spans.insert(0, Span::raw(indent));
        (line, has_key)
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
            effort: Some("high".into()),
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
            interrupt_key: "esc".into(),
        };
        let theme = Theme::from_name("dark");
        let status = |chrome: &TurnChrome| {
            chrome
                .status(&frame, now + Duration::from_secs(63), 90, true, &theme)
                .to_string()
        };
        assert!(status(&chrome).ends_with("(1m 3s)"));
        chrome.usage(&serde_json::json!({"output_tokens": 8}));
        chrome.usage(&serde_json::json!({"output_tokens": 12}));
        chrome.next_request();
        chrome.usage(&serde_json::json!({"completion_tokens": 3}));
        assert!(status(&chrome).contains("↓ 15 tokens"));
        assert!(!status(&chrome).contains("effort"));
        chrome.thinking = Some(now);
        assert!(status(&chrome).contains("high effort requested"));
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
            waiting.contains("high effort requested")
                && waiting.contains("next request: low requested"),
            "{waiting}"
        );
        assert!(!waiting.contains("low effort requested"));
        chrome.request_effort(&live, &live.snapshot(mirror(), &mut request));
        assert!(status(&chrome).contains("low effort requested"));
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
