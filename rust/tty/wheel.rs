//! Wheel-scroll acceleration: the port of legacy's `computeWheelStep` /
//! `initWheelAccel` / `readScrollSpeedBase` from
//! `src/components/ScrollKeybindingHandler.tsx:47-326`.
//!
//! Legacy is NOT "1 row per wheel event". A wheel tick is the unit of
//! intent; the handler converts it to rows with a stateful accelerator:
//!
//! * Native terminals (`xtermJs = false`): a 40 ms hard window ramps the
//!   multiplier up to 6 (trackpad flicks rail to the cap; slow swipes reset
//!   to the base every event), and a physical-mouse encoder bounce
//!   (flip-then-flip-back within 200 ms) confirms `wheelMode`, which uses the
//!   xterm.js decay curve with STEP 15 / cap 15 so a fast mouse spin covers
//!   ground. `pendingFlip` defers a direction flip by one event so the next
//!   event can tell a bounce from a real reversal; it returns 0 for the
//!   deferred event.
//! * xterm.js (VS Code / Cursor integrated terminals, `xtermJs = true`):
//!   the exponential-decay curve (half-life 150 ms, STEP 5, caps 3/6 by gap)
//!   with the fractional carry (`frac`) that keeps a 1.5 multiplier averaging
//!   1,2,1,2 rows instead of always flooring to 1.
//!
//! `rust/tty.rs` feeds a fixed 1 row per wheel event through
//! `InputEvent::ScrollUp`/`ScrollDown` today — see the module header of the
//! call site — so this module is the landing spot for the real conversion.
//! Timestamps are `f64` milliseconds on the caller's clock (legacy passes
//! `performance.now()`), which keeps the pure function testable without a
//! wall clock: fixtures pass literal offsets and assert literal rows.

/// Hard-window native ramp: events closer than this ramp the multiplier,
/// anything slower resets to the base. (`WHEEL_ACCEL_WINDOW_MS`)
pub const WHEEL_ACCEL_WINDOW_MS: f64 = 40.0;
/// Native ramp step per in-window event. (`WHEEL_ACCEL_STEP`)
pub const WHEEL_ACCEL_STEP: f64 = 0.3;
/// Native multiplier cap. (`WHEEL_ACCEL_MAX`)
pub const WHEEL_ACCEL_MAX: f64 = 6.0;

/// A bounce flip-back must arrive within this to confirm wheel mode.
/// (`WHEEL_BOUNCE_GAP_MAX_MS`)
pub const WHEEL_BOUNCE_GAP_MAX_MS: f64 = 200.0;
/// Wheel-mode decay STEP (xterm.js STEP x3 for the lower event rate).
/// (`WHEEL_MODE_STEP`)
pub const WHEEL_MODE_STEP: f64 = 15.0;
/// Wheel-mode multiplier cap. (`WHEEL_MODE_CAP`)
pub const WHEEL_MODE_CAP: f64 = 15.0;
/// Max multiplier growth per wheel-mode event. (`WHEEL_MODE_RAMP`)
pub const WHEEL_MODE_RAMP: f64 = 3.0;
/// Idle gap past which wheel mode disengages (possible device switch).
/// (`WHEEL_MODE_IDLE_DISENGAGE_MS`)
pub const WHEEL_MODE_IDLE_DISENGAGE_MS: f64 = 1500.0;

