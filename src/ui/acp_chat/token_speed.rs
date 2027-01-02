use std::time::{Duration, Instant};

/// Sliding window on active generation time for visible text output.
const WINDOW_MS: f64 = 5_000.0;
const MIN_SPAN_MS: f64 = 1_500.0;

/// Thinking summaries arrive in paragraph bursts seconds apart and use a
/// wider generation-time lookback window so readings stay steady between bursts.
const THINKING_WINDOW_MS: f64 = 25_000.0;
const THINKING_MIN_SPAN_MS: f64 = 1_500.0;

const MIN_WINDOW_TOKENS: f64 = 4.0;
const MIN_BURST_SPAN_MS: f64 = 100.0;
/// Output released with the first byte (or right after a silence) is backlog,
/// not instantaneous pace.
const BACKLOG_MS: f64 = 300.0;
/// Pauses shorter than this belong to consecutive blocks of one response;
/// longer pauses open a new request with fresh first-byte backlog handling.
const NEW_REQUEST_PAUSE_MS: f64 = 500.0;
/// Ambient floor holds the active throughput glow across normal inter-step
/// tool/TTFT transitions and only settles to standby during long external waits.
const FLOOR_PAUSE_HOLD_MS: f64 = 2_500.0;
/// Upper sanity bound — faster bursts are buffered flushes, not model pace.
const MAX_VALID_TPS: f64 = 10_000.0;
/// Minimum active generation duration before publishing an early average.
const MIN_VALID_DURATION_MS: f64 = 350.0;
/// Minimum request duration whose settled speed directly replaces `tps`.
const MIN_READING_REQUEST_MS: f64 = 2_500.0;

const MIN_LEARN_TOKENS: f64 = 40.0;
const SCALE_MEMORY: f64 = 0.6;
const SCALE_PRIOR_TOKENS: f64 = 300.0;
const MIN_SCALE: f64 = 0.25;
const MAX_SCALE: f64 = 6.0;
const COMPACTION_THRESHOLD: usize = 1_024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DeltaKind {
    Visible,
    Thinking,
}

#[inline]
fn is_ascii_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

/// Streaming-invariant word/symbol/CJK token estimator (matching Cindy's
/// `estimateWordTokens`: 1 token per ASCII word `[A-Za-z0-9_]+`, 1 per
/// punctuation/symbol, 1 per CJK / non-ASCII character, 0 for whitespace).
///
/// Remembers whether the previous chunk ended mid-word so splitting `"streaming"`
/// into `"stream"` + `"ing"` produces the exact same count (`1`) as one chunk.
#[derive(Clone, Copy, Debug, Default)]
struct WordTokenEstimator {
    in_ascii_word: bool,
}

impl WordTokenEstimator {
    fn reset(&mut self) {
        self.in_ascii_word = false;
    }

    fn feed(&mut self, text: &str) -> f64 {
        let mut count = 0u64;
        for ch in text.chars() {
            if is_ascii_word_char(ch) {
                if !self.in_ascii_word {
                    count += 1;
                    self.in_ascii_word = true;
                }
            } else {
                self.in_ascii_word = false;
                if !ch.is_whitespace() {
                    count += 1;
                }
            }
        }
        count as f64
    }
}

/// Standalone token count for complete text blocks (used by legacy turn fallback).
pub(super) fn estimate_chunk_tokens(text: &str) -> f64 {
    let mut est = WordTokenEstimator::default();
    est.feed(text)
}

/// Formats a numeric `tok/s` value using Cindy's precision rules:
/// 1 decimal place below `100` (trimming `.0`), integer at `100+`.
fn format_rate_number(rate: f32) -> Option<String> {
    if !rate.is_finite() || rate < 0.5 {
        return None;
    }
    if rate >= 99.95 {
        Some(format!("{}", rate.round() as u64))
    } else {
        let tenths = (rate * 10.0).round() as u64;
        if tenths.is_multiple_of(10) {
            Some(format!("{}", tenths / 10))
        } else {
            Some(format!("{}.{}", tenths / 10, tenths % 10))
        }
    }
}

/// Formats a live `tokens/s` reading for the active turn status row.
pub(super) fn format_tokens_per_sec(rate: f32) -> Option<String> {
    let num = format_rate_number(rate)?;
    Some(format!("{num} tok/s"))
}

/// Formats a completed turn's generation-only average `tokens/s` for the footer.
pub(super) fn format_avg_tokens_per_sec(rate: f32) -> Option<String> {
    let compact = format_tokens_per_sec(rate)?;
    Some(crate::ui::tf!("avg {compact}", "平均 {compact}"))
}

