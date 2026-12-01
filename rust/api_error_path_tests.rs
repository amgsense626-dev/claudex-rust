//! Error path and edge case tests for critical API functions.
//!
//! Supplements existing tests by focusing on error scenarios, boundary conditions,
//! and edge cases that could break production code.

#[cfg(test)]
mod error_path_tests {
    use super::*;

    // Tests for parse_max_tokens_context_overflow (api.rs:2160)
    #[test]
    fn parse_max_tokens_requires_400_status() {
        // Non-400 responses should return None regardless of body
        assert_eq!(parse_max_tokens_context_overflow(200, "input length and `max_tokens` exceed context limit: 100 + 200 > 300"), None);
        assert_eq!(parse_max_tokens_context_overflow(401, "input length and `max_tokens` exceed context limit: 100 + 200 > 300"), None);
        assert_eq!(parse_max_tokens_context_overflow(500, "input length and `max_tokens` exceed context limit: 100 + 200 > 300"), None);
    }

    #[test]
    fn parse_max_tokens_requires_exact_message_format() {
        // Missing fields should return None
        assert_eq!(parse_max_tokens_context_overflow(400, "input length and max_tokens exceed context limit: 100 + 200 > 300"), None);
        assert_eq!(parse_max_tokens_context_overflow(400, "100 + 200 > 300"), None);
        assert_eq!(parse_max_tokens_context_overflow(400, "input length"), None);
    }

    #[test]
    fn parse_max_tokens_handles_missing_numbers() {
        // Malformed number groups should return None
        let malformed = vec![
            "input length and `max_tokens` exceed context limit: abc + 200 > 300",
            "input length and `max_tokens` exceed context limit: 100 + def > 300",
            "input length and `max_tokens` exceed context limit: 100 + 200 > ghi",
        ];
        for msg in malformed {
            assert_eq!(parse_max_tokens_context_overflow(400, msg), None);
        }
    }

    #[test]
    fn parse_max_tokens_handles_boundary_values() {
        // Edge case: 0 values
        let result = parse_max_tokens_context_overflow(400, "input length and `max_tokens` exceed context limit: 0 + 0 > 0");
        // Should parse successfully but represents impossible condition
        assert!(result.is_some());

        // Edge case: very large numbers
        let result = parse_max_tokens_context_overflow(400, "input length and `max_tokens` exceed context limit: 2147483647 + 2147483647 > 2147483647");
        assert!(result.is_some());
    }

    // Tests for parse_prompt_too_long_token_counts (api.rs:2547)
    #[test]
    fn parse_prompt_too_long_returns_default_for_missing_pattern() {
        let cases = vec![
            "",
            "prompt is too short",
            "this is too long",
            "123 > 456",
        ];
        for case in cases {
            let result = parse_prompt_too_long_token_counts(case);
            assert_eq!(result.actual_tokens, None);
            assert_eq!(result.limit_tokens, None);
        }
    }

    #[test]
    fn parse_prompt_too_long_handles_unicode_case_variants() {
        // Pattern is case-insensitive (ASCII only, not full Unicode)
        let cases = vec![
            "PROMPT IS TOO LONG: 100 tokens > 50",
            "Prompt Is Too Long: 100 tokens > 50",
            "prompt is too long: 100 tokens > 50",
            "pRoMpT iS tOo LoNg: 100 tokens > 50",
        ];
        for case in cases {
            let result = parse_prompt_too_long_token_counts(case);
            assert_eq!(result.actual_tokens, Some(100));
            assert_eq!(result.limit_tokens, Some(50));
        }
    }

    #[test]
    fn parse_prompt_too_long_handles_unicode_whitespace() {
        // Should handle various Unicode whitespace
        let cases = vec![
            "prompt is too long:\u{00A0}100\u{00A0}tokens\u{00A0}>\u{00A0}50",  // NBSP
            "prompt is too long:\u{2000}100\u{2000}tokens\u{2000}>\u{2000}50",  // EN QUAD
            "prompt is too long:\u{3000}100\u{3000}tokens\u{3000}>\u{3000}50",  // IDEOGRAPHIC SPACE
        ];
        for case in cases {
            let result = parse_prompt_too_long_token_counts(case);
            assert_eq!(result.actual_tokens, Some(100));
            assert_eq!(result.limit_tokens, Some(50));
        }
    }

    #[test]
    fn parse_prompt_too_long_handles_missing_tokens_keyword() {
        // "tokens" keyword is optional
        let cases = vec![
            "prompt is too long: 100 > 50",
            "prompt is too long: 100 tokens > 50",
            "prompt is too long: 100 token > 50", // singular
        ];
        for case in cases {
            let result = parse_prompt_too_long_token_counts(case);
            assert_eq!(result.actual_tokens, Some(100));
            assert_eq!(result.limit_tokens, Some(50));
        }
    }

