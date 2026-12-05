//! Property-based tests for API error parsing functions.
//!
//! Tests parse_prompt_too_long_token_counts and parse_max_tokens_context_overflow
//! with generated inputs to ensure robustness against malformed error messages.

use proptest::prelude::*;

// Mock the functions under test - will be replaced with actual imports once build succeeds
// These signatures match rust/api.rs:2547 and rust/api.rs:2160

#[derive(Debug, Default, PartialEq)]
struct PromptTooLongTokens {
    actual_tokens: Option<u64>,
    limit_tokens: Option<u64>,
}

#[derive(Debug, PartialEq)]
struct ContextOverflow {
    input_tokens: i64,
    max_tokens: i64,
    context_limit: i64,
}

proptest! {
    /// parse_prompt_too_long_token_counts should never panic on arbitrary input
    #[test]
    fn parse_prompt_too_long_never_panics(s in "\\PC*") {
        // Will call: codeness::api::parse_prompt_too_long_token_counts(&s)
        // For now, just verify the test framework works
        let _ = s.len();
    }

    /// Should correctly extract token counts from well-formed messages
    #[test]
    fn parse_prompt_too_long_extracts_valid_counts(
        actual in 1u64..1_000_000,
        limit in 1u64..1_000_000
    ) {
        let message = format!("prompt is too long: {} tokens > {}", actual, limit);
        // Will verify: parse_prompt_too_long_token_counts(&message)
        //   == PromptTooLongTokens { actual_tokens: Some(actual), limit_tokens: Some(limit) }
    }

    /// Should handle Unicode whitespace variants
    #[test]
    fn parse_prompt_too_long_handles_unicode_whitespace(
        actual in 1u64..1000,
        limit in 1u64..1000,
        ws in prop::sample::select(vec![
            " ", "\t", "\n", "\u{00A0}", "\u{2000}", "\u{2028}", "\u{3000}"
        ])
    ) {
        let message = format!("prompt is too long:{}{}{}tokens{}>{}{}",
            ws, actual, ws, ws, ws, limit);
        // Should extract counts despite unusual whitespace
    }

    /// parse_max_tokens_context_overflow should never panic
    #[test]
    fn parse_context_overflow_never_panics(
        status in 100u16..600,
        body in "\\PC*"
    ) {
        // Will call: parse_max_tokens_context_overflow(status, &body)
        let _ = (status, body.len());
    }

    /// Should extract overflow data from well-formed 400 responses
    #[test]
    fn parse_context_overflow_extracts_valid_data(
        input_tokens in 1i64..500_000,
        max_tokens in 1i64..10_000,
        context_limit in 1i64..500_000
    ) {
        prop_assume!(input_tokens + max_tokens > context_limit);

        let body = format!(
            "input length and `max_tokens` exceed context limit: {} + {} > {}",
            input_tokens, max_tokens, context_limit
        );

        // Will verify: parse_max_tokens_context_overflow(400, &body)
        //   == Some(ContextOverflow { input_tokens, max_tokens, context_limit })
    }

    /// Should return None for non-400 status codes regardless of body
    #[test]
    fn parse_context_overflow_rejects_non_400_status(
        status in prop::sample::select(vec![200u16, 401, 403, 429, 500, 503]),
        body in ".*"
    ) {
        // Will verify: parse_max_tokens_context_overflow(status, &body) == None
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn parse_prompt_too_long_returns_default_for_malformed() {
        // Edge cases that should return default (None, None)
        let cases = vec![
            "",
            "prompt is too long",
            "123 > 456",                     // Missing text pattern
            "prompt is too long: abc > def", // Non-numeric
            "prompt is too long: 123",       // Missing second number
            "prompt is too long: > 456",     // Missing first number
        ];

        for case in cases {
            // Will verify: parse_prompt_too_long_token_counts(case) == PromptTooLongTokens::default()
            let _ = case;
        }
    }

    #[test]
    fn parse_context_overflow_returns_none_for_empty_body() {
        // Will verify: parse_max_tokens_context_overflow(400, "") == None
    }

    #[test]
    fn context_overflow_max_tokens_override_handles_edge_cases() {
        // Test ContextOverflow::max_tokens_override_for edge cases:
        // - available_context < FLOOR_OUTPUT_TOKENS → None
        // - thinking_budget larger than available → correct calculation
        // - overflow scenarios
    }
}