/// Adaptive ratio of provider-reported real tokens to stream-estimated tokens.
/// Preserved across turns within the same session.
#[derive(Clone, Copy, Debug)]
struct Scale {
    real: f64,
    estimated: f64,
    value: f64,
}

impl Default for Scale {
    fn default() -> Self {
        Self {
            real: SCALE_PRIOR_TOKENS,
            estimated: SCALE_PRIOR_TOKENS,
            value: 1.0,
        }
    }
}

impl Scale {
    fn learn(&mut self, real: f64, estimated: f64) {
        if !real.is_finite() || !estimated.is_finite() || real <= 0.0 || estimated <= 0.0 {
            return;
        }
        self.real = self.real * SCALE_MEMORY + real;
        self.estimated = self.estimated * SCALE_MEMORY + estimated;
        self.value = (self.real / self.estimated).clamp(MIN_SCALE, MAX_SCALE);
    }
}

#[derive(Clone, Copy, Debug)]
struct FlowEvent {
    at_ms: f64,
    tokens: f64,
}

/// Generation-only `tok/s` meter modeled after Cindy's `CalibratedTokenSpeedMeter`.
///
/// - **Excludes idle / non-generation waits**: the clock starts on the first
///   streamed chunk (excluding initial TTFT wait), freezes during tool
///   execution, permission approvals, user questions, and inter-request gaps,
///   and resumes on the next streamed chunk.
/// - **Holds steady between chunks**: sliding-window measurements run on active
///   generation time (`flow_ms`) and hold the last measured `tps` while the
///   model is thinking or generating, instead of decaying to zero between chunks.
/// - **Self-calibrates with provider usage**: when `Event::Usage` reports real
///   output tokens at step end (Codex / Pi), settles exact counts and learns
///   per-session visible/thinking token scales.
#[derive(Clone, Debug, Default)]
pub(super) struct TokenSpeedTracker {
    // Session-persistent calibration state (survives `reset()` across turns):
    visible_scale: Scale,
    thinking_scale: Scale,
    last_request_tps: f64,

    // Per-turn state:
    started: bool,
    stopped: bool,
    paused: bool,
    human_wait: bool,
    step_started_at: Option<Instant>,
    buffered_step_ms: f64,
    last_tick: Option<Instant>,
    paused_at: Option<Instant>,
    clock_ms: f64,
    clock_at_settle_ms: f64,
    settled_ms: f64,
    settled_tokens: f64,
    last_settled_provider_total: Option<u64>,
    live_tokens: f64,
    live_ms: f64,
    flow_ms: f64,
    block_kind: Option<DeltaKind>,
    backlog_until_clock_ms: f64,
    backlog_tokens: f64,
    first_byte_tokens: f64,
    awaiting_first_byte: bool,
    streamed_in_request: bool,
    raw_visible: f64,
    raw_thinking: f64,
    visible_estimator: WordTokenEstimator,
    thinking_estimator: WordTokenEstimator,
    events: Vec<FlowEvent>,
    window_start_index: usize,
    boundary_index: Option<usize>,
    boundary_until_ms: f64,
    last_event_flow_ms: Option<f64>,
    tps: f64,
    latched_display_tps: f32,
    peak: f64,
}

impl TokenSpeedTracker {
    /// Resets per-turn measurement while keeping learned calibration ratios.
    pub(super) fn reset(&mut self) {
        self.started = false;
        self.stopped = false;
        self.paused = false;
        self.human_wait = false;
        self.step_started_at = None;
        self.buffered_step_ms = 0.0;
        self.last_tick = None;
        self.paused_at = None;
        self.clock_ms = 0.0;
        self.clock_at_settle_ms = 0.0;
        self.settled_ms = 0.0;
        self.settled_tokens = 0.0;
        self.last_settled_provider_total = None;
        self.flow_ms = 0.0;
        self.block_kind = None;
        self.backlog_until_clock_ms = 0.0;
        self.events.clear();
        self.window_start_index = 0;
        self.boundary_index = None;
        self.boundary_until_ms = f64::NEG_INFINITY;
        self.last_event_flow_ms = None;
        self.tps = 0.0;
        self.latched_display_tps = 0.0;
        self.peak = 0.0;
        self.clear_live();
    }

