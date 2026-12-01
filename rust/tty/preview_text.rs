use super::{
    STREAM_BAND_MAX_BYTES, copy_layout::MessageRow, markdown::stream_fence::FencePrefix,
    preview_display::DisplayCarry, theme::Theme, ui,
};

#[derive(Clone, Debug, Default)]
pub(super) struct PreviewText {
    raw: String,
    display: DisplayCarry,
    fence: FencePrefix,
}

impl PreviewText {
    pub(super) fn raw(&self) -> &str {
        &self.raw
    }

    pub(super) fn clear(&mut self) {
        self.raw.clear();
        self.display = DisplayCarry::default();
        self.fence = FencePrefix::default();
    }

    pub(super) fn push(&mut self, delta: &str) {
        let keep_old = STREAM_BAND_MAX_BYTES.saturating_sub(delta.len());
        let cut_old = self
            .raw
            .ceil_char_boundary(self.raw.len().saturating_sub(keep_old));
        let cut_new = delta.ceil_char_boundary(delta.len().saturating_sub(STREAM_BAND_MAX_BYTES));
        if cut_old != 0 {
            self.display
                .scan(&self.raw[..cut_old], |ch| self.fence.scan_char(ch));
            self.raw.drain(..cut_old);
        }
        if cut_new != 0 {
            self.display
                .scan(&delta[..cut_new], |ch| self.fence.scan_char(ch));
        }
        self.raw.push_str(&delta[cut_new..]);
    }

    pub(super) fn visible(&self) -> std::borrow::Cow<'_, str> {
        self.display.suffix(&self.raw)
    }

    pub(super) fn rows(&self, width: u16, theme: &Theme) -> Vec<MessageRow> {
        let text = self.visible();
        ui::assistant_tail_rows(&text, width, theme, self.fence.lead(&text))
    }

    #[cfg(test)]
    pub(super) fn capacity(&self) -> usize {
        self.raw.capacity()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tty::{BandKind, LiveBand, TurnEvent};

    fn ending_from(rows: &[MessageRow], marker: &str) -> Vec<MessageRow> {
        let start = rows
            .iter()
            .position(|row| row.line.to_string().contains(marker))
            .unwrap_or_else(|| panic!("missing {marker}"));
        rows[start..].to_vec()
    }

    fn compare_tail(removed: &str, suffix: &str, marker: &str) {
        assert_eq!(suffix.len(), STREAM_BAND_MAX_BYTES);
        let raw = format!("{removed}{suffix}");
        let theme = Theme::from_name("dark-ansi");
        let expected = ui::assistant_review_rows(&raw, 52, &theme);
        for chunk in [1, 173, 2100, usize::MAX] {
            let mut preview = PreviewText::default();
            let mut rest = raw.as_str();
            while !rest.is_empty() {
                let n = rest.ceil_char_boundary(chunk.min(rest.len()));
                preview.push(&rest[..n]);
                rest = &rest[n..];
            }
            assert_eq!(preview.raw(), suffix);
            let actual = preview.rows(52, &theme);
            assert_eq!(
                ending_from(&actual, marker),
                ending_from(&expected, marker),
                "prefix {removed:?}, chunk {chunk}"
            );
        }
    }

    fn padded(start: &str, body: &str) -> String {
        let n = STREAM_BAND_MAX_BYTES - start.len() - body.len();
        format!("{start}{}{body}", "x".repeat(n))
    }

    #[test]
    fn streaming_suffix_matches_full_rows_across_an_evicted_osc_and_crlf_fence() {
        let body = "\n    let marker99 = \"**CODE**\";\n```\n\n**AFTER99**\nend99";
        let suffix = padded("\n```ignored\u{7}\n", body);
        compare_tail("\x1b[31m```RUST\x1b[0m\r\n\x1b]0;", &suffix, "marker99");
        let suffix = padded("\n", body);
        compare_tail(" ```rs\r", &suffix, "marker99");
    }

    #[test]
    fn a_cut_inside_open_or_close_markers_preserves_the_remaining_blocks() {
        let suffix = padded(
            "~~python\n",
            "\n    print(\"**MARK100**\")\n~~~~\n\n**AFTER100**\nend100",
        );
        compare_tail("intro\n  ~~", &suffix, "MARK100");
        let suffix = padded("~ \t\n", "\n\n**AFTER101**\nend101");
        compare_tail("~~~~py\n    print(1)\n ~~~", &suffix, "AFTER101");
    }

    #[test]
    fn a_reasoning_tail_does_not_display_the_payload_of_a_split_terminal_control() {
        let mut band = LiveBand::with_rows(80, 6);
        let input = format!(
            "before\x1b]0;{}\x07first\r\nsecond",
            "NOT VISIBLE".repeat(1300)
        );
        band.push(BandKind::Reasoning, &input).unwrap();
        assert_eq!(band.rows(), ["∴ first", "∴ second"]);
    }

    #[test]
    fn discard_state_is_independent_of_the_newest_delta_and_resets_between_phases() {
        let theme = Theme::from_name("dark-ansi");
        let mut s = PreviewText::default();
        s.push("```rust\n");
        s.push(&format!(
            "{}\n    let HOLD = \"**star**\";",
            "pad\n".repeat(2500)
        ));
        let frozen = s.clone();
        assert!(
            s.rows(44, &theme)
                .iter()
                .any(|r| r.line.to_string() == "      let HOLD = \"**star**\";")
        );
        s.push("\n```\n\n**after**\nend");
        assert!(
            s.rows(44, &theme)
                .iter()
                .any(|r| r.line.to_string() == "  after")
        );
        s.clear();
        s.push("**new**");
        assert_eq!(s.rows(44, &theme)[0].line.to_string(), "● new");
        assert!(
            frozen
                .rows(38, &theme)
                .iter()
                .any(|r| r.line.to_string() == "      let HOLD = \"**star**\";")
        );
        for event in [
            TurnEvent::TurnFinished,
            TurnEvent::ProviderRequestStarted,
            TurnEvent::ReasoningText("reason".into()),
        ] {
            let mut band = LiveBand::with_rows(50, 6);
            band.text = frozen.clone();
            band.apply(&mut Vec::new(), &event).unwrap();
            band.push(BandKind::Assistant, "**new**").unwrap();
            assert_eq!(band.rows(), ["● new"]);
        }
    }
}