/// xterm.js decay half-life. (`WHEEL_DECAY_HALFLIFE_MS`)
pub const WHEEL_DECAY_HALFLIFE_MS: f64 = 150.0;
/// xterm.js decay STEP. (`WHEEL_DECAY_STEP`)
pub const WHEEL_DECAY_STEP: f64 = 5.0;
/// Same-batch events below this gap are proportional reporting: 1 row.
/// (`WHEEL_BURST_MS`)
pub const WHEEL_BURST_MS: f64 = 5.0;
/// Gap at or above which the decay cap is the slow (precision) cap.
/// (`WHEEL_DECAY_GAP_MS`)
pub const WHEEL_DECAY_GAP_MS: f64 = 80.0;
/// Decay cap for slow events. (`WHEEL_DECAY_CAP_SLOW`)
pub const WHEEL_DECAY_CAP_SLOW: f64 = 3.0;
/// Decay cap for fast events. (`WHEEL_DECAY_CAP_FAST`)
pub const WHEEL_DECAY_CAP_FAST: f64 = 6.0;
/// Idle gap past which the decay curve restarts at the kick value.
/// (`WHEEL_DECAY_IDLE_MS`)
pub const WHEEL_DECAY_IDLE_MS: f64 = 500.0;

/// Trackpad-flick signature: this many consecutive sub-`WHEEL_BURST_MS`
/// events disengage wheel mode (mouse produces <= 3, trackpad 100+).
const TRACKPAD_BURST_COUNT: u32 = 5;

/// `WheelAccelState` (`ScrollKeybindingHandler.tsx:142-170`). All times are
/// milliseconds on the caller's clock; `time` starts at 0, so the first
/// event's gap is its own timestamp, exactly like legacy's `time: 0`.
#[derive(Clone, Debug)]
pub struct WheelAccelState {
    pub time: f64,
    pub mult: f64,
    /// 0 = unset, 1 = down, -1 = up.
    pub dir: i32,
    pub xterm_js: bool,
    pub frac: f64,
    pub base: f64,
    pub pending_flip: bool,
    pub wheel_mode: bool,
    pub burst_count: u32,
}

/// `initWheelAccel(xtermJs, base)` (`ScrollKeybindingHandler.tsx:314-326`).
pub fn init_wheel_accel(xterm_js: bool, base: f64) -> WheelAccelState {
    WheelAccelState {
        time: 0.0,
        mult: base,
        dir: 0,
        xterm_js,
        frac: 0.0,
        base,
        pending_flip: false,
        wheel_mode: false,
        burst_count: 0,
    }
}

/// `readScrollSpeedBase` (`ScrollKeybindingHandler.tsx:305-310`): read
/// `CLAUDE_CODE_SCROLL_SPEED`, default 1, NaN/<=0 -> 1, clamp to 20. Legacy
/// reads `process.env` at call time; this port takes the raw string so the
/// parse is pure and testable, and the host passes the env value in.
pub fn read_scroll_speed_base(raw: Option<&str>) -> f64 {
    let Some(raw) = raw else { return 1.0 };
    let Ok(n) = raw.trim().parse::<f64>() else {
        return 1.0;
    };
    if !n.is_finite() || n <= 0.0 {
        1.0
    } else {
        n.min(20.0)
    }
}