    /// Marks the start of a new user turn so single-chunk buffered thoughts
    /// (e.g. server-summarized thinking blocks emitted right before a tool call)
    /// have an accurate model-only wait anchor.
    pub(super) fn begin_turn(&mut self, now: Instant) {
        self.reset();
        self.step_started_at = Some(now);
    }

    /// Marks that all blocking tools / human prompts have finished and we are
    /// now waiting purely on the model's next generation step.
    pub(super) fn mark_step_waiting(&mut self, now: Instant) {
        if !self.stopped && (self.paused || !self.started) {
            self.human_wait = false;
            self.step_started_at = Some(now);
        }
    }

    pub(super) fn record_text(&mut self, text: &str, now: Instant) {
        self.record_chunk(DeltaKind::Visible, text, now);
    }

    pub(super) fn record_chunk(&mut self, kind: DeltaKind, text: &str, now: Instant) {
        if self.stopped || text.is_empty() {
            return;
        }
        let raw = match kind {
            DeltaKind::Visible => self.visible_estimator.feed(text),
            DeltaKind::Thinking => self.thinking_estimator.feed(text),
        };
        if raw > 0.0 {
            self.record_raw(kind, raw, now);
        }
    }

    /// Freezes the generation clock while tools execute. Brief tool hops keep
    /// displaying the last measured `tps` for up to `DISPLAY_PAUSE_HOLD_MS`.
    pub(super) fn pause(&mut self, now: Instant) {
        self.pause_inner(now, false);
    }

    /// Freezes the generation clock immediately for user approval / question waits.
    pub(super) fn pause_for_human(&mut self, now: Instant) {
        self.pause_inner(now, true);
        if self.paused {
            self.human_wait = true;
        }
    }

    fn pause_inner(&mut self, now: Instant, human: bool) {
        if !self.started || self.stopped || self.paused {
            return;
        }
        self.tick(now);
        // If this request arrived as a single buffered burst (e.g. a server-side
        // thinking summary flushed all at once right before a tool call), credit
        // the model-only step wait (`step_started_at..now`, excluding prior tool
        // runs) so speed is available immediately on step 1.
        let req_ms = (self.clock_ms - self.clock_at_settle_ms).max(0.0);
        if req_ms < MIN_VALID_DURATION_MS
            && (self.raw_visible + self.raw_thinking) > 0.0
            && let Some(step_start) = self.step_started_at.take()
        {
            let wait_ms = now.saturating_duration_since(step_start).as_secs_f64() * 1_000.0;
            if wait_ms > req_ms {
                self.buffered_step_ms += wait_ms - req_ms;
            }
        }
        if self.latched_display_tps <= 0.0 {
            let snap = self.fallback_average_tps(now);
            if snap > 0.0 {
                self.latched_display_tps = snap;
            }
        }
        self.paused = true;
        self.human_wait = human;
        self.paused_at = Some(now);
        self.step_started_at = None;
        self.visible_estimator.reset();
        self.thinking_estimator.reset();
    }

