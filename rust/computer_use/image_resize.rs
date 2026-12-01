//! Port of `packages/@ant/computer-use-mcp/src/imageResize.ts`, the algorithm
//! `executor.ts` reaches through `computeTargetDims` (`executor.ts:60-68`).
//!
//! Why this exists at all: the API backend runs its own image transcoder. If a
//! screenshot arrives larger than the vision budget, the server resizes it — and
//! then the model's click coordinates are in the *server's* space while
//! `scaleCoord` assumed the *client's*, which is a silent ~14% click error. Pre-
//! sizing to this function's output makes the transcoder's early-return fire, so
//! nothing is resized server-side and the coordinate space stays coherent.
//!
//! The long-edge cap alone is insufficient: 1568×1014 (a 16" MBP aspect ratio)
//! is 56×37 = 2072 tokens, over the 1568 budget, and gets server-resized to
//! 1372×887. Hence the token-budget term in [`target_image_size`].
//!
//! Ported verbatim from the Rust transcoder's TS port (`resize.rs:91-155` per
//! the source comment), including the recursion for portrait inputs and the
//! `Math.floor((px - 1) / pxPerToken) + 1` ceil-div.

/// `ResizeParams` (`imageResize.ts:15-19`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResizeParams {
    pub px_per_token: f64,
    pub max_target_px: f64,
    pub max_target_tokens: f64,
}

/// `API_RESIZE_PARAMS` (`imageResize.ts:26-30`) — production defaults matching
/// `resize.rs:160-164`. The vision encoder uses 28px tiles; 1568 is both the
/// long-edge cap (56 tiles) and the token budget.
pub const API_RESIZE_PARAMS: ResizeParams = ResizeParams {
    px_per_token: 28.0,
    max_target_px: 1568.0,
    max_target_tokens: 1568.0,
};

/// `nTokensForPx` (`imageResize.ts:33-35`).
///
/// The source writes it as `Math.floor((px - 1) / pxPerToken) + 1` rather than
/// `Math.ceil` because that is an exact integer ceil-div and matches
/// `resize.rs:74-76`. Preserved as written so a zero or negative input behaves
/// identically to the original (a `0` px edge yields `0`, not `1`).
pub fn n_tokens_for_px(px: f64, px_per_token: f64) -> f64 {
    ((px - 1.0) / px_per_token).floor() + 1.0
}

/// `nTokensForImg` (`imageResize.ts:37-43`).
pub fn n_tokens_for_img(width: f64, height: f64, px_per_token: f64) -> f64 {
    n_tokens_for_px(width, px_per_token) * n_tokens_for_px(height, px_per_token)
}

/// `targetImageSize` (`imageResize.ts:60-108`) — binary search along width for
/// the largest size that preserves aspect ratio, keeps both edges within
/// `max_target_px`, and stays within `max_target_tokens`.
///
/// Returns `(width, height)`. No-op when the input already satisfies all three.
pub fn target_image_size(width: f64, height: f64, params: ResizeParams) -> (f64, f64) {
    let ResizeParams {
        px_per_token,
        max_target_px,
        max_target_tokens,
    } = params;

    if width <= max_target_px
        && height <= max_target_px
        && n_tokens_for_img(width, height, px_per_token) <= max_target_tokens
    {
        return (width, height);
    }

    // Normalize to landscape for the search; transpose the result back.
    if height > width {
        let (w, h) = target_image_size(height, width, params);
        return (h, w);
    }

    let aspect_ratio = width / height;

    // Loop invariant: `lower_bound_width` is always valid, `upper_bound_width`
    // always invalid. ~12 iterations for a 4000px image.
    let mut upper_bound_width = width;
    let mut lower_bound_width = 1.0;

    loop {
        if lower_bound_width + 1.0 == upper_bound_width {
            return (
                lower_bound_width,
                (lower_bound_width / aspect_ratio).round().max(1.0),
            );
        }

        let middle_width = ((lower_bound_width + upper_bound_width) / 2.0).floor();
        let middle_height = (middle_width / aspect_ratio).round().max(1.0);

        if middle_width <= max_target_px
            && n_tokens_for_img(middle_width, middle_height, px_per_token) <= max_target_tokens
        {
            lower_bound_width = middle_width;
        } else {
            upper_bound_width = middle_width;
        }
    }
}