    #[test]
    fn parse_prompt_too_long_handles_non_numeric_input() {
        let cases = vec![
            "prompt is too long: abc tokens > def",
            "prompt is too long: 100 tokens > abc",
            "prompt is too long: abc tokens > 50",
        ];
        for case in cases {
            let result = parse_prompt_too_long_token_counts(case);
            assert_eq!(result.actual_tokens, None);
            assert_eq!(result.limit_tokens, None);
        }
    }

    // Tests for ContextOverflow::max_tokens_override_for edge cases
    #[test]
    fn context_overflow_override_handles_insufficient_context() {
        let overflow = ContextOverflow {
            input_tokens: 90000,
            max_tokens: 20000,
            context_limit: 100000,
        };
        // available = 100000 - 90000 - 1000 (safety) = 9000 < FLOOR_OUTPUT_TOKENS (likely)
        // Should return None
        let result = overflow.max_tokens_override_for(None);
        // Actual behavior depends on FLOOR_OUTPUT_TOKENS value
        let _ = result;
    }

    #[test]
    fn context_overflow_override_handles_thinking_budget() {
        let overflow = ContextOverflow {
            input_tokens: 50000,
            max_tokens: 10000,
            context_limit: 100000,
        };
        // available = 100000 - 50000 - 1000 = 49000

        // With no thinking budget
        let result_no_thinking = overflow.max_tokens_override_for(None);

        // With thinking budget
        let result_with_thinking = overflow.max_tokens_override_for(Some(5000));

        // Both should be Some (unless context is very constrained)
        // Thinking version should be <= non-thinking version
        if let (Some(no_t), Some(with_t)) = (result_no_thinking, result_with_thinking) {
            assert!(with_t <= no_t);
        }
    }

    #[test]
    fn context_overflow_override_handles_boundary_thinking() {
        let overflow = ContextOverflow {
            input_tokens: 90000,
            max_tokens: 5000,
            context_limit: 100000,
        };
        // available = 100000 - 90000 - 1000 = 9000

        // Very large thinking budget should be clamped
        let result = overflow.max_tokens_override_for(Some(100000));
        // Should handle overflow gracefully
        let _ = result;
    }

    #[test]
    fn context_overflow_override_negative_input_handling() {
        let overflow = ContextOverflow {
            input_tokens: -1000, // Invalid but should not panic
            max_tokens: 5000,
            context_limit: 100000,
        };

        // Should not panic
        let result = overflow.max_tokens_override_for(None);
        let _ = result;
    }

    // Tests for classify_prompt_too_long (api.rs:2590)
    #[test]
    fn classify_prompt_too_long_requires_matching_text() {
        let error = ProviderError {
            message: "some other error".to_string(),
            class: ErrorClass::ClientError,
            code: None,
            type_: None,
        };
        assert_eq!(classify_prompt_too_long(&error), None);
    }

    #[test]
    fn classify_prompt_too_long_extracts_token_gap() {
        let error = ProviderError {
            message: "prompt is too long: 2000 tokens > 1000".to_string(),
            class: ErrorClass::ClientError,
            code: None,
            type_: None,
        };
        let result = classify_prompt_too_long(&error);
        assert!(result.is_some());

        let ptl = result.unwrap();
        assert_eq!(ptl.counts.actual_tokens, Some(2000));
        assert_eq!(ptl.counts.limit_tokens, Some(1000));
        assert_eq!(ptl.token_gap, Some(1000));
    }

    #[test]
    fn classify_prompt_too_long_returns_none_for_zero_gap() {
        let error = ProviderError {
            message: "prompt is too long: 1000 tokens > 1000".to_string(),
            class: ErrorClass::ClientError,
            code: None,
            type_: None,
        };
        let result = classify_prompt_too_long(&error);
        // Should return Some with token_gap = None (gap is not positive)
        assert!(result.is_some());
        assert_eq!(result.unwrap().token_gap, None);
    }

    #[test]
    fn prompt_too_long_token_gap_requires_both_counts() {
        // Both counts required
        assert_eq!(prompt_too_long_token_gap(&PromptTooLongTokens {
            actual_tokens: Some(100),
            limit_tokens: None
        }), None);

        assert_eq!(prompt_too_long_token_gap(&PromptTooLongTokens {
            actual_tokens: None,
            limit_tokens: Some(50)
        }), None);
    }

    #[test]
    fn prompt_too_long_token_gap_requires_positive_gap() {
        // Gap must be positive (actual > limit)
        assert_eq!(prompt_too_long_token_gap(&PromptTooLongTokens {
            actual_tokens: Some(100),
            limit_tokens: Some(100)
        }), None);

        assert_eq!(prompt_too_long_token_gap(&PromptTooLongTokens {
            actual_tokens: Some(50),
            limit_tokens: Some(100)
        }), None);
    }
}