    /// Settles a completed model request when the provider reports exact output
    /// token usage (`Codex` `thread/tokenUsage/updated` or `Pi` `message_end`).
    pub(super) fn settle_request(
        &mut self,
        request_output_tokens: u64,
        request_thinking_tokens: Option<u64>,
        provider_cumulative_output: Option<u64>,
        now: Instant,
    ) {
        if self.stopped || request_output_tokens == 0 {
            return;
        }
        // Ignore duplicate cumulative usage snapshots from the same step.
        if let Some(cum) = provider_cumulative_output {
            if self
                .last_settled_provider_total
                .is_some_and(|prev| cum <= prev)
            {
                return;
            }
            self.last_settled_provider_total = Some(cum);
        }

        if self.started {
            self.pause_inner(now, false);
        } else {
            self.started = true;
            self.paused = true;
            self.human_wait = false;
            self.paused_at = Some(now);
            self.last_tick = Some(now);
        }

        let request_tokens = request_output_tokens as f64;
        let request_ms = (self.clock_ms - self.clock_at_settle_ms).max(0.0);
        let reported_thinking = request_thinking_tokens
            .map(|t| (t as f64).min(request_tokens))
            .filter(|&t| t > 0.0);
        let real_thinking = reported_thinking.unwrap_or_else(|| {
            if self.raw_thinking >= MIN_LEARN_TOKENS {
                (request_tokens - self.raw_visible * self.visible_scale.value).max(0.0)
            } else {
                0.0
            }
        });

        if (reported_thinking.is_some() || self.raw_thinking < MIN_LEARN_TOKENS)
            && self.raw_visible >= MIN_LEARN_TOKENS
        {
            self.visible_scale
                .learn((request_tokens - real_thinking).max(0.0), self.raw_visible);
        }
        if real_thinking > 0.0 && self.raw_thinking >= MIN_LEARN_TOKENS {
            self.thinking_scale.learn(real_thinking, self.raw_thinking);
        }

        let unseen_thinking = match reported_thinking {
            Some(t) if self.raw_thinking == 0.0 => t,
            _ => 0.0,
        };
        let head_for_rate = if self.streamed_in_request {
            request_tokens.min(self.backlog_tokens + unseen_thinking)
        } else {
            request_tokens
        };
        let pre_clock_head = if self.streamed_in_request {
            request_tokens.min(self.first_byte_tokens + unseen_thinking)
        } else {
            request_tokens
        };
        let backlog_elapsed_ms =
            self.clock_ms.min(self.backlog_until_clock_ms) - self.clock_at_settle_ms;
        let paced_ms = (request_ms - backlog_elapsed_ms.max(0.0)).max(0.0);
        let paced = (request_tokens - head_for_rate).max(0.0);
        let request_tps = if paced_ms >= 1_000.0 && paced >= MIN_WINDOW_TOKENS {
            let rate = (paced * 1_000.0) / paced_ms;
            (rate <= MAX_VALID_TPS).then_some(rate)
        } else {
            None
        };

        let fallback_tps = if self.last_request_tps > 0.0 {
            self.last_request_tps
        } else {
            self.tps
        };
        let known_tps = request_tps.unwrap_or(fallback_tps);
        let credit_ms = if let Some(rtps) = request_tps {
            (pre_clock_head * 1_000.0) / rtps
        } else if known_tps > 0.0 {
            ((request_tokens * 1_000.0) / known_tps - request_ms).max(0.0)
        } else {
            0.0
        };

        self.settled_tokens += request_tokens;
        self.settled_ms += request_ms + credit_ms;
        self.buffered_step_ms = 0.0;
        self.clock_at_settle_ms = self.clock_ms;
        self.clear_live();

        if let Some(rtps) = request_tps {
            self.last_request_tps = rtps;
            if request_ms >= MIN_READING_REQUEST_MS {
                self.tps = rtps;
                self.latched_display_tps = rtps as f32;
                self.peak = self.peak.max(rtps);
            } else if self.latched_display_tps <= 0.0 {
                self.latched_display_tps = rtps as f32;
            }
        }
    }

    fn fallback_average_tps(&self, now: Instant) -> f32 {
        let since_tick_ms = if !self.paused {
            self.last_tick.map_or(0.0, |last| {
                now.saturating_duration_since(last).as_secs_f64() * 1_000.0
            })
        } else {
            0.0
        };
        let tokens = self.settled_tokens + self.live_tokens + self.backlog_tokens;
        if tokens < 2.0 {
            return 0.0;
        }
        let stream_ms = self.settled_ms + self.live_ms + self.buffered_step_ms + since_tick_ms;
        let elapsed_ms = if stream_ms >= MIN_VALID_DURATION_MS {
            stream_ms
        } else if let Some(step_start) = self.step_started_at {
            let step_wait_ms = now.saturating_duration_since(step_start).as_secs_f64() * 1_000.0;
            (self.settled_ms + step_wait_ms).max(stream_ms)
        } else {
            stream_ms
        };
        if elapsed_ms >= MIN_VALID_DURATION_MS {
            let avg = (tokens * 1_000.0) / elapsed_ms;
            if avg.is_finite() && (0.5..=MAX_VALID_TPS).contains(&avg) {
                return avg as f32;
            }
        }
        0.0
    }

    /// Computes the current generation-only speed reading, falling back to
    /// the per-turn latched display value whenever between bursts or steps.
    fn current_reading(&self, now: Instant) -> f32 {
        if !self.started || self.stopped {
            return 0.0;
        }
        if self.tps > 0.0 {
            return self.tps as f32;
        }
        let avg = self.fallback_average_tps(now);
        if avg > 0.0 {
            avg
        } else {
            self.latched_display_tps
        }
    }

    /// Live `tok/s` for the status bar badge.
    ///
    /// Once a turn establishes a `tok/s` reading, it stays continuously visible
    /// across inter-chunk silences, tool executions, and inter-step TTFT waits
    /// until the turn ends (while the underlying generation clock remains paused
    /// during non-generation waits so idle time never dilutes the number).
    pub(super) fn tokens_per_sec(&self, now: Instant) -> f32 {
        if !self.started || self.stopped {
            return 0.0;
        }
        let reading = self.current_reading(now);
        if reading > 0.0 {
            reading
        } else {
            self.latched_display_tps
        }
    }

