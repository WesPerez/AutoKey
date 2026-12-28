//! Central Fiona mushroom minigame monitor, high-speed trajectory tracker, and closed-loop solver.
//!
//! Monitors only the central region of the bound window, detects when the mushroom popup opens,
//! locks the initial marked target slot (arrow + eyes + halo), tracks all 4 mushrooms at high FPS
//! across all 4 shuffle rounds, clicks the exact bottom button (1-4) inside the popup geometry,
//! and clicks the final "確認" button when the completion dialog appears.

mod tracker;
mod ui;
mod vision;

#[cfg(test)]
mod tests;

use crate::output_gate::OutputGate;
use crate::window::{BoundWindow, WindowBinding};
use crate::workflow::{ClickMethod, ClickOptions, MouseKind, MouseTarget};
use eframe::egui;
use image::RgbaImage;
use parking_lot::Mutex;
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tracker::{MushroomTracker, TrackEvent};
use vision::{
    button_region_visibility, confirm_point_visibility, confirm_region_visibility,
    detect_confirm_button, detect_countdown_warmup_patch, detect_initial_target, locate_popup,
    popup_region_visibility, verify_popup_structure, wells_region_visibility, PopupRect,
    RegionVisibility,
};

const IDLE_POLL: Duration = Duration::from_millis(300);
const WARMUP_POLL: Duration = Duration::from_millis(80);
const WARMUP_PROBE_INTERVAL: Duration = Duration::from_millis(600);
const OBSERVE_WAIT_POLL: Duration = Duration::from_millis(180);
const CONFIRM_ACTIVE_POLL: Duration = Duration::from_millis(60);
const ACTIVE_POLL: Duration = Duration::from_millis(16);
const MOVE_WAIT_MS: u32 = 45;
const HOLD_MS: u32 = 35;
// Include time in capture, recognition, dispatch and cursor settling.
const MAX_DOWN_AGE: Duration = Duration::from_millis(90);
const WARMUP_ACTIVE_MS: u64 = 4_000;
const WARMUP_COOLDOWN_MS: u64 = 8_000;
const GATE_BUSY_RETRY_MS: u64 = 20;
const MAX_DIGIT_PENDING_MS: u64 = 3_000;
const POPUP_DEBOUNCE_FRAMES: u8 = 2;
const TARGET_CONFIRM_FRAMES: u8 = 2;
// One 30 Hz source image may span three polls at 16 ms. Colour-only
// cues need a longer observation than a geometrically distinct arrow.
const WEAK_CUE_SPAN_MS: u64 = 40;
const WELL_CONFIRM_FRAMES: u8 = 2;
const POPUP_MISSING_RESET_FRAMES: u8 = 20;
const OBSERVE_POPUP_ABSENT_FRAMES: u8 = 3;
const TRACKING_POPUP_ABSENT_FRAMES: u8 = 3;
const MAX_STILL_CONTINUITY_GAP_MS: u64 = 250;
const CANDIDATE_MAX_AGE_MS: u64 = 1_200;
const TARGET_GAP_MAX_MS: u64 = 450;
const TARGET_MAX_MISS_STREAK: u8 = 4;
const MIN_TARGET_CONFIDENCE: f32 = 0.08;
const CONFIRM_POS_TOLERANCE_PX: u32 = 18;
const CONFIRM_WAIT_TIMEOUT_MS: u64 = 12_000;
const OBSERVE_MANUAL_TIMEOUT_MS: u64 = 30_000;
const OCCLUDED_TIMEOUT_MS: u64 = 10_000;
const CAPTURE_UNAVAILABLE_TIMEOUT_MS: u64 = 6_000;
const IDLE_FULL_SCAN_EVERY: u32 = 4;
const MAX_CLICK_RETRIES: u8 = 3;
const CLICK_RETRY_BACKOFF_MS: u64 = 180;
const DIGIT_VERIFY_TIMEOUT_MS: u64 = 450;
const CONFIRM_VERIFY_TIMEOUT_MS: u64 = 450;
const CONFIRM_VANISH_FRAMES: u8 = 2;
const MAX_LOGS: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClickMode {
    Auto,
    Background,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Idle,
    WaitingPopup,
    LockingTarget,
    TrackingShuffle,
    WaitingConfirm,
}

