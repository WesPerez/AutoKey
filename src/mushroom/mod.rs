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
use vision::{count_filled_wells, detect_confirm_button, detect_initial_target, locate_popup, PopupRect};

const IDLE_POLL: Duration = Duration::from_millis(35);
const ACTIVE_POLL: Duration = Duration::from_millis(16);
const POPUP_DEBOUNCE_FRAMES: u8 = 2;
const TARGET_CONFIRM_FRAMES: u8 = 2;
const POPUP_MISSING_RESET_FRAMES: u8 = 20;
const MAX_CLICK_RETRIES: u8 = 3;
const CLICK_RETRY_BACKOFF_MS: u32 = 90;
const DIGIT_VERIFY_TIMEOUT_MS: u32 = 450;
const CONFIRM_VERIFY_TIMEOUT_MS: u32 = 450;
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

#[derive(Debug, Clone, Copy)]
struct PendingDigitClick {
    round: u8,
    slot: u8,
    roi_x: u32,
    roi_y: u32,
    expected_wells: u8,
    attempts: u8,
    awaiting_dispatch: bool,
    observe_only: bool,
    elapsed_ms: u32,
    retry_backoff_ms: u32,
}

#[derive(Debug, Clone, Copy)]
struct PendingConfirmClick {
    roi_x: u32,
    roi_y: u32,
    attempts: u8,
    awaiting_dispatch: bool,
    observe_only: bool,
    elapsed_ms: u32,
    retry_backoff_ms: u32,
    vanish_streak: u8,
}

/// Pure, deterministic closed-loop state machine for the Fiona mushroom minigame.
///
/// Decoupled from Win32 capture/clicking so both the live worker thread and the
/// 120+ scenario test suite execute the exact same logic.
pub(crate) struct MushroomEngine {
    phase: Phase,
    popup_hits: u8,
    popup_missing: u8,
    popup_rect: Option<PopupRect>,
    candidate_slot: Option<(u8, u8, &'static str)>, // (slot, streak, cue)
    initial_cue: Option<&'static str>,
    tracker: Option<MushroomTracker>,
    round_index: u8, // 0..4
    answers: Vec<u8>,
    pending_digit: Option<PendingDigitClick>,
    confirm_hits: u8,
    confirm_pos: Option<(u32, u32)>,
    confirm_wait_ms: u32,
    pending_confirm: Option<PendingConfirmClick>,
    completed_runs: u32,
}

impl MushroomEngine {
    pub(crate) fn new() -> Self {
        Self {
            phase: Phase::WaitingPopup,
            popup_hits: 0,
            popup_missing: 0,
            popup_rect: None,
            candidate_slot: None,
            initial_cue: None,
            tracker: None,
            round_index: 0,
            answers: Vec::with_capacity(4),
            pending_digit: None,
            confirm_hits: 0,
            confirm_pos: None,
            confirm_wait_ms: 0,
            pending_confirm: None,
            completed_runs: 0,
        }
    }

    pub(crate) fn phase(&self) -> Phase {
        self.phase
    }

    pub(crate) fn target_slot(&self) -> Option<u8> {
        self.tracker
            .as_ref()
            .map(MushroomTracker::target_slot)
            .or_else(|| self.candidate_slot.map(|(s, _, _)| s))
    }

    pub(crate) fn answers(&self) -> &[u8] {
        &self.answers
    }

    pub(crate) fn initial_cue(&self) -> Option<&'static str> {
        self.initial_cue
    }

    pub(crate) fn completed_runs(&self) -> u32 {
        self.completed_runs
    }

    pub(crate) fn popup_visible(&self) -> bool {
        self.popup_rect.is_some()
    }

