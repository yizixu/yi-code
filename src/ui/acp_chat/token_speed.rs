use std::time::{Duration, Instant};

/// Exponential kernel time constant (seconds) for instantaneous `tokens/s`.
///
/// With weight `w(dt) = (1 / tau) * exp(-dt / tau)`, a steady stream of `R`
/// tokens/sec converges smoothly to `R`, stays immune to single-chunk spikes,
/// and decays continuously to `0` during pauses or tool execution.
const RATE_TAU_SECS: f64 = 0.95;

/// Rates below this threshold snap to `0.0` so silent pauses settle cleanly.
const RATE_ZERO_FLOOR: f64 = 0.25;

/// Maximum gap between chunks counted as active streaming time. Longer pauses
/// (e.g. waiting for tool execution or approvals) start a new burst so they do
/// not artificially drag down the turn's average generation `tok/s`.
const ACTIVE_STREAM_GAP_SECS: f64 = 2.0;

/// Fractional token estimate for a streaming text delta.
///
/// Matches the rough heuristic used in session details (~1 token per 4 ASCII
/// chars, ~0.7 token per CJK / non-ASCII char) without integer `div_ceil`
/// rounding, so fine-grained streaming chunks do not over-count.
pub(super) fn estimate_chunk_tokens(text: &str) -> f64 {
    let mut ascii = 0u64;
    let mut non_ascii = 0u64;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii += 1;
        } else {
            non_ascii += 1;
        }
    }
    ascii as f64 * 0.25 + non_ascii as f64 * 0.70
}

/// Formats a live `tokens/s` estimate for compact status badges.
/// Returns `None` when the rate is effectively idle (`< 1 tok/s`).
pub(super) fn format_tokens_per_sec(rate: f32) -> Option<String> {
    if !rate.is_finite() || rate < 1.0 {
        return None;
    }
    if rate < 10.0 {
        Some(format!("~{rate:.1} tok/s"))
    } else {
        Some(format!("~{rate:.0} tok/s"))
    }
}

/// Formats a completed turn's average `tokens/s` for the message footer.
pub(super) fn format_avg_tokens_per_sec(rate: f32) -> Option<String> {
    let compact = format_tokens_per_sec(rate)?;
    Some(crate::ui::tf!("avg {compact}", "平均 {compact}"))
}

/// Tracks real-time estimated output `tokens/s` for an active chat turn.
#[derive(Clone, Debug, Default)]
pub(super) struct TokenSpeedTracker {
    rate: f64,
    last_at: Option<Instant>,
    turn_tokens: f64,
    active_secs: f64,
    active_intervals: u64,
    bursts: u64,
}

impl TokenSpeedTracker {
    pub(super) fn reset(&mut self) {
        self.rate = 0.0;
        self.last_at = None;
        self.turn_tokens = 0.0;
        self.active_secs = 0.0;
        self.active_intervals = 0;
        self.bursts = 0;
    }

    pub(super) fn record_text(&mut self, text: &str, now: Instant) {
        let tokens = estimate_chunk_tokens(text);
        if tokens > 0.0 {
            self.record_tokens(tokens, now);
        }
    }

    pub(super) fn record_tokens(&mut self, tokens: f64, now: Instant) {
        if !tokens.is_finite() || tokens <= 0.0 {
            return;
        }
        match self.last_at {
            None => self.bursts = 1,
            Some(last) => {
                let dt = now.saturating_duration_since(last).as_secs_f64();
                if dt <= ACTIVE_STREAM_GAP_SECS {
                    self.active_secs += dt;
                    self.active_intervals += 1;
                } else {
                    self.bursts += 1;
                }
            }
        }
        let decayed = self.decayed_rate(now);
        self.rate = decayed + tokens / RATE_TAU_SECS;
        self.last_at = Some(now);
        self.turn_tokens += tokens;
    }

    pub(super) fn tokens_per_sec(&self, now: Instant) -> f32 {
        let rate = self.decayed_rate(now);
        if rate < RATE_ZERO_FLOOR {
            0.0
        } else {
            rate as f32
        }
    }

    /// Computes the turn's average generation `tokens/s`, excluding long tool
    /// or approval pauses while falling back to `turn_elapsed` for single-chunk
    /// replies.
    pub(super) fn average_tokens_per_sec(&self, turn_elapsed: Duration) -> Option<f32> {
        if self.turn_tokens < 1.0 {
            return None;
        }
        let elapsed_secs = turn_elapsed.as_secs_f64();
        let effective_secs = if self.active_intervals > 0 && self.active_secs > 0.0 {
            let avg_interval = (self.active_secs / self.active_intervals as f64).min(0.5);
            let est = self.active_secs + self.bursts as f64 * avg_interval;
            if elapsed_secs > 0.0 {
                est.min(elapsed_secs)
            } else {
                est
            }
        } else {
            elapsed_secs
        };
        let rate = (self.turn_tokens / effective_secs.max(0.25)) as f32;
        (rate.is_finite() && rate >= 1.0).then_some(rate)
    }