/// Output action emitted by `MushroomEngine::step` in ROI coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EngineAction {
    None,
    ClickDigit {
        round: u8,
        slot: u8,
        roi_x: u32,
        roi_y: u32,
    },
    ClickConfirm {
        roi_x: u32,
        roi_y: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameSource {
    Live,
    SharedCache,
}

/// One frame observation with deterministic monotonic timestamp and unique frame sequence.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FrameObservation<'a> {
    pub frame: &'a RgbaImage,
    pub now_ms: u64,
    pub frame_seq: u64,
    pub source: FrameSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RoundAcceptKind {
    /// A dispatched digit matched two score readings.
    AutoVerified,
    /// Dialog transition observed without a readable fourth digit.
    ConfirmTransition,
    /// Observe-only mode saw round progression, but the manual slot clicked by the user is unverified.
    ManualSlotUnverified,
    /// Auto-click never succeeded (or was not dispatched), yet score wells advanced externally.
    ExternalAdvance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RoundRecord {
    pub round: u8,
    pub predicted_slot: u8,
    pub accept: RoundAcceptKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionEndReason {
    ConfirmCompleted,
    ObserveCompleted,
    ConfirmDismissedWithoutClick,
    PopupClosed,
    ObserveTimeout,
    ClickRetriesExhausted,
    ConfirmTimeout,
    OccludedTimeout,
    CaptureUnavailable,
    GeometryChanged,
    TrackingTimeout,
    ScoreChanged,
}

/// Outcome of attempting to dispatch a click via `OutputGate` and the platform layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClickDispatchOutcome {
    /// Platform click completed without error.
    Sent,
    /// No button press was sent. The cursor may already have moved before the deadline.
    /// Re-verify on a fresh frame without consuming an attempt.
    NotDispatched,
    /// Error occurred after input may have already been pressed/sent; must inspect live state
    /// (score wells / dialog disappearance) before retrying.
    MaybeDispatched,
}

#[derive(Debug, Clone, Copy)]
struct CandidateTarget {
    slot: u8,
    streak: u8,
    cue: &'static str,
    generation: u64,
    first_seen_ms: u64,
    last_seen_ms: u64,
    last_seq: u64,
    source: FrameSource,
    miss_streak: u8,
}

#[derive(Debug, Clone, Copy)]
struct PendingDigitClick {
    round: u8,
    slot: u8,
    popup_generation: u64,
    frame_dims: (u32, u32),
    roi_x: u32,
    roi_y: u32,
    expected_wells: u8,
    attempts: u8,
    awaiting_dispatch: bool,
    observe_only: bool,
    any_dispatch_succeeded: bool,
    last_dispatch_ok: Option<bool>,
    started_at_ms: u64,
    attempt_started_at_ms: u64,
    backoff_until_ms: Option<u64>,
    disabled_hits: u8,
    // None permanently closes retries for this choice, but not score verification.
    last_enabled_ms: Option<u64>,
    confirmed_digit: u8,
    well_confirm_streak: u8,
    round4_confirm_streak: u8,
    round4_confirm_pos: Option<(u32, u32)>,
    popup_absent_streak: u8,
    occluded_since_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
struct PendingConfirmClick {
    popup_generation: u64,
    frame_dims: (u32, u32),
    roi_x: u32,
    roi_y: u32,
    attempts: u8,
    awaiting_dispatch: bool,
    observe_only: bool,
    any_dispatch_succeeded: bool,
    last_dispatch_ok: Option<bool>,
    started_at_ms: u64,
    attempt_started_at_ms: u64,
    backoff_until_ms: Option<u64>,
    retry_confirm_hits: u8,
    retry_confirm_pos: Option<(u32, u32)>,
    vanish_streak: u8,
    occluded_since_ms: Option<u64>,
}

/// Pure, deterministic closed-loop state machine for the Fiona mushroom minigame.
///
/// Decoupled from Win32 capture/clicking so both the live worker thread and the
/// 120+ scenario test suite execute the exact same logic.
pub(crate) struct MushroomEngine {
    phase: Phase,
    popup_generation: u64,
    popup_frame_dims: Option<(u32, u32)>,
    popup_hits: u8,
    popup_candidate_since_ms: Option<u64>,
    popup_missing: u8,
    popup_rect: Option<PopupRect>,
    candidate_slot: Option<CandidateTarget>,
    initial_cue: Option<&'static str>,
    tracker: Option<MushroomTracker>,
    round_index: u8, // 0..4
    /// Auto-verified round answers only (never polluted by unverified manual clicks).
    answers: Vec<u8>,
    /// Per-round records separating predicted slot from verification/acceptance kind.
    round_records: Vec<RoundRecord>,
    pending_digit: Option<PendingDigitClick>,
    confirm_hits: u8,
    confirm_pos: Option<(u32, u32)>,
    confirm_wait_started_ms: Option<u64>,
    pending_confirm: Option<PendingConfirmClick>,
    completed_runs: u32,
    observed_completions: u32,
    occluded_since_ms: Option<u64>,
    capture_unavailable_since_ms: Option<u64>,
    last_end_reason: Option<SessionEndReason>,
    warmup_until_ms: Option<u64>,
    warmup_cooldown_until_ms: u64,
    last_now_ms: Option<u64>,
    last_fresh_ms: Option<u64>,
    last_frame_seq: Option<u64>,
    shared_seq: Option<u64>,
    score: [u8; 4],
    last_tracker_obs_ms: Option<u64>,
    phase_started_ms: Option<u64>,
    #[cfg(test)]
    synthetic_now_ms: u64,
    #[cfg(test)]
    synthetic_seq: u64,
}

fn same_confirm(previous: Option<(u32, u32)>, (x, y): (u32, u32)) -> bool {
    previous.is_some_and(|(px, py)| {
        px.abs_diff(x) <= CONFIRM_POS_TOLERANCE_PX && py.abs_diff(y) <= CONFIRM_POS_TOLERANCE_PX
    })
}

impl MushroomEngine {
    pub(crate) fn new() -> Self {
        Self {
            phase: Phase::WaitingPopup,
            popup_generation: 0,
            popup_frame_dims: None,
            popup_hits: 0,
            popup_candidate_since_ms: None,
            popup_missing: 0,
            popup_rect: None,
            candidate_slot: None,
            initial_cue: None,
            tracker: None,
            round_index: 0,
            answers: Vec::with_capacity(4),
            round_records: Vec::with_capacity(4),
            pending_digit: None,
            confirm_hits: 0,
            confirm_pos: None,
            confirm_wait_started_ms: None,
            pending_confirm: None,
            completed_runs: 0,
            observed_completions: 0,
            occluded_since_ms: None,
            capture_unavailable_since_ms: None,
            last_end_reason: None,
            warmup_until_ms: None,
            warmup_cooldown_until_ms: 0,
            last_now_ms: None,
            last_fresh_ms: None,
            last_frame_seq: None,
            shared_seq: None,
            score: [0; 4],
            last_tracker_obs_ms: None,
            phase_started_ms: None,
            #[cfg(test)]
            synthetic_now_ms: 0,
            #[cfg(test)]
            synthetic_seq: 0,
        }
    }

    pub(crate) fn phase(&self) -> Phase {
        self.phase
    }

    pub(crate) fn target_slot(&self) -> Option<u8> {
        self.tracker
            .as_ref()
            .map(MushroomTracker::target_slot)
            .or_else(|| self.candidate_slot.map(|c| c.slot))
    }

    pub(crate) fn answers(&self) -> &[u8] {
        &self.answers
    }

    pub(crate) fn round_records(&self) -> &[RoundRecord] {
        &self.round_records
    }

    pub(crate) fn initial_cue(&self) -> Option<&'static str> {
        self.initial_cue
    }

    pub(crate) fn completed_runs(&self) -> u32 {
        self.completed_runs
    }

    #[cfg(test)]
    pub(crate) fn observed_completions(&self) -> u32 {
        self.observed_completions
    }

    pub(crate) fn last_end_reason(&self) -> Option<SessionEndReason> {
        self.last_end_reason
    }

    pub(crate) fn popup_visible(&self) -> bool {
        self.popup_rect.is_some()
    }

    pub(crate) fn popup_rect(&self) -> Option<PopupRect> {
        self.popup_rect
    }

    pub(crate) fn popup_generation(&self) -> u64 {
        self.popup_generation
    }

    /// Whether a bottom-right countdown warmup pre-heat window is currently active.
    pub(crate) fn warmup_active(&self) -> bool {
        let Some(until) = self.warmup_until_ms else {
            return false;
        };
        let now = self.last_now_ms.unwrap_or(0);
        self.phase == Phase::WaitingPopup && self.popup_rect.is_none() && now < until
    }

    /// Feed a cropped bottom-right client patch into the candidate warmup probe.
    pub(crate) fn observe_warmup_patch(&mut self, patch: &RgbaImage, now_ms: u64) -> bool {
        self.observe_warmup_signal(detect_countdown_warmup_patch(patch), now_ms)
    }

    fn observe_warmup_signal(&mut self, detected: bool, now_ms: u64) -> bool {
        let now_ms = self.last_now_ms.map_or(now_ms, |prev| now_ms.max(prev));
        // The corner probe runs after capture, before the centre frame is analysed.
        // It must not advance the watermark for centre observations.
        if self.phase != Phase::WaitingPopup || self.popup_rect.is_some() {
            self.warmup_until_ms = None;
            return false;
        }
        if let Some(until) = self.warmup_until_ms {
            if now_ms >= until {
                self.warmup_until_ms = None;
                self.warmup_cooldown_until_ms = now_ms.saturating_add(WARMUP_COOLDOWN_MS);
            } else {
                return true;
            }
        }
        if now_ms < self.warmup_cooldown_until_ms {
            return false;
        }
        if detected {
            self.warmup_until_ms = Some(now_ms.saturating_add(WARMUP_ACTIVE_MS));
            return true;
        }
        false
    }

    /// Whether the worker may reuse a cached full-client crop in idle polling.
    /// Disabled during active warmup so 80ms pre-heat ticks never spin on 350ms stale cache frames.
    pub(crate) fn uses_idle_shared_frame(&self) -> bool {
        self.phase == Phase::WaitingPopup && !self.popup_visible() && !self.warmup_active()
    }

    /// Recommended worker poll cadence for the current state.
    pub(crate) fn recommended_poll(&self) -> Duration {
        match self.phase {
            Phase::WaitingPopup => {
                if self.popup_rect.is_some() {
                    ACTIVE_POLL
                } else if self.warmup_active() {
                    WARMUP_POLL
                } else {
                    IDLE_POLL
                }
            }
            Phase::LockingTarget => ACTIVE_POLL,
            Phase::TrackingShuffle => {
                // Keep passive waiting cheap, but confirm a possible receipt
                // promptly so that the next shuffle is observed from the start.
                if self.pending_digit.is_some_and(|p| {
                    p.observe_only
                        && !p.awaiting_dispatch
                        && p.well_confirm_streak == 0
                        && p.round4_confirm_streak == 0
                }) {
                    OBSERVE_WAIT_POLL
                } else {
                    ACTIVE_POLL
                }
            }
            Phase::WaitingConfirm => {
                if self
                    .pending_confirm
                    .is_some_and(|c| c.observe_only && !c.awaiting_dispatch)
                {
                    OBSERVE_WAIT_POLL
                } else if self.pending_confirm.is_some() || self.confirm_hits > 0 {
                    CONFIRM_ACTIVE_POLL
                } else {
                    OBSERVE_WAIT_POLL
                }
            }
            Phase::Idle => IDLE_POLL,
        }
    }

    pub(crate) fn target_motion_detail(
        &self,
    ) -> Option<(
        u8,
        &'static str,
        tracker::Track,
        [tracker::Track; 4],
        bool,
        u32,
    )> {
        self.tracker.as_ref().map(|t| {
            (
                t.target_slot(),
                t.target_direction(),
                t.target_track(),
                t.all_tracks(),
                t.in_motion,
                t.round_frames,
            )
        })
    }

    /// Report whether the last emitted `ClickDigit` or `ClickConfirm` was successfully dispatched.
    ///
    /// On dispatch failure (`ok == false`), the engine schedules a retry up to `MAX_CLICK_RETRIES`
    /// instead of advancing the round or marking a run completed. After the final failure it
    /// keeps observing the game state through one verification timeout before resetting.
    #[cfg(test)]
    pub(crate) fn report_click_result(&mut self, ok: bool) {
        let outcome = if ok {
            ClickDispatchOutcome::Sent
        } else {
            ClickDispatchOutcome::MaybeDispatched
        };
        self.report_click_outcome(outcome);
    }

    /// Report the precise click-dispatch outcome (`Sent`, `NotDispatched`, or `MaybeDispatched`).
    ///
    /// - A failure before button down does not consume a click attempt. The engine
    ///   re-verifies before trying again within the bounded deadline.
    /// - `MaybeDispatched` consumes the attempt and waits for backoff + visual verification
    ///   (score wells / dialog disappearance) before retrying.
    pub(crate) fn report_click_outcome(&mut self, outcome: ClickDispatchOutcome) {
        let now_ms = self.last_now_ms.unwrap_or(0);
        if let Some(p) = &mut self.pending_digit {
            if p.awaiting_dispatch {
                p.awaiting_dispatch = false;
                p.observe_only = false;
                p.attempt_started_at_ms = now_ms;
                match outcome {
                    ClickDispatchOutcome::Sent => {
                        p.last_dispatch_ok = Some(true);
                        p.any_dispatch_succeeded = true;
                        p.backoff_until_ms = None;
                    }
                    ClickDispatchOutcome::NotDispatched => {
                        p.attempts = p.attempts.saturating_sub(1);
                        p.last_dispatch_ok = None;
                        p.backoff_until_ms = Some(now_ms.saturating_add(GATE_BUSY_RETRY_MS));
                    }
                    ClickDispatchOutcome::MaybeDispatched => {
                        p.last_dispatch_ok = Some(false);
                        if p.attempts >= MAX_CLICK_RETRIES {
                            // Input dispatch may return an error after the target accepted the click.
                            // Preserve one final visual-verification window before resetting.
                            p.backoff_until_ms = None;
                        } else {
                            p.backoff_until_ms =
                                Some(now_ms.saturating_add(CLICK_RETRY_BACKOFF_MS));
                        }
                    }
                }
                return;
            }
        }
        if let Some(c) = &mut self.pending_confirm {
            if c.awaiting_dispatch {
                c.awaiting_dispatch = false;
                c.observe_only = false;
                c.attempt_started_at_ms = now_ms;
                match outcome {
                    ClickDispatchOutcome::Sent => {
                        c.last_dispatch_ok = Some(true);
                        c.any_dispatch_succeeded = true;
                        c.backoff_until_ms = None;
                        c.vanish_streak = 0;
                    }
                    ClickDispatchOutcome::NotDispatched => {
                        c.attempts = c.attempts.saturating_sub(1);
                        c.last_dispatch_ok = None;
                        c.backoff_until_ms = Some(now_ms.saturating_add(GATE_BUSY_RETRY_MS));
                        c.retry_confirm_hits = 0;
                        c.retry_confirm_pos = None;
                    }
                    ClickDispatchOutcome::MaybeDispatched => {
                        c.last_dispatch_ok = Some(false);
                        if c.attempts >= MAX_CLICK_RETRIES {
                            c.backoff_until_ms = None;
                        } else {
                            c.backoff_until_ms =
                                Some(now_ms.saturating_add(CLICK_RETRY_BACKOFF_MS));
                            c.retry_confirm_hits = 0;
                            c.retry_confirm_pos = None;
                        }
                    }
                }
            }
        }
    }

    /// Report that automatic clicking is disabled so the engine should passively wait for the
    /// user's manual click (verified via score-well increment or confirm-dialog dismissal).
    pub(crate) fn report_observe_only(&mut self) {
        let now_ms = self.last_now_ms.unwrap_or(0);
        if let Some(p) = &mut self.pending_digit {
            if p.awaiting_dispatch {
                p.awaiting_dispatch = false;
                p.observe_only = true;
                p.started_at_ms = now_ms;
                p.attempt_started_at_ms = now_ms;
                p.backoff_until_ms = None;
                return;
            }
        }
        if let Some(c) = &mut self.pending_confirm {
            if c.awaiting_dispatch {
                c.awaiting_dispatch = false;
                c.observe_only = true;
                c.started_at_ms = now_ms;
                c.attempt_started_at_ms = now_ms;
                c.backoff_until_ms = None;
                c.vanish_streak = 0;
            }
        }
    }

    /// Report a capture failure / temporarily unavailable target at monotonic timestamp `now_ms`.
    ///
    /// Never treats capture failure as popup/confirm dismissal; only resets after bounded
    /// unavailability timeout while preserving real monotonic wall-clock elapsed time.
    pub(crate) fn report_capture_failure(&mut self, now_ms: u64) {
        let now_ms = self.last_now_ms.map_or(now_ms, |prev| now_ms.max(prev));
        self.last_now_ms = Some(now_ms);
        if let Some(tracker) = &mut self.tracker {
            tracker.clear_stillness();
        }
        self.interrupt_receipt_evidence();
        if self.phase == Phase::WaitingPopup && self.popup_rect.is_none() {
            self.capture_unavailable_since_ms = None;
            return;
        }
        let since = *self.capture_unavailable_since_ms.get_or_insert(now_ms);
        if now_ms.saturating_sub(since) >= CAPTURE_UNAVAILABLE_TIMEOUT_MS {
            self.reset_to_waiting_with_reason(Some(SessionEndReason::CaptureUnavailable));
        }
    }

    // A failed capture or a long observation gap breaks consecutive readings.
    // Keep the pending action so a later pair of fresh receipts can still count.
    fn interrupt_receipt_evidence(&mut self) {
        if let Some(p) = &mut self.pending_digit {
            if p.disabled_hits < 2 {
                p.disabled_hits = 0;
            }
            p.well_confirm_streak = 0;
            p.round4_confirm_streak = 0;
            p.round4_confirm_pos = None;
        }
        if let Some(c) = &mut self.pending_confirm {
            c.vanish_streak = 0;
            c.retry_confirm_hits = 0;
            c.retry_confirm_pos = None;
        }
        self.confirm_hits = 0;
        self.confirm_pos = None;
    }

    fn reset_to_waiting(&mut self) {
        self.reset_to_waiting_with_reason(None);
    }

    fn reset_to_waiting_with_reason(&mut self, reason: Option<SessionEndReason>) {
        self.phase = Phase::WaitingPopup;
        self.popup_frame_dims = None;
        self.popup_hits = 0;
        self.popup_candidate_since_ms = None;
        self.popup_missing = 0;
        self.popup_rect = None;
        self.candidate_slot = None;
        self.initial_cue = None;
        self.tracker = None;
        self.round_index = 0;
        self.phase_started_ms = None;
        self.answers.clear();
        self.score = [0; 4];
        self.round_records.clear();
        self.pending_digit = None;
        self.confirm_hits = 0;
        self.confirm_pos = None;
        self.confirm_wait_started_ms = None;
        self.pending_confirm = None;
        self.occluded_since_ms = None;
        self.capture_unavailable_since_ms = None;
        self.last_tracker_obs_ms = None;
        self.warmup_until_ms = None;
        if reason.is_some() {
            self.last_end_reason = reason;
        }
    }

    /// Shared visibility + structure gate used by BOTH initial digit dispatch and digit retries.
    /// Rejects even small (<12% popup area) local occlusions over the target button or score wells.
    fn digit_dispatch_clear(frame: &RgbaImage, rect: PopupRect, slot: u8) -> bool {
        popup_region_visibility(frame, rect) == RegionVisibility::Clear
            && button_region_visibility(frame, rect, slot) == RegionVisibility::Clear
            && wells_region_visibility(frame, rect) == RegionVisibility::Clear
            && vision::popup_button_state(frame, rect) == vision::ButtonState::EnabledCyan
    }

    fn digit_ready(&self, frame: &RgbaImage, rect: PopupRect, slot: u8) -> bool {
        Self::digit_dispatch_clear(frame, rect, slot)
            && vision::read_score(frame, rect, self.round_index) == Some(self.score)
    }

    /// Shared visibility gate used by BOTH initial confirm dispatch and confirm retries.
    fn confirm_dispatch_clear(frame: &RgbaImage, cx: u32, cy: u32) -> bool {
        confirm_region_visibility(frame) == RegionVisibility::Clear
            && confirm_point_visibility(frame, cx, cy) == RegionVisibility::Clear
    }

    fn observe_initial_target(
        &mut self,
        frame: &RgbaImage,
        rect: PopupRect,
        now_ms: u64,
        frame_seq: u64,
        source: FrameSource,
        allow_lock: bool,
    ) {
        if let Some(det) = detect_initial_target(frame, rect) {
            if det.confidence < MIN_TARGET_CONFIDENCE {
                return;
            }
            let next = match self.candidate_slot {
                Some(prev)
                    if prev.generation == self.popup_generation
                        && prev.slot == det.slot
                        && (prev.source != source || prev.last_seq != frame_seq)
                        && now_ms.saturating_sub(prev.last_seen_ms) <= TARGET_GAP_MAX_MS =>
                {
                    CandidateTarget {
                        slot: det.slot,
                        streak: prev.streak.saturating_add(1),
                        cue: det.cue,
                        generation: self.popup_generation,
                        first_seen_ms: prev.first_seen_ms,
                        last_seen_ms: now_ms,
                        last_seq: frame_seq,
                        source,
                        miss_streak: 0,
                    }
                }
                Some(prev)
                    if prev.generation == self.popup_generation
                        && prev.source == source
                        && prev.last_seq == frame_seq =>
                {
                    prev
                }
                _ => CandidateTarget {
                    slot: det.slot,
                    streak: 1,
                    first_seen_ms: now_ms,
                    cue: det.cue,
                    generation: self.popup_generation,
                    last_seen_ms: now_ms,
                    last_seq: frame_seq,
                    source,
                    miss_streak: 0,
                },
            };
            self.candidate_slot = Some(next);
            let sustained = !matches!(next.cue, "eyes" | "halo")
                || now_ms.saturating_sub(next.first_seen_ms) >= WEAK_CUE_SPAN_MS;
            if allow_lock
                && source == FrameSource::Live
                && next.streak >= TARGET_CONFIRM_FRAMES
                && sustained
            {
                let Some((filled, score)) = vision::current_score(frame, rect) else {
                    return;
                };
                let known = usize::from(self.round_index);
                if filled < self.round_index || score[..known] != self.score[..known] {
                    self.reset_to_waiting_with_reason(Some(SessionEndReason::ScoreChanged));
                    return;
                }
                if filled == 4 {
                    return;
                }
                self.score = score;
                self.initial_cue = Some(next.cue);
                self.candidate_slot = None;
                self.tracker = Some(MushroomTracker::new(frame, rect, next.slot));
                self.round_index = filled;
                self.phase_started_ms = Some(now_ms);
                self.last_tracker_obs_ms = Some(now_ms);
                self.phase = Phase::TrackingShuffle;
            }
        } else if let Some(mut prev) = self.candidate_slot {
            if prev.source != source || prev.last_seq != frame_seq {
                prev.miss_streak = prev.miss_streak.saturating_add(1);
            }
            if prev.miss_streak >= TARGET_MAX_MISS_STREAK
                || now_ms.saturating_sub(prev.last_seen_ms) > TARGET_GAP_MAX_MS
            {
                self.candidate_slot = None;
            } else {
                self.candidate_slot = Some(prev);
            }
        }
    }

    fn relock_target(&mut self, now_ms: u64) {
        self.pending_digit = None;
        self.phase = Phase::LockingTarget;
        self.phase_started_ms = Some(now_ms);
        self.tracker = None;
        self.candidate_slot = None;
        self.initial_cue = None;
        self.last_tracker_obs_ms = None;
    }

    // Replayed or out-of-order images advance deadlines only. Their geometry,
    // visibility and pixel contents cannot modify any observation streak.
    fn expire_without_observation(&mut self, now_ms: u64) {
        let elapsed = |start: u64| now_ms.saturating_sub(start);
        let reason = if self
            .capture_unavailable_since_ms
            .is_some_and(|t| elapsed(t) >= CAPTURE_UNAVAILABLE_TIMEOUT_MS)
        {
            Some(SessionEndReason::CaptureUnavailable)
        } else if let Some(p) = self.pending_digit {
            if p.observe_only {
                (elapsed(p.started_at_ms) >= OBSERVE_MANUAL_TIMEOUT_MS)
                    .then_some(SessionEndReason::ObserveTimeout)
            } else {
                (elapsed(p.started_at_ms) >= MAX_DIGIT_PENDING_MS)
                    .then_some(SessionEndReason::ClickRetriesExhausted)
            }
        } else if let Some(p) = self.pending_confirm {
            if p.observe_only {
                (elapsed(p.started_at_ms) >= OBSERVE_MANUAL_TIMEOUT_MS)
                    .then_some(SessionEndReason::ObserveTimeout)
            } else {
                (elapsed(p.started_at_ms) >= CONFIRM_WAIT_TIMEOUT_MS)
                    .then_some(SessionEndReason::ConfirmTimeout)
            }
        } else if self.phase == Phase::WaitingConfirm {
            (elapsed(*self.confirm_wait_started_ms.get_or_insert(now_ms))
                >= CONFIRM_WAIT_TIMEOUT_MS)
                .then_some(SessionEndReason::ConfirmTimeout)
        } else if self
            .occluded_since_ms
            .is_some_and(|t| elapsed(t) >= OCCLUDED_TIMEOUT_MS)
        {
            Some(SessionEndReason::OccludedTimeout)
        } else {
            if self.phase == Phase::WaitingPopup
                && self
                    .popup_candidate_since_ms
                    .is_some_and(|t| elapsed(t) >= CANDIDATE_MAX_AGE_MS)
            {
                self.popup_hits = 0;
                self.popup_rect = None;
                self.popup_candidate_since_ms = None;
                self.candidate_slot = None;
            } else if self.phase == Phase::LockingTarget
                && self
                    .candidate_slot
                    .is_some_and(|c| elapsed(c.last_seen_ms) > TARGET_GAP_MAX_MS)
            {
                self.candidate_slot = None;
            }
            None
        };
        if let Some(reason) = reason {
            self.reset_to_waiting_with_reason(Some(reason));
        }
    }

    /// Process one captured central-ROI frame taken `dt_ms` ms after the previous frame.
    #[cfg(test)]
    pub(crate) fn step(&mut self, frame: &RgbaImage, dt_ms: u32) -> EngineAction {
        self.synthetic_now_ms = self.synthetic_now_ms.saturating_add(u64::from(dt_ms));
        self.synthetic_seq = self.synthetic_seq.saturating_add(1);
        self.step_observed(FrameObservation {
            frame,
            now_ms: self.synthetic_now_ms,
            frame_seq: self.synthetic_seq,
            source: FrameSource::Live,
        })
    }

    /// Process one observed frame with real monotonic timestamp and unique frame sequence.
    pub(crate) fn step_observed(&mut self, obs: FrameObservation<'_>) -> EngineAction {
        let frame = obs.frame;
        let now_ms = self
            .last_now_ms
            .map_or(obs.now_ms, |prev| obs.now_ms.max(prev));
        let watermark = match obs.source {
            FrameSource::Live => &mut self.last_frame_seq,
            FrameSource::SharedCache => &mut self.shared_seq,
        };
        // Only discovery may consume the shared cache. A cached frame cannot
        // authorize a dispatch, a retry, or a score/confirmation transition.
        let is_fresh_frame = watermark.is_none_or(|seq| obs.frame_seq > seq)
            && (obs.source == FrameSource::Live
                || (self.phase == Phase::WaitingPopup && self.popup_rect.is_none()))
            && obs.now_ms == now_ms;
        if is_fresh_frame {
            *watermark = Some(obs.frame_seq);
        }
        self.last_now_ms = Some(now_ms);
        if let Some(until) = self.warmup_until_ms {
            if now_ms >= until {
                self.warmup_until_ms = None;
                self.warmup_cooldown_until_ms = now_ms.saturating_add(WARMUP_COOLDOWN_MS);
            }
        }
        let cur_dims = frame.dimensions();
        if is_fresh_frame
            && self.phase != Phase::WaitingPopup
            && self.popup_frame_dims.is_some_and(|prev| prev != cur_dims)
        {
            // Client/ROI size changed mid-session: invalidate pending actions and re-locate.
            self.reset_to_waiting_with_reason(Some(SessionEndReason::GeometryChanged));
            return EngineAction::None;
        }

        // A frozen, low-confidence or marker-free stage must not keep the
        // worker in active polling indefinitely. Pending actions own deadlines.
        if matches!(self.phase, Phase::LockingTarget | Phase::TrackingShuffle)
            && self.pending_digit.is_none()
            && now_ms.saturating_sub(*self.phase_started_ms.get_or_insert(now_ms))
                >= OBSERVE_MANUAL_TIMEOUT_MS
        {
            self.reset_to_waiting_with_reason(Some(SessionEndReason::TrackingTimeout));
            return EngineAction::None;
        }
        if !is_fresh_frame {
            self.expire_without_observation(now_ms);
            return EngineAction::None;
        }
        if self
            .last_fresh_ms
            .replace(now_ms)
            .is_some_and(|last| now_ms.saturating_sub(last) > MAX_STILL_CONTINUITY_GAP_MS)
        {
            self.interrupt_receipt_evidence();
        }
        self.capture_unavailable_since_ms = None;
        match self.phase {
            Phase::Idle => {
                self.phase = Phase::WaitingPopup;
                EngineAction::None
            }
            Phase::WaitingPopup => {
                if let Some(rect) = locate_popup(frame) {
                    let within_window = self
                        .popup_candidate_since_ms
                        .is_some_and(|since| now_ms.saturating_sub(since) <= CANDIDATE_MAX_AGE_MS);
                    let stable = self.popup_rect.is_some_and(|prev| {
                        within_window
                            && prev.x.abs_diff(rect.x) <= 28
                            && prev.y.abs_diff(rect.y) <= 28
                            && prev.w.abs_diff(rect.w) <= 48
                            && prev.h.abs_diff(rect.h) <= 36
                    });
                    if stable {
                        self.popup_hits = self.popup_hits.saturating_add(1);
                        self.popup_rect = Some(rect);
                        self.popup_frame_dims = Some(cur_dims);
                        if self.popup_hits >= POPUP_DEBOUNCE_FRAMES {
                            self.phase = Phase::LockingTarget;
                            self.phase_started_ms = Some(now_ms);
                            self.popup_missing = 0;
                            self.occluded_since_ms = None;
                            self.answers.clear();
                            self.round_records.clear();
                            self.round_index = 0;
                            self.observe_initial_target(
                                frame,
                                rect,
                                now_ms,
                                obs.frame_seq,
                                obs.source,
                                true,
                            );
                        }
                    } else {
                        self.popup_generation = self.popup_generation.saturating_add(1);
                        self.popup_hits = 1;
                        self.popup_rect = Some(rect);
                        self.popup_frame_dims = Some(cur_dims);
                        self.popup_candidate_since_ms = Some(now_ms);
                        self.candidate_slot = None;
                        self.observe_initial_target(
                            frame,
                            rect,
                            now_ms,
                            obs.frame_seq,
                            obs.source,
                            false,
                        );
                    }
                } else {
                    let occluded = self.popup_rect.is_some_and(|prev| {
                        popup_region_visibility(frame, prev) != RegionVisibility::Clear
                    });
                    if occluded
                        && self.popup_candidate_since_ms.is_some_and(|since| {
                            now_ms.saturating_sub(since) < CANDIDATE_MAX_AGE_MS
                        })
                    {
                        return EngineAction::None;
                    }
                    self.popup_hits = 0;
                    self.popup_rect = None;
                    self.popup_candidate_since_ms = None;
                    self.candidate_slot = None;
                }
                EngineAction::None
            }
            Phase::LockingTarget => {
                let rect = match locate_popup(frame) {
                    Some(r) => {
                        self.popup_missing = 0;
                        self.occluded_since_ms = None;
                        self.popup_rect = Some(r);
                        r
                    }
                    None => {
                        let vis = self.popup_rect.map_or(RegionVisibility::Clear, |prev| {
                            popup_region_visibility(frame, prev)
                        });
                        if vis != RegionVisibility::Clear {
                            let since = *self.occluded_since_ms.get_or_insert(now_ms);
                            if now_ms.saturating_sub(since) >= OCCLUDED_TIMEOUT_MS {
                                self.reset_to_waiting_with_reason(Some(
                                    SessionEndReason::OccludedTimeout,
                                ));
                            }
                        } else {
                            self.occluded_since_ms = None;
                            self.popup_missing = self.popup_missing.saturating_add(1);
                            if self.popup_missing >= POPUP_MISSING_RESET_FRAMES {
                                self.reset_to_waiting_with_reason(Some(
                                    SessionEndReason::PopupClosed,
                                ));
                            }
                        }
                        return EngineAction::None;
                    }
                };

                self.observe_initial_target(frame, rect, now_ms, obs.frame_seq, obs.source, true);
                EngineAction::None
            }
            Phase::TrackingShuffle => {
                let rect = match self.popup_rect {
                    Some(r) => r,
                    None => {
                        self.reset_to_waiting();
                        return EngineAction::None;
                    }
                };

                // Verify pending digit click against the live game state before advancing the round.
                if let Some(mut pending) = self.pending_digit {
                    if pending.popup_generation != self.popup_generation
                        || pending.frame_dims != cur_dims
                    {
                        self.reset_to_waiting_with_reason(Some(SessionEndReason::GeometryChanged));
                        return EngineAction::None;
                    }
                    if pending.awaiting_dispatch {
                        self.pending_digit = Some(pending);
                        return EngineAction::None;
                    }
                    let popup_vis = popup_region_visibility(frame, rect);
                    let wells_vis = wells_region_visibility(frame, rect);
                    // A gap can hide a whole disable/re-enable cycle. Neither failed
                    // captures nor repeated frames extend the original choice window.
                    if pending.last_enabled_ms.is_some_and(|last| {
                        now_ms.saturating_sub(last) > MAX_STILL_CONTINUITY_GAP_MS
                    }) {
                        pending.last_enabled_ms = None;
                    }
                    if popup_vis != RegionVisibility::Clear || wells_vis != RegionVisibility::Clear
                    {
                        // Occlusion over popup or any score well interrupts consecutive
                        // well/round-4 confirmation evidence.
                        pending.well_confirm_streak = 0;
                        pending.round4_confirm_streak = 0;
                        pending.round4_confirm_pos = None;
                        if pending.disabled_hits < 2 {
                            pending.disabled_hits = 0;
                        }
                    } else {
                        let state = vision::popup_button_state(frame, rect);
                        let valid_popup = state != vision::ButtonState::Invalid;
                        let index = usize::from(pending.round - 1);
                        let score = valid_popup
                            .then(|| vision::read_score(frame, rect, pending.expected_wells))
                            .flatten();
                        if let Some(digits) = score.filter(|s| s[..index] == self.score[..index]) {
                            if pending.confirmed_digit != digits[index] {
                                pending.well_confirm_streak = 0;
                                pending.confirmed_digit = digits[index];
                            }
                            pending.well_confirm_streak =
                                pending.well_confirm_streak.saturating_add(1);
                        } else {
                            pending.well_confirm_streak = 0;
                        }

                        // Two disabled observations close this choice window. Keep
                        // reading delayed receipts, but never carry the old choice
                        // across a new enabled window with the same score prefix.
                        if !pending.observe_only && pending.last_enabled_ms.is_some() {
                            pending.disabled_hits = if state == vision::ButtonState::DisabledGray {
                                pending.disabled_hits + 1
                            } else {
                                0
                            };
                            if pending.disabled_hits >= 2 {
                                pending.last_enabled_ms = None;
                            } else if state == vision::ButtonState::EnabledCyan
                                && button_region_visibility(frame, rect, pending.slot)
                                    == RegionVisibility::Clear
                            {
                                pending.last_enabled_ms = Some(now_ms);
                            }
                        }

                        let pos = (pending.round == 4 && !valid_popup)
                            .then(|| detect_confirm_button(frame))
                            .flatten()
                            .filter(|&(x, y)| Self::confirm_dispatch_clear(frame, x, y));
                        pending.round4_confirm_streak = match pos {
                            Some(point) if same_confirm(pending.round4_confirm_pos, point) => {
                                pending.round4_confirm_streak.saturating_add(1)
                            }
                            Some(_) => 1,
                            None => 0,
                        };
                        pending.round4_confirm_pos = pos;
                    }

                    let well_verified = pending.well_confirm_streak >= WELL_CONFIRM_FRAMES;
                    let round4_verified = pending.round4_confirm_streak >= WELL_CONFIRM_FRAMES;
                    if well_verified || round4_verified {
                        if well_verified {
                            self.score[usize::from(pending.round - 1)] = pending.confirmed_digit;
                        }
                        let accept = if well_verified && pending.confirmed_digit != pending.slot {
                            // A different accepted digit ends this attempt. Reacquire the marker
                            // rather than replaying an input into the next round.
                            RoundAcceptKind::ExternalAdvance
                        } else if pending.observe_only {
                            RoundAcceptKind::ManualSlotUnverified
                        } else if round4_verified && pending.any_dispatch_succeeded {
                            RoundAcceptKind::ConfirmTransition
                        } else if pending.any_dispatch_succeeded {
                            self.answers.push(pending.slot);
                            RoundAcceptKind::AutoVerified
                        } else {
                            RoundAcceptKind::ExternalAdvance
                        };
                        self.round_records.push(RoundRecord {
                            round: pending.round,
                            predicted_slot: pending.slot,
                            accept,
                        });
                        self.round_index = self.round_index.saturating_add(1);
                        self.pending_digit = None;
                        if self.round_index >= 4 {
                            self.phase = Phase::WaitingConfirm;
                            self.popup_rect = None;
                            self.tracker = None;
                            self.confirm_hits = u8::from(round4_verified);
                            self.confirm_pos = pending.round4_confirm_pos;
                            self.confirm_wait_started_ms = Some(now_ms);
                            self.pending_confirm = None;
                        } else if accept == RoundAcceptKind::ExternalAdvance {
                            // External advance: we cannot assume the external click matched
                            // `pending.slot`, so re-lock on the next round's arrow instead of
                            // blindly cascading `pending.slot`.
                            self.relock_target(now_ms);
                        } else if let Some(tracker) = &mut self.tracker {
                            // Both routes have two matching score readings here.
                            // One transient marker must not override that result.
                            // Mismatches go through the relock branch above.
                            tracker.begin_next_round(frame, rect, pending.confirmed_digit);
                            self.phase_started_ms = Some(now_ms);
                            self.last_tracker_obs_ms = Some(now_ms);
                        }
                        return EngineAction::None;
                    }

                    if pending.observe_only {
                        if popup_vis != RegionVisibility::Clear {
                            pending.popup_absent_streak = 0;
                            let since = *pending.occluded_since_ms.get_or_insert(now_ms);
                            if now_ms.saturating_sub(since) >= OCCLUDED_TIMEOUT_MS {
                                self.reset_to_waiting_with_reason(Some(
                                    SessionEndReason::OccludedTimeout,
                                ));
                                return EngineAction::None;
                            }
                        } else {
                            pending.occluded_since_ms = None;
                            if verify_popup_structure(frame, rect) {
                                pending.popup_absent_streak = 0;
                            } else {
                                pending.popup_absent_streak =
                                    pending.popup_absent_streak.saturating_add(1);
                                if pending.popup_absent_streak >= OBSERVE_POPUP_ABSENT_FRAMES {
                                    self.reset_to_waiting_with_reason(Some(
                                        SessionEndReason::PopupClosed,
                                    ));
                                    return EngineAction::None;
                                }
                            }
                        }
                        if now_ms.saturating_sub(pending.started_at_ms) >= OBSERVE_MANUAL_TIMEOUT_MS
                        {
                            self.reset_to_waiting_with_reason(Some(
                                SessionEndReason::ObserveTimeout,
                            ));
                            return EngineAction::None;
                        }
                        self.pending_digit = Some(pending);
                        return EngineAction::None;
                    }

                    if now_ms.saturating_sub(pending.started_at_ms) >= MAX_DIGIT_PENDING_MS {
                        self.reset_to_waiting_with_reason(Some(
                            SessionEndReason::ClickRetriesExhausted,
                        ));
                        return EngineAction::None;
                    }
                    let retry_due = pending.backoff_until_ms.map_or_else(
                        || {
                            now_ms.saturating_sub(pending.attempt_started_at_ms)
                                >= DIGIT_VERIFY_TIMEOUT_MS
                        },
                        |until| now_ms >= until,
                    );
                    // One unconfirmed receipt is already enough to suppress a retry.
                    if pending.well_confirm_streak == 0 && pending.round4_confirm_streak == 0 {
                        if retry_due && pending.attempts >= MAX_CLICK_RETRIES {
                            self.reset_to_waiting_with_reason(Some(
                                SessionEndReason::ClickRetriesExhausted,
                            ));
                            return EngineAction::None;
                        }
                        if retry_due || pending.last_enabled_ms.is_none() {
                            if self.digit_ready(frame, rect, pending.slot) {
                                if pending.last_enabled_ms.is_none() {
                                    self.relock_target(now_ms);
                                    return EngineAction::None;
                                }
                                pending.occluded_since_ms = None;
                                pending.popup_absent_streak = 0;
                                let (bx, by) = rect.button_center(pending.slot);
                                pending.roi_x = bx;
                                pending.roi_y = by;
                                pending.attempts += 1;
                                pending.awaiting_dispatch = true;
                                pending.attempt_started_at_ms = now_ms;
                                pending.backoff_until_ms = None;
                                self.pending_digit = Some(pending);
                                return EngineAction::ClickDigit {
                                    round: pending.round,
                                    slot: pending.slot,
                                    roi_x: bx,
                                    roi_y: by,
                                };
                            }
                            if popup_vis == RegionVisibility::Clear
                                && wells_vis == RegionVisibility::Clear
                                && !verify_popup_structure(frame, rect)
                            {
                                pending.popup_absent_streak =
                                    pending.popup_absent_streak.saturating_add(1);
                                if pending.popup_absent_streak >= OBSERVE_POPUP_ABSENT_FRAMES {
                                    self.reset_to_waiting_with_reason(Some(
                                        SessionEndReason::PopupClosed,
                                    ));
                                    return EngineAction::None;
                                }
                            } else {
                                pending.popup_absent_streak = 0;
                            }
                        }
                    }
                    self.pending_digit = Some(pending);
                    return EngineAction::None;
                }

                let popup_vis = popup_region_visibility(frame, rect);
                if popup_vis != RegionVisibility::Clear {
                    // Never feed occluded (alpha=0) frames into tracker velocity/stillness/settle.
                    self.popup_missing = 0;
                    if let Some(tracker) = &mut self.tracker {
                        tracker.clear_stillness();
                    }
                    let since = *self.occluded_since_ms.get_or_insert(now_ms);
                    if now_ms.saturating_sub(since) >= OCCLUDED_TIMEOUT_MS {
                        self.reset_to_waiting_with_reason(Some(SessionEndReason::OccludedTimeout));
                    }
                    return EngineAction::None;
                }
                self.occluded_since_ms = None;

                if !verify_popup_structure(frame, rect) {
                    if let Some(tracker) = &mut self.tracker {
                        tracker.clear_stillness();
                    }
                    self.popup_missing = self.popup_missing.saturating_add(1);
                    if self.popup_missing >= TRACKING_POPUP_ABSENT_FRAMES {
                        if self.round_index >= 4 {
                            self.phase = Phase::WaitingConfirm;
                            self.confirm_hits = 0;
                            self.confirm_wait_started_ms = Some(now_ms);
                        } else {
                            self.reset_to_waiting_with_reason(Some(SessionEndReason::PopupClosed));
                        }
                    }
                    return EngineAction::None;
                }
                self.popup_missing = 0;

                let Some(tracker) = &mut self.tracker else {
                    self.reset_to_waiting();
                    return EngineAction::None;
                };

                let gap = self
                    .last_tracker_obs_ms
                    .map_or(0, |prev| now_ms.saturating_sub(prev));
                let motion_dt_ms = gap.clamp(8, 120) as u32;
                let still_dt_ms = if gap == 0 || gap > MAX_STILL_CONTINUITY_GAP_MS {
                    // The backlit fit needs a continuous segment. A long gap
                    // could hide an entire swap and invalidate the permutation.
                    if gap > MAX_STILL_CONTINUITY_GAP_MS && tracker.uses_spotlight() {
                        self.relock_target(now_ms);
                        return EngineAction::None;
                    }
                    tracker.clear_stillness();
                    0
                } else {
                    (gap as u32).min(motion_dt_ms)
                };
                self.last_tracker_obs_ms = Some(now_ms);

                match tracker.update_with_still_dt(frame, rect, motion_dt_ms, still_dt_ms) {
                    TrackEvent::WaitingMotion | TrackEvent::Moving { .. } => EngineAction::None,
                    TrackEvent::Settled { target_slot, .. } => {
                        if !self.digit_ready(frame, rect, target_slot) {
                            return EngineAction::None;
                        }
                        let round = self.round_index + 1;
                        let (bx, by) = rect.button_center(target_slot);
                        let expected_wells = round;
                        self.pending_digit = Some(PendingDigitClick {
                            round,
                            slot: target_slot,
                            popup_generation: self.popup_generation,
                            frame_dims: cur_dims,
                            roi_x: bx,
                            roi_y: by,
                            expected_wells,
                            attempts: 1,
                            awaiting_dispatch: true,
                            observe_only: false,
                            any_dispatch_succeeded: false,
                            last_dispatch_ok: None,
                            started_at_ms: now_ms,
                            attempt_started_at_ms: now_ms,
                            backoff_until_ms: None,
                            disabled_hits: 0,
                            last_enabled_ms: Some(now_ms),
                            confirmed_digit: 0,
                            well_confirm_streak: 0,
                            round4_confirm_streak: 0,
                            round4_confirm_pos: None,
                            popup_absent_streak: 0,
                            occluded_since_ms: None,
                        });
                        EngineAction::ClickDigit {
                            round,
                            slot: target_slot,
                            roi_x: bx,
                            roi_y: by,
                        }
                    }
                }
            }
            Phase::WaitingConfirm => {
                let wait_started = *self.confirm_wait_started_ms.get_or_insert(now_ms);
                if self.pending_confirm.is_none()
                    && now_ms.saturating_sub(wait_started) >= CONFIRM_WAIT_TIMEOUT_MS
                {
                    self.reset_to_waiting_with_reason(Some(SessionEndReason::ConfirmTimeout));
                    return EngineAction::None;
                }
                if let Some(mut pending) = self.pending_confirm {
                    if pending.popup_generation != self.popup_generation
                        || pending.frame_dims != cur_dims
                    {
                        self.reset_to_waiting_with_reason(Some(SessionEndReason::GeometryChanged));
                        return EngineAction::None;
                    }
                    if pending.awaiting_dispatch {
                        self.pending_confirm = Some(pending);
                        return EngineAction::None;
                    }
                    let (total_timeout_ms, timeout_reason) = if pending.observe_only {
                        (OBSERVE_MANUAL_TIMEOUT_MS, SessionEndReason::ObserveTimeout)
                    } else {
                        (CONFIRM_WAIT_TIMEOUT_MS, SessionEndReason::ConfirmTimeout)
                    };
                    if let Some((cx, cy)) = detect_confirm_button(frame) {
                        pending.vanish_streak = 0;
                        let clear = Self::confirm_dispatch_clear(frame, cx, cy);
                        if !clear {
                            pending.retry_confirm_hits = 0;
                            pending.retry_confirm_pos = None;
                            let since = *pending.occluded_since_ms.get_or_insert(now_ms);
                            if now_ms.saturating_sub(since) >= OCCLUDED_TIMEOUT_MS {
                                self.reset_to_waiting_with_reason(Some(
                                    SessionEndReason::OccludedTimeout,
                                ));
                                return EngineAction::None;
                            }
                        } else {
                            pending.occluded_since_ms = None;
                        }
                        if now_ms.saturating_sub(pending.started_at_ms) >= total_timeout_ms {
                            self.reset_to_waiting_with_reason(Some(timeout_reason));
                            return EngineAction::None;
                        }
                        if pending.observe_only {
                            pending.roi_x = cx;
                            pending.roi_y = cy;
                            self.pending_confirm = Some(pending);
                            return EngineAction::None;
                        }
                        if clear {
                            let pos_consistent = same_confirm(pending.retry_confirm_pos, (cx, cy));
                            pending.retry_confirm_hits = if pos_consistent {
                                pending.retry_confirm_hits.saturating_add(1)
                            } else {
                                1
                            };
                            pending.retry_confirm_pos = Some((cx, cy));
                            pending.roi_x = cx;
                            pending.roi_y = cy;
                        }
                        let retry_ready = clear && pending.retry_confirm_hits >= 2;
                        if let Some(backoff_until) = pending.backoff_until_ms {
                            if now_ms >= backoff_until && retry_ready {
                                pending.attempts = pending.attempts.saturating_add(1);
                                pending.awaiting_dispatch = true;
                                pending.attempt_started_at_ms = now_ms;
                                pending.backoff_until_ms = None;
                                pending.retry_confirm_hits = 0;
                                self.pending_confirm = Some(pending);
                                return EngineAction::ClickConfirm {
                                    roi_x: cx,
                                    roi_y: cy,
                                };
                            }
                            self.pending_confirm = Some(pending);
                            return EngineAction::None;
                        }

                        if now_ms.saturating_sub(pending.attempt_started_at_ms)
                            >= CONFIRM_VERIFY_TIMEOUT_MS
                        {
                            if pending.attempts < MAX_CLICK_RETRIES {
                                if retry_ready {
                                    pending.attempts = pending.attempts.saturating_add(1);
                                    pending.awaiting_dispatch = true;
                                    pending.attempt_started_at_ms = now_ms;
                                    pending.retry_confirm_hits = 0;
                                    self.pending_confirm = Some(pending);
                                    return EngineAction::ClickConfirm {
                                        roi_x: cx,
                                        roi_y: cy,
                                    };
                                }
                                self.pending_confirm = Some(pending);
                                return EngineAction::None;
                            }
                            self.reset_to_waiting_with_reason(Some(
                                SessionEndReason::ClickRetriesExhausted,
                            ));
                            return EngineAction::None;
                        }
                        self.pending_confirm = Some(pending);
                        return EngineAction::None;
                    } else {
                        pending.retry_confirm_hits = 0;
                        pending.retry_confirm_pos = None;
                        // Distinguish clear absence from occlusion: check BOTH the confirm band
                        // and the last known confirm button center so occluding only the button
                        // never counts as dialog dismissal.
                        if !Self::confirm_dispatch_clear(frame, pending.roi_x, pending.roi_y) {
                            pending.vanish_streak = 0;
                            let since = *pending.occluded_since_ms.get_or_insert(now_ms);
                            if now_ms.saturating_sub(since) >= OCCLUDED_TIMEOUT_MS {
                                self.reset_to_waiting_with_reason(Some(
                                    SessionEndReason::OccludedTimeout,
                                ));
                                return EngineAction::None;
                            }
                            if now_ms.saturating_sub(pending.started_at_ms) >= total_timeout_ms {
                                self.reset_to_waiting_with_reason(Some(timeout_reason));
                                return EngineAction::None;
                            }
                            self.pending_confirm = Some(pending);
                            return EngineAction::None;
                        }
                        pending.occluded_since_ms = None;
                        // Confirm button is no longer visible: never blind-click on a disappearing frame.
                        pending.vanish_streak = pending.vanish_streak.saturating_add(1);
                        if pending.vanish_streak >= CONFIRM_VANISH_FRAMES {
                            if pending.observe_only {
                                self.observed_completions =
                                    self.observed_completions.saturating_add(1);
                                self.reset_to_waiting_with_reason(Some(
                                    SessionEndReason::ObserveCompleted,
                                ));
                            } else if pending.any_dispatch_succeeded {
                                let all_rounds_auto = self.round_records.len() == 4
                                    && self.round_records.iter().enumerate().all(|(i, r)| {
                                        usize::from(r.round) == i + 1
                                            && r.accept == RoundAcceptKind::AutoVerified
                                    });
                                if all_rounds_auto {
                                    self.completed_runs = self.completed_runs.saturating_add(1);
                                    self.reset_to_waiting_with_reason(Some(
                                        SessionEndReason::ConfirmCompleted,
                                    ));
                                } else {
                                    // Mixed manual/external + auto-confirm run: do not count
                                    // as a full-auto completed run.
                                    self.observed_completions =
                                        self.observed_completions.saturating_add(1);
                                    self.reset_to_waiting_with_reason(Some(
                                        SessionEndReason::ObserveCompleted,
                                    ));
                                }
                            } else {
                                // No click attempt actually succeeded before the dialog disappeared:
                                // never count an unclicked dismissal as an auto-completed run.
                                self.reset_to_waiting_with_reason(Some(
                                    SessionEndReason::ConfirmDismissedWithoutClick,
                                ));
                            }
                            return EngineAction::None;
                        }
                        if now_ms.saturating_sub(pending.started_at_ms) >= total_timeout_ms {
                            self.reset_to_waiting_with_reason(Some(timeout_reason));
                            return EngineAction::None;
                        }
                        self.pending_confirm = Some(pending);
                        return EngineAction::None;
                    }
                }

                if let Some((cx, cy)) = detect_confirm_button(frame) {
                    if !Self::confirm_dispatch_clear(frame, cx, cy) {
                        self.confirm_hits = 0;
                        self.confirm_pos = None;
                        return EngineAction::None;
                    }
                    let pos_consistent = same_confirm(self.confirm_pos, (cx, cy));
                    self.confirm_hits = if pos_consistent {
                        self.confirm_hits.saturating_add(1)
                    } else {
                        1
                    };
                    self.confirm_pos = Some((cx, cy));
                    if self.confirm_hits >= 2 {
                        let pos = self.confirm_pos.unwrap_or((cx, cy));
                        self.pending_confirm = Some(PendingConfirmClick {
                            popup_generation: self.popup_generation,
                            frame_dims: cur_dims,
                            roi_x: pos.0,
                            roi_y: pos.1,
                            attempts: 1,
                            awaiting_dispatch: true,
                            observe_only: false,
                            any_dispatch_succeeded: false,
                            last_dispatch_ok: None,
                            started_at_ms: now_ms,
                            attempt_started_at_ms: now_ms,
                            backoff_until_ms: None,
                            retry_confirm_hits: 0,
                            retry_confirm_pos: Some(pos),
                            vanish_streak: 0,
                            occluded_since_ms: None,
                        });
                        return EngineAction::ClickConfirm {
                            roi_x: pos.0,
                            roi_y: pos.1,
                        };
                    }
                } else {
                    self.confirm_hits = 0;
                    self.confirm_pos = None;
                }
                EngineAction::None
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct Snapshot {
    pub phase: Phase,
    pub message: String,
    pub frames: u64,
    pub changed_frames: u64,
    pub unchanged_frames: u64,
    pub capture_failures: u64,
    pub fps: f32,
    pub changed_fps: f32,
    pub last_capture_ms: f32,
    pub last_proc_ms: f32,
    pub popup_visible: bool,
    pub target_slot: Option<u8>,
    pub initial_cue: Option<&'static str>,
    pub score: [u8; 4],
    pub completed_runs: u32,
    pub logs: Arc<VecDeque<String>>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            message: "等待绑定游戏窗口 · 绑定后自动开启蘑菇识别与轨迹记录（默认不自动点击）".into(),
            frames: 0,
            changed_frames: 0,
            unchanged_frames: 0,
            capture_failures: 0,
            fps: 0.0,
            changed_fps: 0.0,
            last_capture_ms: 0.0,
            last_proc_ms: 0.0,
            popup_visible: false,
            target_slot: None,
            initial_cue: None,
            score: [0; 4],
            completed_runs: 0,
            logs: Arc::new(VecDeque::with_capacity(MAX_LOGS)),
        }
    }
}

impl Snapshot {
    fn capture_failed(&mut self, engine: &MushroomEngine, message: String) -> u64 {
        self.capture_failures = self.capture_failures.saturating_add(1);
        self.phase = engine.phase();
        self.popup_visible = engine.popup_visible();
        self.target_slot = engine.target_slot();
        self.initial_cue = engine.initial_cue();
        self.score = engine.score;
        self.completed_runs = engine.completed_runs();
        self.fps = 0.0;
        self.changed_fps = 0.0;
        self.message = message;
        self.capture_failures
    }

    fn push_log(&mut self, msg: impl Into<String>) {
        let logs = Arc::make_mut(&mut self.logs);
        if logs.len() >= MAX_LOGS {
            logs.pop_front();
        }
        logs.push_back(msg.into());
    }
}

// Drain each end once, even on the failure path where no frame is published.
fn publish_session_end(engine: &mut MushroomEngine) -> Option<SessionEndReason> {
    let reason = engine.last_end_reason()?;
    engine.last_end_reason = None;
    crate::logging::navigation(
        "mushroom",
        &format!(
            "event=session_end reason={reason:?} completed_runs={} observed_completions={}",
            engine.completed_runs(),
            engine.observed_completions
        ),
    );
    Some(reason)
}

#[derive(Clone, Copy)]
struct WorkerConfig {
    auto_monitor: bool,
    auto_click: bool,
    auto_confirm: bool,
    click_mode: ClickMode,
}

pub(crate) struct Panel {
    binding: Arc<WindowBinding>,
    output: Arc<OutputGate>,
    generation: u64,
    state: Arc<Mutex<Snapshot>>,
    config: Arc<Mutex<WorkerConfig>>,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Panel {
    pub(crate) fn new(binding: Arc<WindowBinding>, output: Arc<OutputGate>) -> Self {
        let mut panel = Self {
            binding,
            output,
            generation: u64::MAX,
            state: Arc::new(Mutex::new(Snapshot::default())),
            config: Arc::new(Mutex::new(WorkerConfig {
                auto_monitor: true,
                auto_click: false,
                auto_confirm: false,
                click_mode: ClickMode::Auto,
            })),
            cancel: Arc::new(AtomicBool::new(false)),
            worker: None,
        };
        panel.sync_binding();
        panel
    }

    /// Automatically start observation-only mushroom monitoring whenever a target window is bound
    /// (or rebound), mirroring the navigation tab's startup behavior. If the user manually stops
    /// monitoring for the current binding generation, it stays stopped until re-enabled or rebound.
    pub(crate) fn sync_binding(&mut self) {
        let current = self.binding.generation();
        if self.generation == current {
            return;
        }
        if self.running() {
            // Do not consume the new generation while the old worker drains.
            self.stop();
            return;
        }
        self.generation = current;
        let auto_monitor = self.config.lock().auto_monitor;
        if auto_monitor && self.binding.snapshot().is_some() {
            self.start();
        }
    }

    pub(crate) fn rebinding(&self) -> bool {
        self.generation != self.binding.generation()
    }

    pub(crate) fn running(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| !w.is_finished())
    }

    pub(crate) fn status(&self) -> String {
        self.state.lock().message.clone()
    }

    pub(crate) fn toggle(&mut self) {
        if self.running() {
            self.stop();
        } else {
            self.start();
        }
    }

    pub(crate) fn stop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = &self.worker {
            worker.thread().unpark();
        }
    }

    pub(crate) fn shutdown(&mut self) {
        self.stop();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }

    fn start(&mut self) {
        if self.running() {
            return;
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let Some(snapshot) = self
            .binding
            .snapshot()
            .filter(|s| self.binding.is_current(s))
        else {
            let mut st = self.state.lock();
            st.message = "请先在顶部绑定目标游戏窗口".into();
            return;
        };

        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        let state = self.state.clone();
        let config = self.config.clone();
        let binding = self.binding.clone();
        let output = self.output.clone();
        {
            let mut st = state.lock();
            st.phase = Phase::WaitingPopup;
            st.message = "正在监控中央区域 · 等待菲欧娜蘑菇弹窗出现".into();
            st.frames = 0;
            st.changed_frames = 0;
            st.unchanged_frames = 0;
            st.capture_failures = 0;
            st.completed_runs = 0;
            st.fps = 0.0;
            st.changed_fps = 0.0;
            st.last_capture_ms = 0.0;
            st.last_proc_ms = 0.0;
            st.score = [0; 4];
            st.target_slot = None;
            st.popup_visible = false;
            st.initial_cue = None;
            st.push_log("已开启蘑菇识别监控");
        }

        let worker = thread::Builder::new()
            .name("mushroom-tracker".into())
            .spawn(move || {
                let start_cfg = *config.lock();
                let start_region = central_region(snapshot.target())
                    .map(|(r, _)| r)
                    .unwrap_or([0, 0, 0, 0]);
                crate::logging::log_event(
                    "mushroom",
                    &format!(
                        "event=monitor_start region=[{},{},{},{}] auto_click={} auto_confirm={} click_mode={:?}",
                        start_region[0],
                        start_region[1],
                        start_region[2],
                        start_region[3],
                        start_cfg.auto_click,
                        start_cfg.auto_confirm,
                        start_cfg.click_mode,
                    ),
                );
                let mut engine = MushroomEngine::new();
                let monitor_start = Instant::now();
                let mut next_live_seq: u64 = 1u64 << 62;
                let mut idle_unchanged_skips: u32 = 0;
                let mut last_warmup_probe_at: Option<Instant> = None;
                let mut fps_window_start = Instant::now();
                let mut fps_frames = 0u32;
                let mut fps_changed_frames = 0u32;
                let mut current_fps = 0.0f32;
                let mut current_changed_fps = 0.0f32;
                let mut central_buffer = None;
                let mut warmup_buffer = None;
                let mut previous_frame = FrameChangeDetector::default();
                let mut last_phase = engine.phase();
                let mut last_slot = engine.target_slot();
                let mut last_records_len = 0usize;
                let mut last_completed_runs = 0u32;
                let mut logged_frames = 0u64;
                let mut capture_err_count = 0u64;
                let mut last_direction = "静止";
                let mut last_motion_active = false;
                let mut round_path: Vec<String> = Vec::new();
                let mut motion_sample_tick = 0u32;
                let mut published = None;
                let mut last_publish = Instant::now();
                let mut changed_count = 0u64;

                while !cancel.load(Ordering::Acquire) && binding.is_current(&snapshot) {
                    let loop_start = Instant::now();
                    let Some((region, captured_client_size)) = central_region(snapshot.target()) else {
                        let fail_now_ms = monitor_start.elapsed().as_millis() as u64;
                        engine.report_capture_failure(fail_now_ms);
                        publish_session_end(&mut engine);
                        capture_err_count = state.lock().capture_failed(
                            &engine, "客户区暂不可用 · 等待恢复".to_owned()
                        );
                        thread::park_timeout(Duration::from_millis(120));
                        continue;
                    };
                    let capture_start = Instant::now();
                    let idle_watch = engine.uses_idle_shared_frame();
                    let captured = match capture_central_roi_for_mode(
                        snapshot.target(),
                        region,
                        idle_watch.then_some(captured_client_size),
                        &mut next_live_seq,
                        &mut central_buffer,
                    ) {
                        Ok(f) => f,
                        Err(err) => {
                            let fail_now_ms = monitor_start.elapsed().as_millis() as u64;
                            engine.report_capture_failure(fail_now_ms);
                            publish_session_end(&mut engine);
                            capture_err_count = state.lock().capture_failed(
                                &engine, format!("中央区域截图失败 · {err:#}")
                            );
                            if capture_err_count <= 5 || capture_err_count % 25 == 0 {
                                crate::logging::log_event(
                                    "mushroom",
                                    &format!(
                                        "event=capture_failed count={capture_err_count} region=[{},{},{},{}] err={err:#}",
                                        region[0], region[1], region[2], region[3]
                                    ),
                                );
                            }
                            thread::park_timeout(Duration::from_millis(120));
                            continue;
                        }
                    };
                    let capture_ms = capture_start.elapsed().as_secs_f32() * 1000.0;

                    let frame_changed = captured.changed(&mut previous_frame, region);

                    // Independent low-frequency bottom-right warmup probe: samples the actual
                    // bottom-right corner of the client area (outside central_region) from the
                    // shared full-client frame or a small-ROI fallback, regardless of skip_idle_scan.
                    if engine.uses_idle_shared_frame()
                        && last_warmup_probe_at
                            .is_none_or(|t| t.elapsed() >= WARMUP_PROBE_INTERVAL)
                    {
                        last_warmup_probe_at = Some(Instant::now());
                        if let Some(br_region) = bottom_right_warmup_region(captured_client_size) {
                            if let CapturedCentralFrame::Shared(shared) = &captured {
                                let detected = vision::detect_countdown_warmup_in_rect(&shared.image, br_region);
                                engine.observe_warmup_signal(detected, monitor_start.elapsed().as_millis() as u64);
                                warmup_buffer = None;
                            } else if let Some(patch) =
                                capture_warmup_patch(snapshot.target(), br_region, &mut warmup_buffer)
                            {
                                let probe_now_ms =
                                    monitor_start.elapsed().as_millis() as u64;
                                engine.observe_warmup_patch(&patch, probe_now_ms);
                                warmup_buffer = Some(patch);
                            }
                        }
                    }

                    let proc_start = Instant::now();
                    // While waiting for a popup on a completely static frame with no prior hits,
                    // skip redundant popup localization most ticks, but still force periodic full
                    // scans in case a localized change fell between sparse hash grid samples.
                    let skip_idle_scan = engine.uses_idle_shared_frame()
                        && !frame_changed
                        && idle_unchanged_skips < IDLE_FULL_SCAN_EVERY;
                    idle_unchanged_skips = if skip_idle_scan { idle_unchanged_skips + 1 } else { 0 };
                    let action = captured.analyse(
                        &mut engine, region, monitor_start, &mut central_buffer, skip_idle_scan
                    );
                    if !engine.uses_idle_shared_frame() {
                        warmup_buffer = None;
                    }
                    let proc_ms = proc_start.elapsed().as_secs_f32() * 1000.0;

                    fps_frames += 1;
                    if frame_changed {
                        fps_changed_frames += 1;
                    }
                    let fps_elapsed = fps_window_start.elapsed().as_secs_f32();
                    if fps_elapsed >= 0.5 {
                        current_fps = fps_frames as f32 / fps_elapsed;
                        current_changed_fps = fps_changed_frames as f32 / fps_elapsed;
                        fps_frames = 0;
                        fps_changed_frames = 0;
                        fps_window_start = Instant::now();
                    }

                    // A segment may first resolve on the dispatch frame. Include
                    // it before the round summary is emitted and cleared.
                    let backlit = engine.tracker.as_ref().is_some_and(MushroomTracker::uses_spotlight);
                    if let Some(segment) = engine.tracker.as_mut().and_then(MushroomTracker::take_slot_segment) {
                        let dir = segment.direction();
                        crate::logging::navigation(
                            "mushroom",
                            &format!(
                                "event=track_segment round={} frame={logged_frames} from={} to={} dir={dir} slots={:?} samples={} span_ms={} quality={:.3} margin={:.3} trusted={}",
                                engine.round_index + 1, segment.from, segment.to, segment.slots,
                                segment.samples, segment.span_ms, segment.quality, segment.margin, segment.trusted
                            ),
                        );
                        if segment.trusted && round_path.len() < 128 {
                            round_path.push(format!("{}{}{}", segment.from, dir, segment.to));
                        }
                    }
                    let cfg = *config.lock();
                    match action {
                        EngineAction::ClickDigit {
                            round,
                            slot,
                            roi_x,
                            roi_y,
                        } => {
                            let client_x = (region[0] + roi_x) as i32;
                            let client_y = (region[1] + roi_y) as i32;
                            crate::logging::navigation(
                                "mushroom",
                                &format!(
                                    "event=round_settled round={round} slot={slot} gen={} roi=({roi_x},{roi_y}) client=({client_x},{client_y}) auto_click={} rect={:?}",
                                    engine.popup_generation(),
                                    cfg.auto_click,
                                    engine.popup_rect()
                                ),
                            );
                            if cfg.auto_click {
                                let res = send_click(
                                    &binding,
                                    &snapshot,
                                    &output,
                                    captured_client_size,
                                    capture_start,
                                    client_x,
                                    client_y,
                                    cfg.click_mode,
                                    &cancel,
                                );
                                let (outcome, err_text) = match &res {
                                    Ok(()) => (ClickDispatchOutcome::Sent, "none".to_owned()),
                                    Err((o, e)) => (*o, format!("{e:#}")),
                                };
                                engine.report_click_outcome(outcome);
                                crate::logging::navigation(
                                    "mushroom",
                                    &format!(
                                        "event=digit_click_result round={round} slot={slot} outcome={outcome:?} err={err_text}"
                                    ),
                                );
                                let mut st = state.lock();
                                match res {
                                    Ok(()) => st.push_log(format!(
                                        "第 {round} 轮停稳 -> 已点击数字 {slot} ({client_x}, {client_y})，等待数字格确认"
                                    )),
                                    Err((ClickDispatchOutcome::NotDispatched, err)) => {
                                        st.push_log(format!(
                                            "第 {round} 轮数字 {slot} 暂缓派发(将重验): {err:#}"
                                        ))
                                    }
                                    Err((
                                        ClickDispatchOutcome::MaybeDispatched
                                        | ClickDispatchOutcome::Sent,
                                        err,
                                    )) => st.push_log(format!(
                                        "第 {round} 轮点击数字 {slot} 失败(将重试): {err:#}"
                                    )),
                                }
                            } else {
                                engine.report_observe_only();
                                let path_text = if round_path.is_empty() {
                                    format!("槽位{slot}")
                                } else {
                                    round_path.join(" -> ")
                                };
                                state.lock().push_log(format!(
                                    "第 {round} 轮停稳 -> 结果: {slot} 建议点击({client_x},{client_y}) 轨迹:[{path_text}] [仅记录]"
                                ));
                            }
                            crate::logging::navigation(
                                "mushroom",
                                &format!(
                                    "event=round_trajectory round={round} final_slot={slot} path={}",
                                    if round_path.is_empty() {
                                        format!("slot{slot}")
                                    } else {
                                        round_path.join("->")
                                    }
                                ),
                            );
                            round_path.clear();
                            last_direction = "静止";
                            last_motion_active = false;
                            motion_sample_tick = 0;
                        }
                        EngineAction::ClickConfirm { roi_x, roi_y } => {
                            let client_x = (region[0] + roi_x) as i32;
                            let client_y = (region[1] + roi_y) as i32;
                            crate::logging::navigation(
                                "mushroom",
                                &format!(
                                    "event=confirm_detected roi=({roi_x},{roi_y}) client=({client_x},{client_y}) auto_confirm={} answers={:?}",
                                    cfg.auto_confirm,
                                    engine.answers()
                                ),
                            );
                            if cfg.auto_confirm {
                                let res = send_click(
                                    &binding,
                                    &snapshot,
                                    &output,
                                    captured_client_size,
                                    capture_start,
                                    client_x,
                                    client_y,
                                    cfg.click_mode,
                                    &cancel,
                                );
                                let (outcome, err_text) = match &res {
                                    Ok(()) => (ClickDispatchOutcome::Sent, "none".to_owned()),
                                    Err((o, e)) => (*o, format!("{e:#}")),
                                };
                                engine.report_click_outcome(outcome);
                                crate::logging::navigation(
                                    "mushroom",
                                    &format!(
                                        "event=confirm_click_result outcome={outcome:?} err={err_text}"
                                    ),
                                );
                                let mut st = state.lock();
                                match res {
                                    Ok(()) => st.push_log(format!(
                                        "完成 4 轮 -> 已点击确认框 ({client_x}, {client_y})，等待弹窗消失确认"
                                    )),
                                    Err((ClickDispatchOutcome::NotDispatched, err)) => {
                                        st.push_log(format!("确认框点击暂缓(将重验): {err:#}"))
                                    }
                                    Err((
                                        ClickDispatchOutcome::MaybeDispatched
                                        | ClickDispatchOutcome::Sent,
                                        err,
                                    )) => {
                                        st.push_log(format!("点击确认框失败(将重试): {err:#}"))
                                    }
                                }
                            } else {
                                engine.report_observe_only();
                                state.lock().push_log(format!(
                                    "检测到完成确认框 ({client_x},{client_y}) [仅记录模式]"
                                ));
                            }
                        }
                        EngineAction::None => {}
                    }

                    let cur_end_reason = publish_session_end(&mut engine);
                    let cur_phase = engine.phase();
                    let cur_slot = engine.target_slot();
                    let cur_answers = engine.answers();
                    let cur_records = engine.round_records();
                    let cur_completed = engine.completed_runs();
                    if cur_phase != last_phase {
                        if cur_phase != Phase::TrackingShuffle {
                            round_path.clear();
                            last_direction = "静止";
                            last_motion_active = false;
                            motion_sample_tick = 0;
                        } else if let Some(s) = cur_slot {
                            round_path.clear();
                            round_path.push(format!("初{s}"));
                        }
                        let rect_desc = engine
                            .popup_rect()
                            .map(|r| {
                                format!(
                                    "({},{},{}x{},aspect={:.3})",
                                    r.x,
                                    r.y,
                                    r.w,
                                    r.h,
                                    r.w as f32 / r.h.max(1) as f32
                                )
                            })
                            .unwrap_or_else(|| "none".into());
                        crate::logging::navigation(
                            "mushroom",
                            &format!(
                                "event=phase_change from={last_phase:?} to={cur_phase:?} rect={rect_desc} cue={:?} slot={cur_slot:?} answers={cur_answers:?} records={cur_records:?} end_reason={cur_end_reason:?} capture_ms={capture_ms:.2} proc_ms={proc_ms:.2}",
                                engine.initial_cue(),
                            ),
                        );
                        last_phase = cur_phase;
                    }
                    if cur_slot != last_slot {
                        crate::logging::navigation(
                            "mushroom",
                            &format!(
                                "event=target_slot_change phase={cur_phase:?} from={last_slot:?} to={cur_slot:?} cue={:?}",
                                engine.initial_cue()
                            ),
                        );
                        if cur_phase == Phase::TrackingShuffle && !backlit {
                            if let Some(s) = cur_slot {
                                let step_tag = format!("槽{s}");
                                if round_path.last().map(String::as_str) != Some(step_tag.as_str()) {
                                    if round_path.len() < 128 { round_path.push(step_tag); }
                                }
                            }
                        }
                        last_slot = cur_slot;
                    }
                    if cur_phase == Phase::TrackingShuffle && !backlit && engine.pending_digit.is_none() {
                        if let Some((slot, dir, t, all, in_motion, round_frames)) =
                            engine.target_motion_detail()
                        {
                            if in_motion != last_motion_active {
                                crate::logging::navigation(
                                    "mushroom",
                                    &format!(
                                        "event={} round={} frame={} slot={} pos=({:.1},{:.1})",
                                        if in_motion { "shuffle_motion_start" } else { "shuffle_motion_pause" },
                                        engine.round_index + 1,
                                        round_frames,
                                        slot,
                                        t.x,
                                        t.y
                                    ),
                                );
                                last_motion_active = in_motion;
                            }
                            if in_motion {
                                motion_sample_tick = motion_sample_tick.saturating_add(1);
                                let dir_changed = dir != last_direction && dir != "静止";
                                if dir_changed {
                                    let tag = format!("{dir}@槽{slot}");
                                    if round_path.last().map(String::as_str) != Some(tag.as_str()) {
                                        if round_path.len() < 128 { round_path.push(tag); }
                                    }
                                    last_direction = dir;
                                }
                                if motion_sample_tick == 1 || motion_sample_tick % 8 == 0 {
                                    crate::logging::navigation(
                                        "mushroom",
                                        &format!(
                                            "event=track_step round={} frame={} slot={} dir={} target=({:.1},{:.1},v={:.2},{:.2},occ={}ms) all=[({:.1},{:.1}),({:.1},{:.1}),({:.1},{:.1}),({:.1},{:.1})]",
                                            engine.round_index + 1,
                                            round_frames,
                                            slot,
                                            dir,
                                            t.x,
                                            t.y,
                                            t.vx,
                                            t.vy,
                                            t.occluded_ms,
                                            all[0].x, all[0].y,
                                            all[1].x, all[1].y,
                                            all[2].x, all[2].y,
                                            all[3].x, all[3].y,
                                        ),
                                    );
                                }
                            }
                        }
                    }
                    if cur_records.len() > last_records_len {
                        crate::logging::navigation(
                            "mushroom",
                            &format!(
                                "event=round_advanced score={:?} verified_answers={cur_answers:?} records={cur_records:?}", engine.score
                            ),
                        );
                        if cur_phase == Phase::TrackingShuffle {
                            if let Some(s) = cur_slot {
                                round_path.clear();
                                round_path.push(format!("初{s}"));
                            }
                        }
                    }
                    last_records_len = cur_records.len();
                    if cur_completed != last_completed_runs {
                        crate::logging::log_event(
                            "mushroom",
                            &format!("event=closed_loop_completed completed_runs={cur_completed}"),
                        );
                        last_completed_runs = cur_completed;
                    }
                    logged_frames = logged_frames.saturating_add(1);
                    if logged_frames % 120 == 0 {
                        crate::logging::log_event(
                            "mushroom",
                            &format!(
                                "event=telemetry frames={logged_frames} phase={cur_phase:?} fps={current_fps:.1} changed_fps={current_changed_fps:.1} capture_ms={capture_ms:.2} proc_ms={proc_ms:.2} capture_failures={capture_err_count}"
                            ),
                        );
                    }

                    changed_count += u64::from(frame_changed);
                    let current = (cur_phase, cur_slot, engine.score, cur_records.len(), cur_completed,
                        engine.popup_visible(), capture_err_count);
                    if published != Some(current) || last_publish.elapsed() >= Duration::from_millis(120) {
                        let mut st = state.lock();
                        st.frames = logged_frames;
                        st.changed_frames = changed_count;
                        st.unchanged_frames = logged_frames - changed_count;
                        st.phase = engine.phase();
                        st.fps = current_fps;
                        st.changed_fps = current_changed_fps;
                        st.last_capture_ms = capture_ms;
                        st.last_proc_ms = proc_ms;
                        st.popup_visible = engine.popup_visible();
                        st.target_slot = engine.target_slot();
                        st.initial_cue = engine.initial_cue();
                        if published != Some(current) {
                            st.score = engine.score;
                            st.completed_runs = cur_completed;
                            st.message = phase_message(cur_phase, cur_slot, engine.round_index as usize);
                            published = Some(current);
                        }
                        last_publish = Instant::now();
                    }

                    let target_poll = engine.recommended_poll();
                    let spent = loop_start.elapsed();
                    if let Some(rem) = target_poll.checked_sub(spent) {
                        thread::park_timeout(rem);
                    }
                }

                let mut st = state.lock();
                st.phase = Phase::Idle;
                st.frames = logged_frames;
                st.changed_frames = changed_count;
                st.unchanged_frames = logged_frames - changed_count;
                st.popup_visible = false;
                st.target_slot = None;
                st.initial_cue = None;
                let stop_msg = if cancel.load(Ordering::Acquire) {
                    "蘑菇识别监控已停止".to_owned()
                } else {
                    "绑定窗口已变化 · 蘑菇识别自动停止".to_owned()
                };
                crate::logging::log_event(
                    "mushroom",
                    &format!(
                        "event=monitor_stop reason={} frames={logged_frames} capture_failures={capture_err_count} completed_runs={last_completed_runs}",
                        if cancel.load(Ordering::Acquire) { "user_stop" } else { "binding_changed" }
                    ),
                );
                st.message = stop_msg.clone();
                st.push_log(stop_msg);
            });
        match worker {
            Ok(worker) => self.worker = Some(worker),
            Err(err) => {
                let message = format!("无法启动蘑菇监控线程 · {err}");
                let mut st = self.state.lock();
                st.phase = Phase::Idle;
                st.popup_visible = false;
                st.target_slot = None;
                st.initial_cue = None;
                st.message = message.clone();
                st.push_log(message);
                self.worker = None;
            }
        }
    }

    pub(crate) fn show(&mut self, ctx: &egui::Context) {
        let running = self.running();
        let snap = self.state.lock().clone();
        let mut cfg = *self.config.lock();
        let actions = ui::show_panel(
            ctx,
            running,
            &snap,
            &mut cfg.auto_monitor,
            &mut cfg.auto_click,
            &mut cfg.auto_confirm,
            &mut cfg.click_mode,
        );
        *self.config.lock() = cfg;
        if actions.toggle {
            self.toggle();
        }
        if actions.clear_log {
            Arc::make_mut(&mut self.state.lock().logs).clear();
        }
    }
}

fn phase_message(phase: Phase, slot: Option<u8>, done_rounds: usize) -> String {
    match phase {
        Phase::Idle => "待机 · 开启监控后将自动检测中央蘑菇弹窗并追踪点击".into(),
        Phase::WaitingPopup => "监控中央区域中 · 等待菲欧娜蘑菇弹窗出现".into(),
        Phase::LockingTarget => "已检测到中央弹窗 · 正在锁定带箭头/标记的初始蘑菇".into(),
        Phase::TrackingShuffle => format!(
            "高速追踪第 {} 轮 · 当前目标槽位: {}",
            (done_rounds + 1).min(4),
            slot.map(|s| s.to_string()).unwrap_or_else(|| "-".into())
        ),
        Phase::WaitingConfirm => "已进入结算阶段 · 正在等待中央确认框".into(),
    }
}

#[derive(Default)]
struct FrameChangeDetector {
    dimensions: Option<(u32, u32)>,
    previous_hash: Option<u64>,
}

impl FrameChangeDetector {
    /// Lightweight O(1)-memory sampled 64-bit FNV-1a frame change detector.
    /// Samples a 32x24 grid plus the far-right/bottom borders so high-res capture loops
    /// never pay multi-megabyte full-frame memcpy/memcmp overhead.
    fn update(&mut self, frame: &RgbaImage) -> bool {
        self.update_region(frame, [0, 0, frame.width(), frame.height()])
    }

    // Hash exactly the same pixels as an owned crop, including its last row
    // and column. The offset and row stride belong to the source image.
    fn update_region(&mut self, frame: &RgbaImage, [x0, y0, w, h]: [u32; 4]) -> bool {
        let raw = frame.as_raw();
        let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ ((u64::from(w) << 32) | u64::from(h));
        if w > 0 && h > 0 {
            let stride = frame.width() as usize * 4;
            let start = y0 as usize * stride + x0 as usize * 4;
            let mix = |hash: &mut u64, x: usize, y: usize| {
                let off = start + y * stride + x * 4;
                let px = u32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
                *hash ^= u64::from(px);
                *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            };
            let step_x = (w / 32).max(1) as usize;
            let step_y = (h / 24).max(1) as usize;
            let mut y = 0usize;
            while y < h as usize {
                let mut x = 0usize;
                while x < w as usize {
                    mix(&mut hash, x, y);
                    x += step_x;
                }
                mix(&mut hash, w as usize - 1, y);
                y += step_y;
            }
            let last_y = h as usize - 1;
            let mut x = 0usize;
            while x < w as usize {
                mix(&mut hash, x, last_y);
                x += step_x;
            }
            mix(&mut hash, w as usize - 1, last_y);
        }
        let changed = self.dimensions != Some((w, h)) || self.previous_hash != Some(hash);
        self.dimensions = Some((w, h));
        self.previous_hash = Some(hash);
        changed
    }
}

/// Compute the central ROI rectangle `[x, y, w, h]` in client coordinates.
///
/// Covers the central popup playfield while the bottom-right countdown warmup probe
/// independently samples `bottom_right_warmup_region` from the full client area.
fn central_region(target: &BoundWindow) -> Option<([u32; 4], (u32, u32))> {
    let size = crate::workflow::platform::client_size(target).ok()?;
    Some((central_region_for_size(size)?, size))
}

fn central_region_for_size((width, height): (u32, u32)) -> Option<[u32; 4]> {
    if width < 160 || height < 120 {
        return None;
    }
    let margin_x = width / 12;
    let top = height / 14;
    let bottom = height / 16;
    Some([
        margin_x,
        top,
        width.saturating_sub(margin_x * 2).max(1),
        height.saturating_sub(top + bottom).max(1),
    ])
}

/// Compute the independent bottom-right client ROI `[x, y, w, h]` for the candidate
/// countdown warmup probe. Always covers the true bottom-right corner of the client area.
pub(crate) fn bottom_right_warmup_region(client_size: (u32, u32)) -> Option<[u32; 4]> {
    let (width, height) = client_size;
    if width < 240 || height < 160 {
        return None;
    }
    let x0 = width * 74 / 100;
    let y0 = height * 76 / 100;
    let rw = width.saturating_sub(x0);
    let rh = height.saturating_sub(y0);
    if rw < 40 || rh < 24 {
        return None;
    }
    Some([x0, y0, rw, rh])
}

#[cfg(not(test))]
fn capture_warmup_patch(
    target: &BoundWindow,
    region: [u32; 4],
    buffer: &mut Option<RgbaImage>,
) -> Option<RgbaImage> {
    crate::workflow::platform::navigation_frame_reusing(target, Some(region), buffer.take()).ok()
}

#[cfg(test)]
fn capture_warmup_patch(
    _target: &BoundWindow,
    _region: [u32; 4],
    _buffer: &mut Option<RgbaImage>,
) -> Option<RgbaImage> {
    None
}

enum CapturedCentralFrame {
    Live {
        image: RgbaImage,
        seq: u64,
        captured_at: Instant,
    },
    Shared(crate::workflow::platform::SharedFrame),
}

impl CapturedCentralFrame {
    fn changed(&self, detector: &mut FrameChangeDetector, region: [u32; 4]) -> bool {
        match self {
            Self::Live { image, .. } => detector.update(image),
            Self::Shared(shared) => detector.update_region(&shared.image, region),
        }
    }

    fn analyse(
        self,
        engine: &mut MushroomEngine,
        region: [u32; 4],
        monitor_start: Instant,
        buffer: &mut Option<RgbaImage>,
        skip_idle_scan: bool,
    ) -> EngineAction {
        let (seq, captured_at, source) = match self {
            Self::Live {
                image,
                seq,
                captured_at,
            } => {
                *buffer = Some(image);
                (seq, captured_at, FrameSource::Live)
            }
            Self::Shared(shared) => {
                if skip_idle_scan {
                    return EngineAction::None;
                }
                *buffer = crate::workflow::platform::copy_crop(&shared.image, region, buffer);
                (shared.seq, shared.captured_at, FrameSource::SharedCache)
            }
        };
        if skip_idle_scan {
            return EngineAction::None;
        }
        let now_ms = captured_at
            .saturating_duration_since(monitor_start)
            .as_millis() as u64;
        let Some(frame) = buffer.as_ref() else {
            engine.report_capture_failure(now_ms);
            return EngineAction::None;
        };
        engine.step_observed(FrameObservation {
            frame,
            now_ms,
            frame_seq: seq,
            source,
        })
    }
}

#[cfg(not(test))]
fn capture_central_roi_for_mode(
    target: &BoundWindow,
    region: [u32; 4],
    idle_size: Option<(u32, u32)>,
    next_live_seq: &mut u64,
    buffer: &mut Option<RgbaImage>,
) -> anyhow::Result<CapturedCentralFrame> {
    if let Some(size) = idle_size {
        // Region coordinates came from this exact client size. Do not sample
        // an older or resized image with coordinates from another geometry.
        if let Some(shared) =
            crate::workflow::platform::recent_client_frame(target, Duration::from_millis(350))
                .filter(|f| f.image.dimensions() == size)
        {
            return Ok(CapturedCentralFrame::Shared(shared));
        }
    }
    let image =
        crate::workflow::platform::navigation_frame_reusing(target, Some(region), buffer.take())?;
    let seq = *next_live_seq;
    *next_live_seq = next_live_seq.saturating_add(1);
    Ok(CapturedCentralFrame::Live {
        image,
        seq,
        captured_at: Instant::now(),
    })
}

#[cfg(test)]
fn capture_central_roi_for_mode(
    _target: &BoundWindow,
    _region: [u32; 4],
    _idle_size: Option<(u32, u32)>,
    _next_live_seq: &mut u64,
    _buffer: &mut Option<RgbaImage>,
) -> anyhow::Result<CapturedCentralFrame> {
    anyhow::bail!("live capture disabled in unit tests")
}

/// Non-blocking lease acquisition for mushroom click dispatch.
/// Explicitly yields to active navigation (`output.navigating()`) because `OutputGate::try_begin`
/// permits navigation itself to acquire workflow leases while `navigating == true`.
fn try_acquire_mushroom_click_lease(
    output: &Arc<OutputGate>,
) -> Option<crate::output_gate::WorkflowLease> {
    if output.navigating() {
        return None;
    }
    let mut request = output.request_workflow();
    let lease = request.try_begin()?;
    if output.navigating() {
        drop(lease);
        return None;
    }
    Some(lease)
}

#[allow(clippy::too_many_arguments)]
fn send_click(
    binding: &Arc<WindowBinding>,
    snapshot: &crate::window::BindingSnapshot,
    output: &Arc<OutputGate>,
    captured_client_size: (u32, u32),
    capture_start: Instant,
    client_x: i32,
    client_y: i32,
    mode: ClickMode,
    cancel: &Arc<AtomicBool>,
) -> Result<(), (ClickDispatchOutcome, anyhow::Error)> {
    if !binding.is_current(snapshot) {
        return Err((
            ClickDispatchOutcome::NotDispatched,
            anyhow::anyhow!("binding generation changed before click"),
        ));
    }
    if cancel.load(Ordering::Acquire) {
        return Err((
            ClickDispatchOutcome::NotDispatched,
            anyhow::anyhow!("cancelled before acquiring output gate"),
        ));
    }
    // Non-blocking lease acquisition: never stall the capture loop up to 250ms and click stale
    // coordinates. If navigation/workflow/manual-hold owns the gate, return NotDispatched so the
    // worker immediately keeps reading fresh frames and re-verifies before trying again.
    let Some(_lease) = try_acquire_mushroom_click_lease(output) else {
        return Err((
            ClickDispatchOutcome::NotDispatched,
            anyhow::anyhow!("output gate busy (non-blocking)"),
        ));
    };
    if !binding.is_current(snapshot) {
        return Err((
            ClickDispatchOutcome::NotDispatched,
            anyhow::anyhow!("binding generation changed after acquiring output gate"),
        ));
    }
    let live_size = crate::workflow::platform::client_size(snapshot.target())
        .map_err(|e| (ClickDispatchOutcome::NotDispatched, e))?;
    if live_size != captured_client_size {
        return Err((
            ClickDispatchOutcome::NotDispatched,
            anyhow::anyhow!(
                "client size changed before click ({captured_client_size:?} -> {live_size:?})"
            ),
        ));
    }
    let options = ClickOptions {
        method: match mode {
            ClickMode::Auto => ClickMethod::Auto,
            ClickMode::Background => ClickMethod::Message,
        },
        target: MouseTarget::Child,
        hold_ms: HOLD_MS,
        move_wait_ms: MOVE_WAIT_MS,
    };
    let mut expired_before_down = false;
    let wait = |ms: u32| -> anyhow::Result<()> {
        // Both system and message sequences call wait(0) immediately before
        // down. Positive waits may be part of a hold: never suppress release.
        if ms == 0 && capture_start.elapsed() > MAX_DOWN_AGE {
            expired_before_down = true;
            anyhow::bail!("点击前画面已过期");
        }
        if cancel.load(Ordering::Acquire) {
            anyhow::bail!("监控已停止");
        }
        if ms > 0 {
            thread::sleep(Duration::from_millis(u64::from(ms)));
        }
        if cancel.load(Ordering::Acquire) {
            anyhow::bail!("监控已停止");
        }
        Ok(())
    };
    crate::workflow::platform::mouse_image_bound(
        binding,
        snapshot,
        client_x,
        client_y,
        MouseKind::LeftClick,
        &options,
        wait,
    )
    .map_err(|e| {
        let outcome = if expired_before_down {
            ClickDispatchOutcome::NotDispatched
        } else {
            ClickDispatchOutcome::MaybeDispatched
        };
        (outcome, e)
    })?;
    Ok(())
}