    /// Report whether the last emitted `ClickDigit` or `ClickConfirm` was successfully dispatched.
    ///
    /// On dispatch failure (`ok == false`), the engine schedules a retry up to `MAX_CLICK_RETRIES`
    /// instead of advancing the round or marking a run completed. If retries are exhausted,
    /// the engine safely resets to `WaitingPopup`.
    pub(crate) fn report_click_result(&mut self, ok: bool) {
        if let Some(p) = &mut self.pending_digit {
            if p.awaiting_dispatch {
                p.awaiting_dispatch = false;
                p.observe_only = false;
                if ok {
                    p.elapsed_ms = 0;
                } else if p.attempts >= MAX_CLICK_RETRIES {
                    self.reset_to_waiting();
                } else {
                    p.retry_backoff_ms = CLICK_RETRY_BACKOFF_MS;
                }
                return;
            }
        }
        if let Some(c) = &mut self.pending_confirm {
            if c.awaiting_dispatch {
                c.awaiting_dispatch = false;
                c.observe_only = false;
                if ok {
                    c.elapsed_ms = 0;
                    c.vanish_streak = 0;
                } else if c.attempts >= MAX_CLICK_RETRIES {
                    self.reset_to_waiting();
                } else {
                    c.retry_backoff_ms = CLICK_RETRY_BACKOFF_MS;
                }
            }
        }
    }

    /// Report that automatic clicking is disabled so the engine should passively wait for the
    /// user's manual click (verified via score-well increment or confirm-dialog dismissal).
    pub(crate) fn report_observe_only(&mut self) {
        if let Some(p) = &mut self.pending_digit {
            if p.awaiting_dispatch {
                p.awaiting_dispatch = false;
                p.observe_only = true;
                p.elapsed_ms = 0;
                return;
            }
        }
        if let Some(c) = &mut self.pending_confirm {
            if c.awaiting_dispatch {
                c.awaiting_dispatch = false;
                c.observe_only = true;
                c.elapsed_ms = 0;
                c.vanish_streak = 0;
            }
        }
    }

    fn reset_to_waiting(&mut self) {
        self.phase = Phase::WaitingPopup;
        self.popup_hits = 0;
        self.popup_missing = 0;
        self.popup_rect = None;
        self.candidate_slot = None;
        self.initial_cue = None;
        self.tracker = None;
        self.round_index = 0;
        self.answers.clear();
        self.pending_digit = None;
        self.confirm_hits = 0;
        self.confirm_pos = None;
        self.confirm_wait_ms = 0;
        self.pending_confirm = None;
    }