/// `computeWheelStep(state, dir, now)` (`ScrollKeybindingHandler.tsx:176-297`):
/// rows to scroll for one wheel event, mutating the accelerator. `dir` is
/// 1 (down/wheel-down) or -1 (up/wheel-up); `now` is milliseconds on the
/// caller's clock. Returns 0 when a native direction flip is deferred for
/// bounce detection.
pub fn compute_wheel_step(state: &mut WheelAccelState, dir: i32, now: f64) -> usize {
    if !state.xterm_js {
        // Device-switch guard 1: idle disengage, before the pending-flip
        // resolve, so a pending bounce cannot bypass it.
        if state.wheel_mode && now - state.time > WHEEL_MODE_IDLE_DISENGAGE_MS {
            state.wheel_mode = false;
            state.burst_count = 0;
            state.mult = state.base;
        }

        // Resolve a deferred flip against the pre-flip dir/time.
        if state.pending_flip {
            state.pending_flip = false;
            if dir != state.dir || now - state.time > WHEEL_BOUNCE_GAP_MAX_MS {
                // Real reversal (or a too-late flip-back): commit, the
                // deferred event's 1 row is lost (acceptable latency).
                state.dir = dir;
                state.time = now;
                state.mult = state.base;
                return state.mult.floor() as usize;
            }
            // Bounce confirmed: flipped back within the window.
            state.wheel_mode = true;
        }
        let gap = now - state.time;
        if dir != state.dir && state.dir != 0 {
            // Flip: defer; the next event decides bounce vs. real reversal.
            state.pending_flip = true;
            state.time = now;
            return 0;
        }
        state.dir = dir;
        state.time = now;

        // Mouse (wheel mode, sticky until a device-switch signal).
        if state.wheel_mode {
            if gap < WHEEL_BURST_MS {
                if state.burst_count + 1 >= TRACKPAD_BURST_COUNT {
                    // Trackpad-flick signature: disengage.
                    state.wheel_mode = false;
                    state.burst_count = 0;
                    state.mult = state.base;
                } else {
                    state.burst_count += 1;
                    return 1;
                }
            } else {
                state.burst_count = 0;
            }
        }
        if state.wheel_mode {
            let m = 0.5_f64.powf(gap / WHEEL_DECAY_HALFLIFE_MS);
            let cap = WHEEL_MODE_CAP.max(state.base * 2.0);
            let next = 1.0 + (state.mult - 1.0) * m + WHEEL_MODE_STEP * m;
            state.mult = cap.min(next).min(state.mult + WHEEL_MODE_RAMP);
            return state.mult.floor() as usize;
        }

        // Trackpad / hi-res (native, non-wheel-mode): 40 ms hard window.
        if gap > WHEEL_ACCEL_WINDOW_MS {
            state.mult = state.base;
        } else {
            let cap = WHEEL_ACCEL_MAX.max(state.base * 2.0);
            state.mult = (state.mult + WHEEL_ACCEL_STEP).min(cap);
        }
        return state.mult.floor() as usize;
    }

    // xterm.js (VS Code / browser wheel events): exponential decay.
    let gap = now - state.time;
    let same_dir = dir == state.dir;
    state.time = now;
    state.dir = dir;
    if same_dir && gap < WHEEL_BURST_MS {
        return 1;
    }
    if !same_dir || gap > WHEEL_DECAY_IDLE_MS {
        // Reversal or long idle: restart at the kick value so the first
        // click after a pause moves a visible amount.
        state.mult = 2.0;
        state.frac = 0.0;
    } else {
        let m = 0.5_f64.powf(gap / WHEEL_DECAY_HALFLIFE_MS);
        let cap = if gap >= WHEEL_DECAY_GAP_MS {
            WHEEL_DECAY_CAP_SLOW
        } else {
            WHEEL_DECAY_CAP_FAST
        };
        state.mult = (1.0 + (state.mult - 1.0) * m + WHEEL_DECAY_STEP * m).min(cap);
    }
    let total = state.mult + state.frac;
    let rows = total.floor();
    state.frac = total - rows;
    rows as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_matches_legacy_defaults() {
        let s = init_wheel_accel(false, 1.0);
        assert_eq!(s.time, 0.0);
        assert_eq!(s.mult, 1.0);
        assert_eq!(s.dir, 0);
        assert!(!s.xterm_js);
        assert_eq!(s.frac, 0.0);
        assert_eq!(s.base, 1.0);
        assert!(!s.pending_flip);
        assert!(!s.wheel_mode);
        assert_eq!(s.burst_count, 0);
        let s = init_wheel_accel(true, 3.0);
        assert!(s.xterm_js);
        assert_eq!(s.mult, 3.0);
        assert_eq!(s.base, 3.0);
    }

    #[test]
    fn read_scroll_speed_base_clamps_and_defaults() {
        assert_eq!(read_scroll_speed_base(None), 1.0);
        assert_eq!(read_scroll_speed_base(Some("")), 1.0);
        assert_eq!(read_scroll_speed_base(Some("abc")), 1.0);
        assert_eq!(read_scroll_speed_base(Some("0")), 1.0);
        assert_eq!(read_scroll_speed_base(Some("-2")), 1.0);
        assert_eq!(read_scroll_speed_base(Some("3")), 3.0);
        assert_eq!(read_scroll_speed_base(Some("2.5")), 2.5);
        assert_eq!(read_scroll_speed_base(Some("100")), 20.0);
        assert_eq!(read_scroll_speed_base(Some("20")), 20.0);
    }

    #[test]
    fn native_slow_events_reset_to_base() {
        // Gaps far above the 40 ms window: every event is 1 row at base 1.
        let mut s = init_wheel_accel(false, 1.0);
        assert_eq!(compute_wheel_step(&mut s, 1, 1000.0), 1);
        assert_eq!(compute_wheel_step(&mut s, 1, 2000.0), 1);
        assert_eq!(compute_wheel_step(&mut s, 1, 3000.0), 1);
    }

    #[test]
    fn native_fast_events_ramp_by_step() {
        // 20 ms gaps are inside the window: the first event's gap is 1020
        // ms (time starts at 0), so it resets to the base (1.0); the rest
        // ramp 0.3 per event: 1.3,1.6,1.9,2.2,2.5,2.8,3.1,3.4 (floor 1,1,1,2,
        // 2,2,3,3 after the first reset event).
        let mut s = init_wheel_accel(false, 1.0);
        let mut t = 1000.0;
        let mut rows = Vec::new();
        for _ in 0..8 {
            t += 20.0;
            rows.push(compute_wheel_step(&mut s, 1, t));
        }
        assert_eq!(rows, vec![1, 1, 1, 1, 2, 2, 2, 3]);
        assert!(s.mult > 3.0 && s.mult < 3.5, "mult={}", s.mult);
    }

    #[test]
    fn native_ramp_caps_at_six() {
        let mut s = init_wheel_accel(false, 1.0);
        let mut t = 0.0;
        let mut last = 0usize;
        for _ in 0..60 {
            t += 10.0;
            last = compute_wheel_step(&mut s, 1, t);
        }
        assert_eq!(last, 6);
        assert_eq!(s.mult, 6.0);
    }

    #[test]
    fn native_base_scales_the_ramp() {
        // base=3 (CLAUDE_CODE_SCROLL_SPEED=3): slow events already scroll 3.
        let mut s = init_wheel_accel(false, 3.0);
        assert_eq!(compute_wheel_step(&mut s, 1, 1000.0), 3);
        assert_eq!(compute_wheel_step(&mut s, 1, 2000.0), 3);
        // Fast events ramp from the base, capped at max(6, 2*base) = 6.
        let mut t = 2000.0;
        for _ in 0..30 {
            t += 10.0;
            compute_wheel_step(&mut s, 1, t);
        }
        assert_eq!(s.mult, 6.0);
    }

    #[test]
    fn native_direction_flip_is_deferred_one_event() {
        let mut s = init_wheel_accel(false, 1.0);
        assert_eq!(compute_wheel_step(&mut s, 1, 1000.0), 1);
        // The flip event itself is swallowed (returns 0, pendingFlip set);
        // the NEXT event resolves it as a real reversal.
        assert_eq!(compute_wheel_step(&mut s, -1, 1200.0), 0);
        assert!(s.pending_flip);
        assert_eq!(compute_wheel_step(&mut s, -1, 1400.0), 1);
        assert!(!s.pending_flip);
        assert_eq!(s.dir, -1);
    }

    #[test]
    fn native_encoder_bounce_confirms_wheel_mode() {
        let mut s = init_wheel_accel(false, 1.0);
        assert_eq!(compute_wheel_step(&mut s, 1, 1000.0), 1);
        // Flip down->up, then flip back within 200 ms: a bounce, not a
        // reversal. Wheel mode engages and the confirm event uses it.
        assert_eq!(compute_wheel_step(&mut s, -1, 1100.0), 0);
        assert!(s.pending_flip);
        let rows = compute_wheel_step(&mut s, 1, 1200.0);
        assert!(s.wheel_mode, "bounce must confirm wheel mode");
        // gap = 100 ms (bounce to flip-back), m = 0.5^(100/150) ~= 0.63,
        // next = 1 + 0*0.63 + 15*0.63 ~= 10.45, ramp-capped: 1 + 3 = 4.
        assert_eq!(rows, 4);
        assert_eq!(s.mult, 4.0);
    }

    #[test]
    fn native_late_flip_back_is_a_real_reversal_not_a_bounce() {
        let mut s = init_wheel_accel(false, 1.0);
        assert_eq!(compute_wheel_step(&mut s, 1, 1000.0), 1);
        assert_eq!(compute_wheel_step(&mut s, -1, 1100.0), 0);
        // Flip-back 500 ms later: outside the 200 ms bounce window, so it
        // commits as a real reversal at the base, no wheel mode.
        assert_eq!(compute_wheel_step(&mut s, 1, 1600.0), 1);
        assert!(!s.wheel_mode);
        assert_eq!(s.dir, 1);
    }

    #[test]
    fn native_wheel_mode_idle_disengages() {
        let mut s = init_wheel_accel(false, 1.0);
        // Confirm wheel mode via a bounce.
        assert_eq!(compute_wheel_step(&mut s, 1, 1000.0), 1);
        assert_eq!(compute_wheel_step(&mut s, -1, 1100.0), 0);
        let _ = compute_wheel_step(&mut s, 1, 1200.0);
        assert!(s.wheel_mode);
        // A 2000 ms gap (> 1500 ms idle disengage) drops wheel mode and the
        // event resets to the base.
        assert_eq!(compute_wheel_step(&mut s, 1, 3200.0), 1);
        assert!(!s.wheel_mode);
        assert_eq!(s.mult, 1.0);
    }

    #[test]
    fn native_trackpad_burst_disengages_wheel_mode() {
        let mut s = init_wheel_accel(false, 1.0);
        assert_eq!(compute_wheel_step(&mut s, 1, 1000.0), 1);
        assert_eq!(compute_wheel_step(&mut s, -1, 1100.0), 0);
        let _ = compute_wheel_step(&mut s, 1, 1200.0);
        assert!(s.wheel_mode);
        // 5 consecutive sub-5ms events: the 5th (burstCount reaching 5)
        // disengages wheel mode and falls through to the native ramp.
        let mut t = 1200.0;
        for i in 0..4 {
            t += 2.0;
            let rows = compute_wheel_step(&mut s, 1, t);
            assert_eq!(rows, 1, "same-batch event {i} must be 1 row");
            assert!(s.wheel_mode);
        }
        t += 2.0;
        let rows = compute_wheel_step(&mut s, 1, t);
        assert!(!s.wheel_mode, "5th burst event disengages");
        // Falls through to the native ramp: gap 2 ms <= window, mult base 1
        // + 0.3 = 1.3 -> 1 row.
        assert_eq!(rows, 1);
        assert_eq!(s.burst_count, 0);
    }

    #[test]
    fn xterm_first_event_after_idle_is_the_kick_value() {
        let mut s = init_wheel_accel(true, 1.0);
        // Fresh state (dir=0) is a direction change: kick to mult=2.
        assert_eq!(compute_wheel_step(&mut s, 1, 1000.0), 2);
        assert_eq!(s.mult, 2.0);
    }

    #[test]
    fn xterm_sustained_scroll_decays_upward() {
        let mut s = init_wheel_accel(true, 1.0);
        let mut t = 1000.0;
        assert_eq!(compute_wheel_step(&mut s, 1, t), 2);
        // 40 ms gaps, same dir: m = 0.5^(40/150) ~= 0.83,
        // mult = 1 + (mult-1)*0.83 + 5*0.83, capped at 6 (gap < 80).
        let mut rows = Vec::new();
        for _ in 0..4 {
            t += 40.0;
            rows.push(compute_wheel_step(&mut s, 1, t));
        }
        assert!(rows.iter().all(|&r| r >= 3), "rows={rows:?}");
        assert!(rows.windows(2).all(|w| w[1] >= w[0]), "monotone: {rows:?}");
    }

    #[test]
    fn xterm_same_batch_burst_is_one_row() {
        let mut s = init_wheel_accel(true, 1.0);
        assert_eq!(compute_wheel_step(&mut s, 1, 1000.0), 2);
        // Same direction, 2 ms gap: 1 row, mult untouched.
        assert_eq!(compute_wheel_step(&mut s, 1, 1002.0), 1);
        assert_eq!(s.mult, 2.0);
    }

    #[test]
    fn xterm_reversal_restarts_at_kick_and_clears_frac() {
        let mut s = init_wheel_accel(true, 1.0);
        assert_eq!(compute_wheel_step(&mut s, 1, 1000.0), 2);
        // Grow frac with a mid-decay event, then reverse.
        s.frac = 0.7;
        assert_eq!(compute_wheel_step(&mut s, -1, 1100.0), 2);
        assert_eq!(s.mult, 2.0);
        assert_eq!(s.frac, 0.0);
        assert_eq!(s.dir, -1);
    }

    #[test]
    fn xterm_slow_gap_caps_at_three_fast_at_six() {
        // Slow (100 ms >= 80 ms gap cap): cap 3.
        let mut slow = init_wheel_accel(true, 1.0);
        let mut t = 1000.0;
        assert_eq!(compute_wheel_step(&mut slow, 1, t), 2);
        for _ in 0..30 {
            t += 100.0;
            compute_wheel_step(&mut slow, 1, t);
        }
        assert!(slow.mult <= 3.0 + 1e-9, "slow mult={}", slow.mult);
        // Fast (30 ms < 80 ms): cap 6, exceeded.
        let mut fast = init_wheel_accel(true, 1.0);
        let mut t = 1000.0;
        assert_eq!(compute_wheel_step(&mut fast, 1, t), 2);
        for _ in 0..30 {
            t += 30.0;
            compute_wheel_step(&mut fast, 1, t);
        }
        assert!(fast.mult > 3.0, "fast mult={}", fast.mult);
        assert!(fast.mult <= 6.0 + 1e-9, "fast mult={}", fast.mult);
    }

    #[test]
    fn xterm_frac_carries_the_remainder() {
        // The xterm path always recomputes mult from the decay curve, so a
        // mid-curve mult cannot be pinned by hand; instead drive it with
        // gaps that hold mult near 1.5: gap 500 ms is the idle boundary, so
        // use a gap just under it with the dir held, and assert the OUTPUT
        // pattern over a long run averages ~mult rows/event rather than
        // flooring to 1. The direct frac invariant: after any xterm event,
        // frac is in [0,1) and rows == floor(mult_before_clamp + frac_before)
        // when the decay branch runs. Drive the sustained-scroll case and
        // check the carry stays bounded and rows are >= 2 once ramped.
        let mut s = init_wheel_accel(true, 1.0);
        s.dir = 1;
        s.time = 1000.0;
        s.mult = 1.5;
        let mut t = 1000.0;
        let mut total = 0usize;
        for _ in 0..60 {
            t += 40.0;
            total += compute_wheel_step(&mut s, 1, t);
            assert!(s.frac >= 0.0 && s.frac < 1.0, "frac={}", s.frac);
        }
        // Sustained 40 ms xterm scroll ramps toward cap 6; 60 events must
        // cover far more than 60 rows (fixed-1 would give exactly 60).
        assert!(total > 180, "total={total}");
    }

    #[test]
    fn xterm_idle_gap_restarts_at_kick() {
        let mut s = init_wheel_accel(true, 1.0);
        assert_eq!(compute_wheel_step(&mut s, 1, 1000.0), 2);
        // 600 ms gap (> 500 ms idle): same direction but restarts at 2.
        assert_eq!(compute_wheel_step(&mut s, 1, 1600.0), 2);
        assert_eq!(s.mult, 2.0);
    }
}