    fn decayed_rate(&self, now: Instant) -> f64 {
        let Some(last) = self.last_at else {
            return 0.0;
        };
        let dt = now.saturating_duration_since(last).as_secs_f64();
        let decayed = self.rate * (-dt / RATE_TAU_SECS).exp();
        if decayed < 1e-6 { 0.0 } else { decayed }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn estimate_chunk_tokens_scales_ascii_and_cjk_without_small_chunk_inflation() {
        assert_eq!(estimate_chunk_tokens(""), 0.0);
        assert!((estimate_chunk_tokens(" ") - 0.25).abs() < 1e-9);
        assert!((estimate_chunk_tokens("hello world!") - 3.0).abs() < 1e-9);
        assert!((estimate_chunk_tokens("你好世界") - 2.8).abs() < 1e-9);
        // Streaming 1 char at a time must sum to the exact same total as 1 big chunk.
        let sample = "fn fast_stream() { /* 中文注释 */ }";
        let whole = estimate_chunk_tokens(sample);
        let piecemeal: f64 = sample
            .chars()
            .map(|ch| {
                let mut buf = [0u8; 4];
                estimate_chunk_tokens(ch.encode_utf8(&mut buf))
            })
            .sum();
        assert!((whole - piecemeal).abs() < 1e-9);
    }

    #[test]
    fn steady_stream_converges_to_true_rate_and_decays_on_pause() {
        let start = Instant::now();
        let mut tracker = TokenSpeedTracker::default();
        // Feed 80 tokens/sec (2 tokens every 25ms) for 5 seconds.
        for step in 0..200 {
            let t = start + Duration::from_millis(step * 25);
            tracker.record_tokens(2.0, t);
        }
        let steady = tracker.tokens_per_sec(start + Duration::from_millis(200 * 25));
        assert!(
            (steady - 80.0).abs() < 3.0,
            "steady 80 tok/s stream should converge near 80, got {steady}"
        );

        // Pausing for 1 second should smoothly decay without collapsing immediately.
        let after_1s = tracker.tokens_per_sec(start + Duration::from_millis(200 * 25 + 1000));
        assert!(
            after_1s > 15.0 && after_1s < steady * 0.5,
            "expected smooth decay after 1s pause, got {after_1s}"
        );

        // Long pause settles cleanly to 0.
        let after_8s = tracker.tokens_per_sec(start + Duration::from_millis(200 * 25 + 8000));
        assert_eq!(after_8s, 0.0);
    }

    #[test]
    fn first_chunk_does_not_spike_unrealistically() {
        let now = Instant::now();
        let mut tracker = TokenSpeedTracker::default();
        tracker.record_tokens(10.0, now);
        let rate = tracker.tokens_per_sec(now);
        assert!(
            rate > 5.0 && rate < 15.0,
            "first 10-token chunk should warm up smoothly, got {rate}"
        );
    }

    #[test]
    fn format_tokens_per_sec_hides_idle_and_formats_tiers() {
        assert_eq!(format_tokens_per_sec(0.0), None);
        assert_eq!(format_tokens_per_sec(0.9), None);
        assert_eq!(format_tokens_per_sec(f32::NAN), None);
        assert_eq!(format_tokens_per_sec(4.25).as_deref(), Some("~4.2 tok/s"));
        assert_eq!(format_tokens_per_sec(68.4).as_deref(), Some("~68 tok/s"));
        assert!(format_avg_tokens_per_sec(0.0).is_none());
        let avg = format_avg_tokens_per_sec(42.0).unwrap();
        assert!(avg.ends_with("~42 tok/s"), "unexpected avg label: {avg}");
    }

    #[test]
    fn average_tokens_per_sec_ignores_tool_pauses_and_handles_single_chunk() {
        let start = Instant::now();
        let mut tracker = TokenSpeedTracker::default();
        assert_eq!(tracker.average_tokens_per_sec(Duration::from_secs(5)), None);

        // Burst 1: 40 chunks * 2 tok every 25ms = 80 tok in 1.0s (80 tok/s).
        for step in 0..40 {
            tracker.record_tokens(2.0, start + Duration::from_millis(step * 25));
        }
        // 20-second tool execution pause, then Burst 2: 60 chunks * 2 tok every 25ms = 120 tok in 1.5s.
        let burst2 = start + Duration::from_secs(21);
        for step in 0..60 {
            tracker.record_tokens(2.0, burst2 + Duration::from_millis(step * 25));
        }
        let avg = tracker
            .average_tokens_per_sec(Duration::from_secs(25))
            .expect("average rate");
        assert!(
            (avg - 80.0).abs() < 2.0,
            "expected ~80 tok/s excluding 20s tool pause, got {avg}"
        );

        // Single-chunk reply falls back to turn elapsed time.
        let mut single = TokenSpeedTracker::default();
        single.record_tokens(24.0, start);
        let single_avg = single
            .average_tokens_per_sec(Duration::from_secs(2))
            .expect("single-chunk avg");
        assert!((single_avg - 12.0).abs() < 0.2, "got {single_avg}");
    }
}