    /// Drive signal for the bottom ambient floor glow: holds steady across
    /// active streaming, thinking silences, and normal inter-step tool hops,
    /// settling gently to standby glow only during human approval prompts or
    /// multi-second external command waits.
    pub(super) fn floor_tokens_per_sec(&self, now: Instant) -> f32 {
        if !self.started || self.stopped {
            return 0.0;
        }
        if self.paused {
            if self.human_wait {
                return 0.0;
            }
            let paused_ms = self.paused_at.map_or(f64::INFINITY, |at| {
                now.saturating_duration_since(at).as_secs_f64() * 1_000.0
            });
            if paused_ms >= FLOOR_PAUSE_HOLD_MS {
                return 0.0;
            }
        }
        self.tokens_per_sec(now)
    }

    /// Final generation-only average `tok/s` for the completed turn (excluding
    /// initial TTFT wait, tool execution, and user approval/question waits).
    pub(super) fn average_tokens_per_sec(
        &mut self,
        turn_elapsed: Duration,
        now: Instant,
    ) -> Option<f32> {
        if !self.started {
            return None;
        }
        if !self.stopped {
            self.pause_inner(now, false);
            self.stopped = true;
        }
        let tokens = self.settled_tokens + self.live_tokens + self.backlog_tokens;
        if tokens < 1.0 {
            return None;
        }
        let known_tps = if self.tps > 0.0 {
            self.tps
        } else {
            self.last_request_tps
        };
        // Only tokens that arrived on the very first byte (before the request's
        // clock started advancing) need generation-time credit; subsequent
        // chunks within the 300ms backlog window already advanced `live_ms`.
        let first_byte_credit_ms = if known_tps > 0.0 && self.first_byte_tokens > 0.0 {
            (self.first_byte_tokens * 1_000.0) / known_tps
        } else {
            0.0
        };
        let gen_ms = self.settled_ms + self.live_ms + self.buffered_step_ms + first_byte_credit_ms;
        let turn_ms = turn_elapsed.as_secs_f64() * 1_000.0;
        let effective_ms = if gen_ms >= 250.0 {
            if turn_ms > 0.0 {
                gen_ms.min(turn_ms)
            } else {
                gen_ms
            }
        } else {
            turn_ms
        };
        let rate = ((tokens * 1_000.0) / effective_ms.max(250.0)) as f32;
        (rate.is_finite() && rate >= 0.5 && f64::from(rate) <= MAX_VALID_TPS).then_some(rate)
    }

    fn start_or_resume(&mut self, kind: DeltaKind, now: Instant) {
        self.streamed_in_request = true;
        if !self.started {
            self.started = true;
            self.last_tick = Some(now);
            self.open_request();
        } else if self.paused {
            let pause_ms = self.paused_at.map_or(0.0, |p| {
                now.saturating_duration_since(p).as_secs_f64() * 1_000.0
            });
            self.paused = false;
            self.human_wait = false;
            self.paused_at = None;
            self.last_tick = Some(now);
            if pause_ms >= NEW_REQUEST_PAUSE_MS {
                self.open_request();
            }
        } else {
            self.tick(now);
        }
        if self.block_kind != Some(kind) {
            if self.block_kind.is_some() {
                self.bound(self.flow_ms);
            }
            self.block_kind = Some(kind);
        }
    }

    fn open_request(&mut self) {
        self.backlog_until_clock_ms = self.clock_ms + BACKLOG_MS;
        self.awaiting_first_byte = true;
        self.bound(self.flow_ms);
        self.boundary_until_ms = self.flow_ms + BACKLOG_MS;
        self.last_event_flow_ms = Some(self.flow_ms);
    }

    fn tick(&mut self, now: Instant) {
        if self.started
            && !self.stopped
            && !self.paused
            && let Some(last) = self.last_tick
        {
            let delta_ms = now.saturating_duration_since(last).as_secs_f64() * 1_000.0;
            self.clock_ms += delta_ms;
            self.live_ms += delta_ms;
            self.flow_ms += delta_ms;
        }
        self.last_tick = Some(now);
    }