    /// Process one captured central-ROI frame taken `dt_ms` ms after the previous frame.
    pub(crate) fn step(&mut self, frame: &RgbaImage, dt_ms: u32) -> EngineAction {
        let dt_ms = dt_ms.clamp(8, 120);

        match self.phase {
            Phase::Idle => {
                self.phase = Phase::WaitingPopup;
                EngineAction::None
            }
            Phase::WaitingPopup => {
                if let Some(rect) = locate_popup(frame) {
                    self.popup_hits = self.popup_hits.saturating_add(1);
                    self.popup_rect = Some(rect);
                    if self.popup_hits >= POPUP_DEBOUNCE_FRAMES {
                        self.phase = Phase::LockingTarget;
                        self.popup_missing = 0;
                        self.candidate_slot = None;
                        self.answers.clear();
                        self.round_index = 0;
                    }
                } else {
                    self.popup_hits = 0;
                    self.popup_rect = None;
                }
                EngineAction::None
            }
            Phase::LockingTarget => {
                let rect = match locate_popup(frame) {
                    Some(r) => {
                        self.popup_missing = 0;
                        self.popup_rect = Some(r);
                        r
                    }
                    None => {
                        self.popup_missing = self.popup_missing.saturating_add(1);
                        if self.popup_missing >= POPUP_MISSING_RESET_FRAMES {
                            self.reset_to_waiting();
                        }
                        return EngineAction::None;
                    }
                };

                if let Some(det) = detect_initial_target(frame, rect) {
                    let streak = match self.candidate_slot {
                        Some((prev, s, _)) if prev == det.slot => s.saturating_add(1),
                        _ => 1,
                    };
                    self.candidate_slot = Some((det.slot, streak, det.cue));
                    if streak >= TARGET_CONFIRM_FRAMES {
                        self.initial_cue = Some(det.cue);
                        self.tracker = Some(MushroomTracker::new(frame, rect, det.slot));
                        self.round_index = count_filled_wells(frame, rect).min(3);
                        self.phase = Phase::TrackingShuffle;
                    }
                }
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
                    if pending.awaiting_dispatch {
                        self.pending_digit = Some(pending);
                        return EngineAction::None;
                    }
                    if pending.retry_backoff_ms > 0 {
                        pending.retry_backoff_ms = pending.retry_backoff_ms.saturating_sub(dt_ms);
                        if pending.retry_backoff_ms == 0 {
                            let (bx, by) = rect.button_center(pending.slot);
                            pending.roi_x = bx;
                            pending.roi_y = by;
                            pending.attempts = pending.attempts.saturating_add(1);
                            pending.awaiting_dispatch = true;
                            pending.elapsed_ms = 0;
                            self.pending_digit = Some(pending);
                            return EngineAction::ClickDigit {
                                round: pending.round,
                                slot: pending.slot,
                                roi_x: bx,
                                roi_y: by,
                            };
                        }
                        self.pending_digit = Some(pending);
                        return EngineAction::None;
                    }

                    pending.elapsed_ms = pending.elapsed_ms.saturating_add(dt_ms);
                    let wells = count_filled_wells(frame, rect);
                    let round4_confirm_visible = pending.round >= 4
                        && locate_popup(frame).is_none()
                        && detect_confirm_button(frame).is_some();

                    if wells >= pending.expected_wells || round4_confirm_visible {
                        self.answers.push(pending.slot);
                        self.round_index = self.round_index.saturating_add(1);
                        self.pending_digit = None;
                        if self.round_index >= 4 {
                            self.phase = Phase::WaitingConfirm;
                            self.confirm_hits = u8::from(round4_confirm_visible);
                            self.confirm_pos = if round4_confirm_visible {
                                detect_confirm_button(frame)
                            } else {
                                None
                            };
                            self.confirm_wait_ms = 0;
                            self.pending_confirm = None;
                        } else if let Some(tracker) = &mut self.tracker {
                            tracker.begin_next_round(frame, rect, pending.slot);
                        }
                        return EngineAction::None;
                    }

                    if !pending.observe_only && pending.elapsed_ms >= DIGIT_VERIFY_TIMEOUT_MS {
                        if pending.attempts < MAX_CLICK_RETRIES {
                            let (bx, by) = rect.button_center(pending.slot);
                            pending.roi_x = bx;
                            pending.roi_y = by;
                            pending.attempts = pending.attempts.saturating_add(1);
                            pending.awaiting_dispatch = true;
                            pending.elapsed_ms = 0;
                            self.pending_digit = Some(pending);
                            return EngineAction::ClickDigit {
                                round: pending.round,
                                slot: pending.slot,
                                roi_x: bx,
                                roi_y: by,
                            };
                        }
                        // Retries exhausted without the game accepting the click -> safe reset.
                        self.reset_to_waiting();
                        return EngineAction::None;
                    }

                    self.pending_digit = Some(pending);
                    return EngineAction::None;
                }

                let Some(tracker) = &mut self.tracker else {
                    self.reset_to_waiting();
                    return EngineAction::None;
                };

                match tracker.update(frame, rect, dt_ms) {
                    TrackEvent::WaitingMotion | TrackEvent::Moving { .. } => {
                        // Periodically verify the popup hasn't vanished mid-run.
                        if tracker.round_frames % 15 == 0 && locate_popup(frame).is_none() {
                            self.popup_missing = self.popup_missing.saturating_add(1);
                            if self.popup_missing >= 3 {
                                if self.answers.len() >= 4 {
                                    self.phase = Phase::WaitingConfirm;
                                    self.confirm_hits = 0;
                                    self.confirm_wait_ms = 0;
                                } else {
                                    self.reset_to_waiting();
                                }
                            }
                        } else if tracker.round_frames % 15 == 0 {
                            self.popup_missing = 0;
                        }
                        EngineAction::None
                    }
                    TrackEvent::Settled { target_slot, .. } => {
                        let round = self.round_index + 1;
                        let (bx, by) = rect.button_center(target_slot);
                        let prev_wells = count_filled_wells(frame, rect);
                        let expected_wells = prev_wells.saturating_add(1).max(round).min(4);
                        self.pending_digit = Some(PendingDigitClick {
                            round,
                            slot: target_slot,
                            roi_x: bx,
                            roi_y: by,
                            expected_wells,
                            attempts: 1,
                            awaiting_dispatch: true,
                            observe_only: false,
                            elapsed_ms: 0,
                            retry_backoff_ms: 0,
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
                self.confirm_wait_ms = self.confirm_wait_ms.saturating_add(dt_ms);
                if let Some(mut pending) = self.pending_confirm {
                    if pending.awaiting_dispatch {
                        self.pending_confirm = Some(pending);
                        return EngineAction::None;
                    }
                    if pending.retry_backoff_ms > 0 {
                        pending.retry_backoff_ms = pending.retry_backoff_ms.saturating_sub(dt_ms);
                        if pending.retry_backoff_ms == 0 {
                            if let Some((cx, cy)) = detect_confirm_button(frame) {
                                pending.roi_x = cx;
                                pending.roi_y = cy;
                            }
                            pending.attempts = pending.attempts.saturating_add(1);
                            pending.awaiting_dispatch = true;
                            pending.elapsed_ms = 0;
                            self.pending_confirm = Some(pending);
                            return EngineAction::ClickConfirm {
                                roi_x: pending.roi_x,
                                roi_y: pending.roi_y,
                            };
                        }
                        self.pending_confirm = Some(pending);
                        return EngineAction::None;
                    }

                    pending.elapsed_ms = pending.elapsed_ms.saturating_add(dt_ms);
                    if let Some((cx, cy)) = detect_confirm_button(frame) {
                        pending.vanish_streak = 0;
                        pending.roi_x = cx;
                        pending.roi_y = cy;
                        if !pending.observe_only && pending.elapsed_ms >= CONFIRM_VERIFY_TIMEOUT_MS {
                            if pending.attempts < MAX_CLICK_RETRIES {
                                pending.attempts = pending.attempts.saturating_add(1);
                                pending.awaiting_dispatch = true;
                                pending.elapsed_ms = 0;
                                self.pending_confirm = Some(pending);
                                return EngineAction::ClickConfirm {
                                    roi_x: cx,
                                    roi_y: cy,
                                };
                            }
                            // Confirm dialog never dismissed after retries -> reset without claiming success.
                            self.reset_to_waiting();
                            return EngineAction::None;
                        }
                    } else {
                        pending.vanish_streak = pending.vanish_streak.saturating_add(1);
                        if pending.vanish_streak >= CONFIRM_VANISH_FRAMES {
                            self.completed_runs = self.completed_runs.saturating_add(1);
                            self.reset_to_waiting();
                            return EngineAction::None;
                        }
                    }
                    self.pending_confirm = Some(pending);
                    return EngineAction::None;
                }

                if let Some((cx, cy)) = detect_confirm_button(frame) {
                    self.confirm_hits = self.confirm_hits.saturating_add(1);
                    self.confirm_pos = Some((cx, cy));
                    if self.confirm_hits >= 2 {
                        let pos = self.confirm_pos.unwrap_or((cx, cy));
                        self.pending_confirm = Some(PendingConfirmClick {
                            roi_x: pos.0,
                            roi_y: pos.1,
                            attempts: 1,
                            awaiting_dispatch: true,
                            observe_only: false,
                            elapsed_ms: 0,
                            retry_backoff_ms: 0,
                            vanish_streak: 0,
                        });
                        return EngineAction::ClickConfirm {
                            roi_x: pos.0,
                            roi_y: pos.1,
                        };
                    }
                } else {
                    self.confirm_hits = 0;
                    // Timeout after 12 seconds without confirm dialog -> return to monitoring.
                    if self.confirm_wait_ms >= 12_000 {
                        self.reset_to_waiting();
                    }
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
    pub fresh_frames: u64,
    pub stale_frames: u64,
    pub capture_failures: u64,
    pub fps: f32,
    pub fresh_fps: f32,
    pub last_capture_ms: f32,
    pub last_proc_ms: f32,
    pub popup_visible: bool,
    pub target_slot: Option<u8>,
    pub initial_cue: Option<&'static str>,
    pub answers: Vec<u8>,
    pub completed_runs: u32,
    pub logs: VecDeque<String>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            message: "待机 · 开启监控后将自动检测中央蘑菇弹窗并追踪点击".into(),
            frames: 0,
            fresh_frames: 0,
            stale_frames: 0,
            capture_failures: 0,
            fps: 0.0,
            fresh_fps: 0.0,
            last_capture_ms: 0.0,
            last_proc_ms: 0.0,
            popup_visible: false,
            target_slot: None,
            initial_cue: None,
            answers: Vec::new(),
            completed_runs: 0,
            logs: VecDeque::with_capacity(MAX_LOGS),
        }
    }
}

impl Snapshot {
    fn push_log(&mut self, msg: impl Into<String>) {
        if self.logs.len() >= MAX_LOGS {
            self.logs.pop_front();
        }
        self.logs.push_back(msg.into());
    }
}

#[derive(Clone, Copy)]
struct WorkerConfig {
    auto_click: bool,
    auto_confirm: bool,
    click_mode: ClickMode,
}

pub(crate) struct Panel {
    binding: Arc<WindowBinding>,
    state: Arc<Mutex<Snapshot>>,
    config: Arc<Mutex<WorkerConfig>>,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Panel {
    pub(crate) fn new(binding: Arc<WindowBinding>) -> Self {
        Self {
            binding,
            state: Arc::new(Mutex::new(Snapshot::default())),
            config: Arc::new(Mutex::new(WorkerConfig {
                auto_click: true,
                auto_confirm: true,
                click_mode: ClickMode::Auto,
            })),
            cancel: Arc::new(AtomicBool::new(false)),
            worker: None,
        }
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
        {
            let mut st = state.lock();
            st.phase = Phase::WaitingPopup;
            st.message = "正在监控中央区域 · 等待菲欧娜蘑菇弹窗出现".into();
            st.frames = 0;
            st.fresh_frames = 0;
            st.stale_frames = 0;
            st.capture_failures = 0;
            st.fps = 0.0;
            st.fresh_fps = 0.0;
            st.last_capture_ms = 0.0;
            st.last_proc_ms = 0.0;
            st.answers.clear();
            st.target_slot = None;
            st.initial_cue = None;
            st.push_log("已开启蘑菇识别监控");
        }

        self.worker = thread::Builder::new()
            .name("mushroom-tracker".into())
            .spawn(move || {
                let mut engine = MushroomEngine::new();
                let mut prev_tick = Instant::now();
                let mut fps_window_start = Instant::now();
                let mut fps_frames = 0u32;
                let mut fps_fresh_frames = 0u32;
                let mut current_fps = 0.0f32;
                let mut current_fresh_fps = 0.0f32;
                let mut prev_fingerprint: Option<u64> = None;

                while !cancel.load(Ordering::Acquire) && binding.is_current(&snapshot) {
                    let loop_start = Instant::now();
                    let region = central_region(snapshot.target());
                    let capture_start = Instant::now();
                    let frame = match capture_central_roi(snapshot.target(), region) {
                        Ok(f) => f,
                        Err(err) => {
                            let mut st = state.lock();
                            st.capture_failures = st.capture_failures.saturating_add(1);
                            st.message = format!("中央区域截图失败 · {err:#}");
                            thread::park_timeout(Duration::from_millis(80));
                            prev_tick = Instant::now();
                            continue;
                        }
                    };
                    let capture_ms = capture_start.elapsed().as_secs_f32() * 1000.0;

                    let fp = frame_fingerprint(&frame);
                    let is_fresh = prev_fingerprint != Some(fp);
                    prev_fingerprint = Some(fp);

                    let now = Instant::now();
                    let dt_ms = now.duration_since(prev_tick).as_millis() as u32;
                    prev_tick = now;

                    let proc_start = Instant::now();
                    let action = engine.step(&frame, dt_ms);
                    let proc_ms = proc_start.elapsed().as_secs_f32() * 1000.0;

                    fps_frames += 1;
                    if is_fresh {
                        fps_fresh_frames += 1;
                    }
                    let fps_elapsed = fps_window_start.elapsed().as_secs_f32();
                    if fps_elapsed >= 0.5 {
                        current_fps = fps_frames as f32 / fps_elapsed;
                        current_fresh_fps = fps_fresh_frames as f32 / fps_elapsed;
                        fps_frames = 0;
                        fps_fresh_frames = 0;
                        fps_window_start = Instant::now();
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
                            if cfg.auto_click {
                                let res = send_click(
                                    &binding,
                                    &snapshot,
                                    client_x,
                                    client_y,
                                    cfg.click_mode,
                                    &cancel,
                                );
                                engine.report_click_result(res.is_ok());
                                let mut st = state.lock();
                                match res {
                                    Ok(()) => st.push_log(format!(
                                        "第 {round} 轮停稳 -> 已点击数字 {slot} ({client_x}, {client_y})，等待数字格确认"
                                    )),
                                    Err(err) => st.push_log(format!(
                                        "第 {round} 轮点击数字 {slot} 失败(将重试): {err:#}"
                                    )),
                                }
                            } else {
                                engine.report_observe_only();
                                state.lock().push_log(format!(
                                    "第 {round} 轮停稳 -> 识别结果: {slot} (未开启自动点击)"
                                ));
                            }
                        }
                        EngineAction::ClickConfirm { roi_x, roi_y } => {
                            let client_x = (region[0] + roi_x) as i32;
                            let client_y = (region[1] + roi_y) as i32;
                            if cfg.auto_confirm {
                                let res = send_click(
                                    &binding,
                                    &snapshot,
                                    client_x,
                                    client_y,
                                    cfg.click_mode,
                                    &cancel,
                                );
                                engine.report_click_result(res.is_ok());
                                let mut st = state.lock();
                                match res {
                                    Ok(()) => st.push_log(format!(
                                        "完成 4 轮 -> 已点击确认框 ({client_x}, {client_y})，等待弹窗消失确认"
                                    )),
                                    Err(err) => {
                                        st.push_log(format!("点击确认框失败(将重试): {err:#}"))
                                    }
                                }
                            } else {
                                engine.report_observe_only();
                                state.lock().push_log("检测到完成确认框 (未开启自动确认)");
                            }
                        }
                        EngineAction::None => {}
                    }

                    {
                        let mut st = state.lock();
                        st.frames = st.frames.saturating_add(1);
                        if is_fresh {
                            st.fresh_frames = st.fresh_frames.saturating_add(1);
                        } else {
                            st.stale_frames = st.stale_frames.saturating_add(1);
                        }
                        st.phase = engine.phase();
                        st.fps = current_fps;
                        st.fresh_fps = current_fresh_fps;
                        st.last_capture_ms = capture_ms;
                        st.last_proc_ms = proc_ms;
                        st.popup_visible = engine.popup_visible();
                        st.target_slot = engine.target_slot();
                        st.initial_cue = engine.initial_cue();
                        st.answers = engine.answers().to_vec();
                        st.completed_runs = engine.completed_runs();
                        st.message = phase_message(engine.phase(), engine.target_slot(), engine.answers().len());
                    }

                    let target_poll = match engine.phase() {
                        Phase::LockingTarget | Phase::TrackingShuffle => ACTIVE_POLL,
                        _ => IDLE_POLL,
                    };
                    let spent = loop_start.elapsed();
                    if let Some(rem) = target_poll.checked_sub(spent) {
                        thread::park_timeout(rem);
                    }
                }

                let mut st = state.lock();
                st.phase = Phase::Idle;
                let stop_msg = if cancel.load(Ordering::Acquire) {
                    "蘑菇识别监控已停止".to_owned()
                } else {
                    "绑定窗口已变化 · 蘑菇识别自动停止".to_owned()
                };
                st.message = stop_msg.clone();
                st.push_log(stop_msg);
            })
            .ok();
    }

    pub(crate) fn show(&mut self, ctx: &egui::Context) {
        let running = self.running();
        let snap = self.state.lock().clone();
        let mut cfg = *self.config.lock();
        let actions = ui::show_panel(
            ctx,
            running,
            &snap,
            &mut cfg.auto_click,
            &mut cfg.auto_confirm,
            &mut cfg.click_mode,
        );
        *self.config.lock() = cfg;
        if actions.toggle {
            self.toggle();
        }
        if actions.clear_log {
            self.state.lock().logs.clear();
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
        Phase::WaitingConfirm => "4 个数字已点击完成 · 正在等待中央确认框".into(),
    }
}

/// Fast sampled 64-bit FNV-1a fingerprint to distinguish genuinely updated frames from stale copies.
fn frame_fingerprint(frame: &RgbaImage) -> u64 {
    let (w, h) = frame.dimensions();
    if w == 0 || h == 0 {
        return 0;
    }
    let raw = frame.as_raw();
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ ((u64::from(w) << 32) | u64::from(h));
    let step_x = (w / 16).max(1) as usize;
    let step_y = (h / 12).max(1) as usize;
    let stride = w as usize * 4;
    let mut y = 0usize;
    while y < h as usize {
        let mut x = 0usize;
        while x < w as usize {
            let off = y * stride + x * 4;
            let px = u32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
            hash ^= u64::from(px);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            x += step_x;
        }
        y += step_y;
    }
    hash
}

/// Compute the central ROI rectangle `[x, y, w, h]` in client coordinates.
///
/// Ignores the outer edges and bottom-right countdown banner so only the central
/// popup region is captured and inspected.
fn central_region(target: &BoundWindow) -> [u32; 4] {
    let (width, height) = crate::workflow::platform::client_size(target).unwrap_or((1280, 720));
    let margin_x = width / 12;
    let top = height / 14;
    let bottom = height / 16;
    [
        margin_x,
        top,
        width.saturating_sub(margin_x * 2).max(1),
        height.saturating_sub(top + bottom).max(1),
    ]
}

#[cfg(not(test))]
fn capture_central_roi(target: &BoundWindow, region: [u32; 4]) -> anyhow::Result<RgbaImage> {
    crate::workflow::platform::navigation_frame(target, Some(region))
}

#[cfg(test)]
fn capture_central_roi(_target: &BoundWindow, _region: [u32; 4]) -> anyhow::Result<RgbaImage> {
    anyhow::bail!("live capture disabled in unit tests")
}

fn send_click(
    binding: &Arc<WindowBinding>,
    snapshot: &crate::window::BindingSnapshot,
    client_x: i32,
    client_y: i32,
    mode: ClickMode,
    cancel: &Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let options = ClickOptions {
        method: match mode {
            ClickMode::Auto => ClickMethod::Auto,
            ClickMode::Background => ClickMethod::Message,
        },
        target: MouseTarget::Child,
        hold_ms: 35,
        move_wait_ms: 45,
    };
    let wait = |ms: u32| -> anyhow::Result<()> {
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
    )?;
    Ok(())
}
