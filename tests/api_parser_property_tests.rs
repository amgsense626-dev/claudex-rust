//! Generated inputs exercise the same parsers the live retry loop uses.

use codeness::api_errors::{
    ContextOverflow, FLOOR_OUTPUT_TOKENS, PromptTooLongTokens, parse_max_tokens_context_overflow,
    parse_prompt_too_long_token_counts,
};
use proptest::prelude::*;

proptest! {
    #[test]
    fn parse_prompt_too_long_never_panics(s in "\\PC*") {
        let _ = parse_prompt_too_long_token_counts(&s);
    }

    #[test]
    fn parse_prompt_too_long_extracts_valid_counts(
        actual in 1u64..1_000_000, limit in 1u64..1_000_000
    ) {
        let message = format!("prompt is too long: {actual} tokens > {limit}");
        prop_assert_eq!(parse_prompt_too_long_token_counts(&message), PromptTooLongTokens {
            actual_tokens: Some(actual), limit_tokens: Some(limit),
        });
    }

    #[test]
    fn parse_prompt_too_long_handles_unicode_whitespace(
        actual in 1u64..1000, limit in 1u64..1000,
        ws in prop::sample::select(vec![" ", "\t", "\n", "\u{00A0}", "\u{2000}", "\u{2028}", "\u{3000}", "\u{FEFF}"])
    ) {
        let message = format!("prompt is too long:{ws}{actual}{ws}tokens{ws}>{ws}{limit}");
        prop_assert_eq!(parse_prompt_too_long_token_counts(&message), PromptTooLongTokens {
            actual_tokens: Some(actual), limit_tokens: Some(limit),
        });
    }

    #[test]
    fn parse_context_overflow_never_panics(status in 100u16..600, body in "\\PC*") {
        let _ = parse_max_tokens_context_overflow(status, &body);
    }

    #[test]
    fn parse_context_overflow_extracts_valid_data(
        input_tokens in 1i64..500_000, max_tokens in 1i64..10_000,
        context_limit in 1i64..500_000
    ) {
        let body = format!("input length and `max_tokens` exceed context limit: {input_tokens} + {max_tokens} > {context_limit}");
        prop_assert_eq!(parse_max_tokens_context_overflow(400, &body), Some(ContextOverflow {
            input_tokens, max_tokens, context_limit,
        }));
    }

    #[test]
    fn parse_context_overflow_rejects_non_400_status(
        status in prop::sample::select(vec![200u16,401,403,429,500,503]), body in ".*"
    ) {
        prop_assert_eq!(parse_max_tokens_context_overflow(status, &body), None);
    }
}

#[test]
fn malformed_and_overflowing_provider_numbers_are_rejected() {
    for text in [
        "",
        "prompt is too long",
        "123 > 456",
        "prompt is too long: abc > def",
        "prompt is too long: 123",
    ] {
        assert_eq!(
            parse_prompt_too_long_token_counts(text),
            PromptTooLongTokens::default()
        );
    }
    assert_eq!(parse_max_tokens_context_overflow(400, ""), None);
    assert_eq!(
        parse_max_tokens_context_overflow(
            400,
            "input length and `max_tokens` exceed context limit: 999999999999999999999999 + 1 > 2"
        ),
        None
    );
}

#[test]
fn openai_context_overflow_separates_requested_total_from_input_tokens() {
    for body in [
        "This model's maximum context length is 16385 tokens. However, you requested 17426 tokens (1530 in the messages, 15896 in the completion). Please reduce the length of the messages or completion.",
        "This model's maximum context length is 16385 tokens. However, you requested 17426 tokens (1530 in your prompt; 15896 for the completion).",
        "This model's maximum context length is 16385 tokens. However, you requested 17426 tokens, with 15896 in the completion.",
    ] {
        let overflow = parse_max_tokens_context_overflow(400, body).unwrap();
        assert_eq!(overflow.input_tokens, 1530, "{body}");
        assert_eq!(overflow.max_tokens, 15896, "{body}");
        assert_eq!(overflow.context_limit, 16385, "{body}");
        assert_eq!(overflow.max_tokens_override_for(None), Some(13855));
    }
}

#[test]
fn openai_context_overflow_uses_supported_gateway_validation_statuses() {
    let body = "This model's maximum context length is 32768 tokens. However, your messages resulted in 2048 tokens.";
    for status in [400, 413, 422] {
        let overflow = parse_max_tokens_context_overflow(status, body).unwrap();
        assert_eq!(overflow.input_tokens, 2048, "status {status}");
        assert_eq!(overflow.context_limit, 32768, "status {status}");
        assert_eq!(overflow.max_tokens_override_for(None), Some(29720));
    }
    for status in [200, 401, 403, 429, 500] {
        assert_eq!(parse_max_tokens_context_overflow(status, body), None);
    }
}

#[test]
fn output_override_checks_the_floor_and_uses_saturating_arithmetic() {
    let mut overflow = ContextOverflow {
        input_tokens: 9_000,
        max_tokens: 20_000,
        context_limit: 10_000,
    };
    assert_eq!(overflow.max_tokens_override_for(None), None);
    overflow.input_tokens = 6_000;
    assert_eq!(
        overflow.max_tokens_override_for(None),
        Some(FLOOR_OUTPUT_TOKENS as u32)
    );
    assert_eq!(overflow.max_tokens_override_for(Some(4_000)), Some(4_001));
    assert_eq!(overflow.max_tokens_override_for(Some(u64::MAX)), None);
    overflow.input_tokens = i64::MAX;
    overflow.context_limit = i64::MIN;
    assert_eq!(overflow.max_tokens_override_for(None), None);
}