    fn record_raw(&mut self, kind: DeltaKind, raw: f64, now: Instant) {
        self.start_or_resume(kind, now);
        match kind {
            DeltaKind::Visible => self.raw_visible += raw,
            DeltaKind::Thinking => self.raw_thinking += raw,
        }
        let scale = match kind {
            DeltaKind::Visible => self.visible_scale.value,
            DeltaKind::Thinking => self.thinking_scale.value,
        };
        let tokens = raw * scale;
        let at = self.flow_ms;
        let (window_ms, min_span_ms) = match kind {
            DeltaKind::Visible => (WINDOW_MS, MIN_SPAN_MS),
            DeltaKind::Thinking => (THINKING_WINDOW_MS, THINKING_MIN_SPAN_MS),
        };
        let previous_at = self.last_event_flow_ms;
        if let Some(prev) = previous_at
            && at - prev > window_ms
        {
            self.boundary_until_ms = at + BACKLOG_MS;
        }
        self.last_event_flow_ms = Some(at);

        if self.awaiting_first_byte {
            self.first_byte_tokens += tokens;
            self.awaiting_first_byte = false;
        }
        if self.clock_ms < self.backlog_until_clock_ms {
            self.backlog_tokens += tokens;
            self.bound(at);
            return;
        }
        self.live_tokens += tokens;

        let since_prev = previous_at.map_or(0.0, |prev| at - prev);
        let arrival_ms = if since_prev > 0.0 {
            since_prev
        } else if tokens < MIN_WINDOW_TOKENS {
            MIN_BURST_SPAN_MS
        } else {
            1.0
        };
        if kind == DeltaKind::Visible && (tokens * 1_000.0) / arrival_ms > MAX_VALID_TPS {
            self.bound(at);
            return;
        }

        if at <= self.boundary_until_ms {
            self.bound(at);
        } else {
            self.events.push(FlowEvent { at_ms: at, tokens });
        }

        if let Some(reading) = self.window_tps(at, window_ms, min_span_ms) {
            self.tps = reading;
            self.latched_display_tps = reading as f32;
            self.peak = self.peak.max(reading);
        } else {
            let early = self.current_reading(now);
            if early > 0.0 {
                self.latched_display_tps = early;
            }
        }
    }

    fn bound(&mut self, at_ms: f64) {
        self.events.push(FlowEvent { at_ms, tokens: 0.0 });
        self.boundary_index = Some(self.events.len() - 1);
    }

    fn window_tps(&mut self, at_ms: f64, window_ms: f64, min_span_ms: f64) -> Option<f64> {
        while self.window_start_index + 1 < self.events.len()
            && self.events[self.window_start_index + 1].at_ms <= at_ms - THINKING_WINDOW_MS
        {
            self.window_start_index += 1;
        }
        if self.window_start_index >= COMPACTION_THRESHOLD {
            let drain = self.window_start_index;
            self.events.drain(..drain);
            self.boundary_index = self.boundary_index.and_then(|b| b.checked_sub(drain));
            self.window_start_index = 0;
        }
        let lowest = match self.boundary_index {
            Some(b) => b.max(self.window_start_index) + 1,
            None => self.window_start_index + 1,
        };
        let mut first = self.events.len();
        let mut tokens = 0.0;
        while first > lowest && self.events[first - 1].at_ms > at_ms - window_ms {
            first -= 1;
            tokens += self.events[first].tokens;
        }
        if first == self.events.len() || first == 0 {
            return None;
        }
        let span_ms = at_ms - self.events[first - 1].at_ms;
        if span_ms < min_span_ms || tokens < MIN_WINDOW_TOKENS {
            return None;
        }
        let rate = (tokens * 1_000.0) / span_ms;
        (rate <= MAX_VALID_TPS).then_some(rate)
    }