/// `executor.ts:60-68` — logical → physical → API target dims. The physical step
/// is `Math.round(logical * scaleFactor)`, which is why a Retina display's 2x
/// lands on the search with doubled edges.
pub fn compute_target_dims(
    logical_width: f64,
    logical_height: f64,
    scale_factor: f64,
) -> (f64, f64) {
    let phys_w = (logical_width * scale_factor).round();
    let phys_h = (logical_height * scale_factor).round();
    target_image_size(phys_w, phys_h, API_RESIZE_PARAMS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(w: f64, h: f64) -> f64 {
        n_tokens_for_img(w, h, API_RESIZE_PARAMS.px_per_token)
    }

    #[test]
    fn params_are_the_locked_production_values() {
        assert_eq!(API_RESIZE_PARAMS.px_per_token, 28.0);
        assert_eq!(API_RESIZE_PARAMS.max_target_px, 1568.0);
        assert_eq!(API_RESIZE_PARAMS.max_target_tokens, 1568.0);
    }

    #[test]
    fn ceil_div_matches_the_integer_form() {
        // resize.rs:74-76: exact ceil, no float slop.
        assert_eq!(n_tokens_for_px(28.0, 28.0), 1.0);
        assert_eq!(n_tokens_for_px(29.0, 28.0), 2.0);
        assert_eq!(n_tokens_for_px(56.0, 28.0), 2.0);
        assert_eq!(n_tokens_for_px(1568.0, 28.0), 56.0);
        assert_eq!(n_tokens_for_px(0.0, 28.0), 0.0);
    }

    #[test]
    fn small_images_pass_through_untouched() {
        // The early return at `imageResize.ts:67-73`.
        assert_eq!(
            target_image_size(800.0, 600.0, API_RESIZE_PARAMS),
            (800.0, 600.0)
        );
        assert_eq!(tokens(800.0, 600.0), 29.0 * 22.0);
        assert!(tokens(800.0, 600.0) <= 1568.0);
    }

    #[test]
    fn the_documented_1568x1014_case_is_shrunk_not_left_alone() {
        // The comment at `imageResize.ts:52-57` states the numbers exactly:
        // 56 x 37 = 2072 tokens, over budget. The server would resize it to
        // 1372x887; this function must produce something within budget so the
        // server's early return fires.
        assert_eq!(tokens(1568.0, 1014.0), 56.0 * 37.0);
        assert!(tokens(1568.0, 1014.0) > 1568.0);
        let (w, h) = target_image_size(1568.0, 1014.0, API_RESIZE_PARAMS);
        assert!(w <= 1568.0 && h <= 1014.0, "must shrink, got {w}x{h}");
        assert!(
            tokens(w, h) <= 1568.0,
            "result must fit the token budget: {w}x{h} = {} tokens",
            tokens(w, h)
        );
        // Aspect ratio preserved to within the rounding of the search.
        let before = 1568.0 / 1014.0;
        let after = w / h;
        assert!(
            (before - after).abs() / before < 0.01,
            "ar drift {before} -> {after}"
        );
    }

    #[test]
    fn portrait_input_is_transposed_and_the_result_back() {
        // `imageResize.ts:76-79`.
        let (w, h) = target_image_size(1080.0, 2400.0, API_RESIZE_PARAMS);
        assert!(h > w, "stays portrait: {w}x{h}");
        assert!(w <= 1568.0 && h <= 1568.0);
        assert!(tokens(w, h) <= 1568.0);
    }

    #[test]
    fn long_edge_cap_alone_is_respected() {
        let (w, h) = target_image_size(6000.0, 1000.0, API_RESIZE_PARAMS);
        assert!(w <= 1568.0, "long edge {w}");
        assert!(h >= 1.0);
        assert!(tokens(w, h) <= 1568.0);
    }

    #[test]
    fn compute_target_dims_applies_the_scale_factor_first() {
        // executor.ts:65-67 — round(logical * scale) then search.
        let (w, h) = compute_target_dims(1440.0, 900.0, 2.0);
        // 2880x1800 physical is far over both caps.
        assert!(w <= 1568.0 && h <= 1568.0);
        assert!(tokens(w, h) <= 1568.0);
        assert!((w / h - 1.6).abs() < 0.02, "ar kept: {w}x{h}");
    }

    #[test]
    fn scale_factor_one_on_a_small_display_is_a_no_op() {
        assert_eq!(compute_target_dims(1280.0, 720.0, 1.0), (1280.0, 720.0));
    }

    #[test]
    fn rounding_of_physical_edges_matches_math_round() {
        // JS Math.round is half-up (not Rust's half-away-from-zero on negatives,
        // and identical here since inputs are non-negative).
        assert_eq!(compute_target_dims(100.4, 100.4, 1.0), (100.0, 100.0));
        assert_eq!(compute_target_dims(100.5, 100.5, 1.0), (101.0, 101.0));
    }

    #[test]
    fn a_degenerate_zero_edge_does_not_hang() {
        // The recursion terminates via the `max(1)` on the searched height, and
        // the binary search is bounded by the +1 == upper exit.
        let (w, h) = target_image_size(0.0, 0.0, API_RESIZE_PARAMS);
        assert!(w >= 0.0 && h >= 0.0, "{w}x{h}");
    }

    #[test]
    fn every_result_is_within_both_budgets() {
        // Sweep the shapes the tool surface can actually produce.
        for (lw, lh, scale) in [
            (1440.0, 900.0, 2.0),
            (1920.0, 1080.0, 1.0),
            (1920.0, 1200.0, 2.0),
            (2560.0, 1440.0, 1.0),
            (3456.0, 2234.0, 1.0),
            (1080.0, 1920.0, 3.0),
            (3840.0, 2160.0, 2.0),
        ] {
            let (w, h) = compute_target_dims(lw, lh, scale);
            assert!(
                w <= 1568.0 && h <= 1568.0,
                "{lw}x{lh}@{scale} -> {w}x{h} breaks the px cap"
            );
            assert!(
                tokens(w, h) <= 1568.0,
                "{lw}x{lh}@{scale} -> {w}x{h} = {} tokens breaks the budget",
                tokens(w, h)
            );
        }
    }
}