    fn clear_live(&mut self) {
        self.live_tokens = 0.0;
        self.live_ms = 0.0;
        self.backlog_tokens = 0.0;
        self.first_byte_tokens = 0.0;
        self.awaiting_first_byte = false;
        self.streamed_in_request = false;
        self.raw_visible = 0.0;
        self.raw_thinking = 0.0;
        self.visible_estimator.reset();
        self.thinking_estimator.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_token_estimator_is_chunk_boundary_invariant_and_accurate() {
        assert_eq!(estimate_chunk_tokens(""), 0.0);
        assert_eq!(estimate_chunk_tokens("   \n\t "), 0.0);
        // 8 English words + 2 punctuation marks = 10 tokens.
        assert_eq!(
            estimate_chunk_tokens("Hello world, this is a streaming test reply."),
            10.0
        );
        // 4 CJK characters + 1 CJK punctuation = 5 tokens.
        assert_eq!(estimate_chunk_tokens("你好世界！"), 5.0);

        // Splitting an identifier mid-word across chunks must yield the exact same count.
        let sample = "fn fast_stream() { println!(\"中文测试\"); }";
        let whole = estimate_chunk_tokens(sample);
        let mut split_est = WordTokenEstimator::default();
        let piecemeal: f64 = sample
            .chars()
            .map(|ch| {
                let mut buf = [0u8; 4];
                split_est.feed(ch.encode_utf8(&mut buf))
            })
            .sum();
        assert_eq!(whole, piecemeal);
    }

    #[test]
    fn steady_stream_holds_reading_across_inter_chunk_silences_without_dropping_to_zero() {
        let start = Instant::now();
        let mut tracker = TokenSpeedTracker::default();
        // Stream 80 tok/s (2 words every 25ms) for 3 seconds.
        for step in 0..120 {
            tracker.record_chunk(
                DeltaKind::Visible,
                "word word ",
                start + Duration::from_millis(step * 25),
            );
        }
        let at_3s = start + Duration::from_secs(3);
        let steady = tracker.tokens_per_sec(at_3s);
        assert!(
            (steady - 80.0).abs() < 4.0,
            "expected ~80 tok/s steady reading, got {steady}"
        );

        // Model thinks silently for 4 seconds before emitting the next chunk/tool call:
        // reading MUST stay steady instead of decaying to zero!
        let during_silence = tracker.tokens_per_sec(at_3s + Duration::from_secs(4));
        assert_eq!(
            during_silence, steady,
            "live tok/s must hold steady while model is generating, got {during_silence}"
        );
    }

    #[test]
    fn tool_execution_pauses_generation_clock_so_idle_time_never_dilutes_speed() {
        let start = Instant::now();
        let mut tracker = TokenSpeedTracker::default();

        // Burst 1: 60 tok/s (3 tokens every 50ms) for 2.5s = 150 tokens.
        for step in 0..=50 {
            tracker.record_chunk(
                DeltaKind::Visible,
                "one two three ",
                start + Duration::from_millis(step * 50),
            );
        }
        let t_pause = start + Duration::from_millis(2_500);
        tracker.pause(t_pause);

        // Brief tool hop (< 2.5s) holds both display AND floor glow;
        // extended 30-second tool execution calms the floor glow while keeping
        // the status-bar `tok/s` badge continuously visible without disappearing!
        assert!(tracker.tokens_per_sec(t_pause + Duration::from_millis(200)) > 55.0);
        assert!(tracker.floor_tokens_per_sec(t_pause + Duration::from_millis(200)) > 55.0);
        assert!(
            tracker.tokens_per_sec(t_pause + Duration::from_secs(10)) > 55.0,
            "status bar tok/s must stay visible during tool execution instead of disappearing"
        );
        assert_eq!(
            tracker.floor_tokens_per_sec(t_pause + Duration::from_secs(10)),
            0.0
        );

        // ...and the moment Burst 2 begins at t = 32.5s, the held reading resumes immediately
        // without any of the 30s tool wait entering the denominator!
        let burst2 = t_pause + Duration::from_secs(30);
        tracker.record_chunk(DeltaKind::Visible, "four five six ", burst2);
        let immediate_resume = tracker.tokens_per_sec(burst2);
        assert!(
            (immediate_resume - 60.0).abs() < 4.0,
            "expected immediate ~60 tok/s resume after 30s tool wait, got {immediate_resume}"
        );
        for step in 1..=40 {
            tracker.record_chunk(
                DeltaKind::Visible,
                "four five six ",
                burst2 + Duration::from_millis(step * 50),
            );
        }
        let t_end = burst2 + Duration::from_millis(2_000);
        let avg = tracker
            .average_tokens_per_sec(Duration::from_millis(34_500), t_end)
            .expect("final average");
        assert!(
            (avg - 60.0).abs() < 5.0,
            "final average must exclude 30s tool wait (~60 tok/s), got {avg}"
        );
    }

    #[test]
    fn provider_usage_settlement_calibrates_exact_tokens_and_rate() {
        let start = Instant::now();
        let mut tracker = TokenSpeedTracker::default();
        for step in 0..=60 {
            tracker.record_chunk(
                DeltaKind::Visible,
                "tok ",
                start + Duration::from_millis(step * 50),
            );
        }
        let t_settle = start + Duration::from_secs(3);
        // Provider reports exact 180 output tokens over the 3s response.
        tracker.settle_request(180, None, Some(180), t_settle);
        // Duplicate cumulative usage snapshot is ignored.
        tracker.settle_request(180, None, Some(180), t_settle);

        let avg = tracker
            .average_tokens_per_sec(Duration::from_secs(10), t_settle + Duration::from_secs(5))
            .expect("settled average");
        assert!(
            (avg - 60.0).abs() < 3.0,
            "settled 180 tokens over 3s generation should read ~60 tok/s, got {avg}"
        );
    }

    #[test]
    fn format_tokens_per_sec_follows_cindy_precision() {
        assert_eq!(format_tokens_per_sec(0.0), None);
        assert_eq!(format_tokens_per_sec(0.4), None);
        assert_eq!(format_tokens_per_sec(f32::NAN), None);
        assert_eq!(format_tokens_per_sec(4.25).as_deref(), Some("4.3 tok/s"));
        assert_eq!(format_tokens_per_sec(42.0).as_deref(), Some("42 tok/s"));
        assert_eq!(format_tokens_per_sec(68.4).as_deref(), Some("68.4 tok/s"));
        assert_eq!(format_tokens_per_sec(128.7).as_deref(), Some("129 tok/s"));
        let avg = format_avg_tokens_per_sec(68.4).unwrap();
        assert!(avg.ends_with("68.4 tok/s"), "unexpected avg label: {avg}");
    }

    #[test]
    fn short_thought_before_tool_call_latches_and_never_disappears_mid_turn() {
        let start = Instant::now();
        let mut tracker = TokenSpeedTracker::default();
        // Short 600ms thought before a tool call (common in agentic coding turns).
        for step in 0..=12 {
            tracker.record_chunk(
                DeltaKind::Thinking,
                "检查文件 ",
                start + Duration::from_millis(step * 50),
            );
        }
        let t_pause = start + Duration::from_millis(600);
        let before_pause = tracker.tokens_per_sec(t_pause);
        assert!(
            before_pause > 20.0,
            "expected early reading on 600ms thought, got {before_pause}"
        );

        // Tool runs + next step TTFT waits 4 seconds: display reading must NOT vanish!
        tracker.pause(t_pause);
        let during_wait = tracker.tokens_per_sec(t_pause + Duration::from_secs(4));
        assert_eq!(
            during_wait, before_pause,
            "latched reading must stay visible across tool + TTFT wait"
        );
    }

    #[test]
    fn single_chunk_buffered_thought_burst_before_tool_call_displays_immediately_and_persists() {
        let t0 = Instant::now();
        let mut tracker = TokenSpeedTracker::default();
        tracker.begin_turn(t0);

        // Server thinks for 2.0s, then flushes a single 40-token thought summary
        // chunk at t = 2.0s followed 20ms later by a ToolCall!
        let t_thought = t0 + Duration::from_secs(2);
        tracker.record_chunk(DeltaKind::Thinking, &"思考".repeat(20), t_thought);
        let at_thought = tracker.tokens_per_sec(t_thought);
        assert!(
            (at_thought - 20.0).abs() < 1.0,
            "single-chunk buffered thought should immediately read ~20 tok/s, got {at_thought}"
        );

        let t_tool_start = t_thought + Duration::from_millis(20);
        tracker.pause(t_tool_start);
        // Tool runs for 8 seconds — badge must stay visible at ~20 tok/s and ignore tool wait!
        let during_tool = tracker.tokens_per_sec(t_tool_start + Duration::from_secs(5));
        assert!(
            (during_tool - 20.0).abs() < 1.0,
            "tok/s must remain visible during tool execution, got {during_tool}"
        );

        // Tool finishes at t = 10.02s; model thinks 1.5s and emits another 30-token buffered thought.
        let t_tool_done = t_tool_start + Duration::from_secs(8);
        tracker.mark_step_waiting(t_tool_done);
        let t_thought2 = t_tool_done + Duration::from_millis(1_500);
        tracker.record_chunk(DeltaKind::Thinking, &"分析".repeat(15), t_thought2);
        tracker.pause(t_thought2 + Duration::from_millis(10));

        let avg = tracker
            .average_tokens_per_sec(
                Duration::from_millis(11_530),
                t_thought2 + Duration::from_millis(10),
            )
            .expect("buffered multi-step avg");
        assert!(
            (avg - 20.0).abs() < 2.0,
            "8s tool execution must be excluded (~70 tok / ~3.5s = ~20 tok/s), got {avg}"
        );
    }
}
