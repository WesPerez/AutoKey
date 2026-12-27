mod arrows;
mod collection;
mod follow;
pub(crate) use follow::Continuation;
use follow::{FollowOutcome, Tasks};
mod execution;
use execution::MoveOutcome;
mod support;
use support::{Contact, Footing, Landing, Rest};
mod motion;
mod plan;
use motion::{Corridor, Feedback, Motion};
mod registration;
mod samples;
mod supervisor;
mod tracking;
use tracking::Retry;
mod ui;
mod vision;
#[cfg(not(test))]
use crate::workflow::platform;
use crate::{
    direction::{self as keys, FocusLost},
    output_gate::OutputGate,
    window::{BindingSnapshot, WindowBinding},
};
use anyhow::{bail, ensure, Context, Result};
use parking_lot::Mutex;
use plan::{Action, Move};
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
pub use ui::Panel;
pub(crate) use ui::{native_message, suspend_paste};
use vision::{Point, Rect, Scene, Vision};

const TRANSIENT_UNANCHORED_FRAMES: u8 = 4;
const TRANSIENT_UNANCHORED_WINDOW: Duration = Duration::from_millis(350);
const RECOVERY_WALK_TAP_MS: u64 = 200;

fn is_transient_unanchored(
    locked_frame: Rect,
    locked_terrain: &plan::Terrain,
    current: &Scene,
    expected_goal: Point,
) -> bool {
    current.frame == locked_frame
        && locked_terrain.anchored
        && !current.terrain.anchored
        && current.terrain.dark == locked_terrain.dark
        && !current.terrain.shelves.is_empty()
        && current
            .pair()
            .is_some_and(|(_, goal)| near(expected_goal, goal))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Options {
    start_with_app: bool,
    idle: u64,
    moving: u64,
    tap: u64,
    timeout: u64,
    virtual_key: bool,
    jump: Option<u16>,
    rope: Option<u16>,
    collect: Option<u16>,
    arrow_timeout: u64,
    collect_retries: u64,
    follow: Option<u64>,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            start_with_app: false,
            idle: 200,
            moving: 40,
            tap: 55,
            timeout: 4000,
            virtual_key: false,
            jump: Some(keys::JUMP),
            rope: None,
            collect: None,
            arrow_timeout: 4000,
            collect_retries: 2,
            follow: None,
        }
    }
}
impl Options {
    fn clamp(&mut self) {
        self.idle = self.idle.clamp(100, 2000);
        self.moving = self.moving.clamp(25, 120);
        self.tap = self.tap.clamp(20, 250);
        self.timeout = self.timeout.clamp(800, 12000);
        self.arrow_timeout = self.arrow_timeout.clamp(500, 15000);
        self.collect_retries = self.collect_retries.min(3);
        self.jump = self.jump.filter(|&k| keys::action_key(k));
        self.rope = self.rope.filter(|&k| keys::action_key(k));
        self.collect = self.collect.filter(|&k| keys::action_key(k));
    }
}
#[derive(Default)]
struct State {
    failures: Vec<Move>,
    message: String,
    prompts: Vec<collection::Reading>,
    samples: Vec<samples::Map>,
    selected: Option<usize>,
    sent: usize,
    scene: Option<Scene>,
    elapsed: f32,
    steps: u32,
    preview: Option<eframe::egui::ColorImage>,
}

fn map_preview(image: &image::RgbaImage, [x, y, w, h]: Rect) -> eframe::egui::ColorImage {
    let crop = image::imageops::crop_imm(image, x, y, w, h).to_image();
    eframe::egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], crop.as_raw())
}

fn preview_status(s: &Scene, can_jump: bool, rope: Option<u16>) -> &'static str {
    if s.ambiguous {
        "多个候选，暂停判断"
    } else if s.player.is_none() {
        "等待黄点"
    } else if s.goal.is_none() {
        "等待紫点"
    } else if let Some((landing, path)) = s.preview_with_jump(&[], can_jump, rope) {
        match (landing, path.is_empty()) {
            (Some(_), _) => "已预估落点与路线，需等落稳",
            (None, true) => "已在目标附近",
            (None, false) => "已找到路线",
        }
    } else if !can_jump && s.preview_with_jump(&[], true, rope).is_some() {
        "路线需要跳跃键"
    } else {
        "未找到连通路线"
    }
}
#[derive(Default)]
struct Probe {
    pending: Option<(Rect, Point, Point, plan::Terrain)>,
    origin: Option<(Point, Move)>,
    pulses: u8,
}
#[derive(Debug, PartialEq)]
enum ProbeAction {
    Review,
    Move(Move),
    Wait,
}
impl Probe {
    fn start(&mut self, p: Point, m: Move) {
        self.origin.get_or_insert((p, m));
        self.pulses += 1;
        self.pending = None;
    }
    // Called only when the planner found no route. Never walk past a
    // platform edge, chase a moving dot, or sweep back and forth.
    fn observe(&mut self, s: &Scene, p: Point, q: Point) -> ProbeAction {
        let t = &s.terrain;
        let Some(i) = t.footing(p) else {
            return ProbeAction::Wait;
        };
        if !t.anchored || s.tracked || s.ambiguous || t.on(q).is_none() || self.pulses >= 3 {
            return ProbeAction::Wait;
        }
        let shelf = t.shelves[i];
        let radius = (s.frame[2] as i32 * 15 / 414).max(8);
        let dx = if let Some((origin, m)) = self.origin {
            let sign = if m.action.key() == keys::LEFT { -1 } else { 1 };
            let moved = (p.0 - origin.0) * sign;
            if t.footing(origin) != Some(i) || moved < 0 || moved >= radius {
                return ProbeAction::Wait;
            }
            sign
        } else if p.0 - shelf.l > shelf.r - p.0 {
            -1
        } else {
            1
        };
        let room = if dx < 0 { p.0 - shelf.l } else { shelf.r - p.0 };
        if room < radius + 4 {
            return ProbeAction::Wait;
        }
        if !self.pending.as_ref().is_some_and(|(frame, a, b, map)| {
            *frame == s.frame
                && map.consistent_with(t)
                && a.0.abs_diff(p.0) <= 1
                && a.1.abs_diff(p.1) <= 1
                && near(*b, q)
        }) {
            self.pending = Some((s.frame, p, q, t.clone()));
            return ProbeAction::Review;
        }
        ProbeAction::Move(Move {
            action: Action::Walk(if dx < 0 { keys::LEFT } else { keys::RIGHT }),
            to: (p.0 + dx * radius, shelf.y),
        })
    }
}
struct Worker {
    run_id: u64,
    frames: u64,
    options: Options,
    tasks: Tasks,
    gate: Arc<OutputGate>,
    binding: Arc<WindowBinding>,
    snap: BindingSnapshot,
    cancel: Arc<AtomicBool>,
    epoch: u64,
    // None while listening. Arm Esc only once a target is confirmed.
    escape: Option<u64>,
    state: Arc<Mutex<State>>,
    vision: Vision,
    roi: Option<Rect>,
    wide_capture: bool,
    last_preview: Option<Instant>,
    target: Option<tracking::Target>,
}
struct Held {
    owner: u64,
    keys: Vec<u16>,
}
impl Held {
    fn new() -> Self {
        Self {
            owner: keys::owner(),
            keys: vec![],
        }
    }
    fn press(&mut self, w: &Worker, vk: u16) -> Result<()> {
        w.check(true)?;
        // Do not fight a held opposite arrow. Keep this check local to
        // navigation so it cannot change manual chords or background keys.
        if let Some(other) = opposite_arrow(vk) {
            ensure!(
                cfg!(test) || !crate::hook::key_is_down(other),
                keys::InputBusy(other)
            );
        }
        ensure!(
            w.binding
                .with_current_target(&w.snap, |b| keys::down(self.owner, b, vk, true))?,
            "未能使用前台按键"
        );
        self.keys.push(vk);
        Ok(())
    }
    fn release(&mut self, vk: u16) -> Result<()> {
        keys::finish_navigation_key(self.owner, vk)?;
        self.keys.retain(|k| *k != vk);
        Ok(())
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        for &k in self.keys.iter().rev() {
            if let Err(e) = keys::up(self.owner, k) {
                crate::logging::log_error("navigation_release", &e);
            }
        }
    }
}

fn opposite_arrow(vk: u16) -> Option<u16> {
    match vk {
        keys::LEFT => Some(keys::RIGHT),
        keys::RIGHT => Some(keys::LEFT),
        keys::UP => Some(keys::DOWN),
        keys::DOWN => Some(keys::UP),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MapRead {
    Preview,
    Search,
    Moving,
    Arrival,
    // While holding a key or verifying a collection retry, fail immediately.
    Strict,
}

// Keep one snapshot across observation, release and a possible retry. Taking
// a new baseline at timeout would miss manual input during the last frame.
#[derive(Clone, Copy, PartialEq)]
struct ManualInput {
    collect: Option<u64>,
    automatic: u64,
    escape: u64,
}
impl ManualInput {
    fn read(options: Options) -> Self {
        Self {
            collect: options
                .collect
                .map(crate::release_recovery::passed_input_stamp),
            automatic: crate::control_keys::start_epoch(),
            escape: crate::hook::escape_epoch(),
        }
    }
    fn changed(self, options: Options) -> bool {
        self.collect.is_some_and(|v| v & 1 != 0) || self != Self::read(options)
    }
}

#[derive(Default)]
struct RoundInput {
    automatic: Option<(ManualInput, crate::output_gate::NavigationPause)>,
    goal: Option<Point>,
    retry: Option<supervisor::Attempt>,
    progress: supervisor::Progress,
    stage: Stage,
    started: Option<Instant>,
    recovery: support::Recovery,
    // Keep vertical failure evidence across the retry handoff. A failed lift
    // may leave the marker on a shelf edge while the rope is hidden.
    blocked_drop: Option<support::BlockedDrop>,
    failed_lift: Option<support::FailedLift>,
    pending_recovery: Option<support::Contact>,
}

impl RoundInput {
    fn recovery_sent(&mut self, step: Move) {
        let Some(contact) = self.pending_recovery.take() else {
            return;
        };
        let mut committed = false;
        if let Some(failed) = self.failed_lift.as_mut() {
            let phase = failed.phase;
            self.recovery.failed_lift_sent(failed, step);
            committed = phase != failed.phase;
        }
        if !committed {
            self.recovery.sent(contact, step);
        }
    }

    fn check_manual(&self, options: Options) -> Result<()> {
        ensure!(
            !self
                .automatic
                .as_ref()
                .is_some_and(|(input, _)| input.changed(options)),
            collection::CollectionStopped::Stop("检测到手动采集或开关变化，本轮不再发键".into())
        );
        Ok(())
    }
}

#[derive(Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Moving,
    Collecting,
    Answered,
}

#[derive(Debug)]
struct HandoffTimeout;
impl std::fmt::Display for HandoffTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("首次移动前未确认落脚点，已松键")
    }
}
impl std::error::Error for HandoffTimeout {}

#[derive(Debug)]
struct NoDisplacement;
impl std::fmt::Display for NoDisplacement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("连续三次无位移，复核后无其他安全路线，请检查方向键或步长")
    }
}
impl std::error::Error for NoDisplacement {}

#[derive(Debug)]
struct RouteExhausted(&'static str);
impl std::fmt::Display for RouteExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for RouteExhausted {}

#[derive(Debug)]
struct SceneLost(&'static str);
impl std::fmt::Display for SceneLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}，未采集", self.0)
    }
}
impl std::error::Error for SceneLost {}

fn near(a: Point, b: Point) -> bool {
    (a.0 - b.0).abs() <= 5 && (a.1 - b.1).abs() <= 4
}
enum FrameRead {
    Scene(Scene),
    Missing,
    CaptureBusy,
}

impl Worker {
    fn event(&self, stage: &'static str, message: impl std::fmt::Display) {
        crate::logging::navigation(
            stage,
            &format!("run={} frame={} {}", self.run_id, self.frames, message),
        );
    }
    fn check(&self, active: bool) -> Result<()> {
        ensure!(
            !self.cancel.load(Ordering::Acquire),
            "已停止寻路 · 收到停止请求"
        );
        ensure!(
            self.gate.navigation_epoch() == self.epoch,
            "已停止寻路 · 全局停止或退出"
        );
        if let Some(armed) = self.escape {
            ensure!(
                armed == crate::hook::escape_epoch()
                    && (cfg!(test) || !crate::hook::key_is_down(27)),
                "已停止寻路 · Esc"
            );
        }
        ensure!(self.binding.is_current(&self.snap), "绑定已变化，已停止");
        ensure!(!active || keys::focused(self.snap.target()), FocusLost);
        Ok(())
    }
    fn wait(&self, ms: u64, active: bool) -> Result<()> {
        let until = Instant::now() + Duration::from_millis(ms);
        loop {
            self.check(active)?;
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            thread::park_timeout(left.min(Duration::from_millis(if active { 10 } else { 50 })));
        }
    }
    fn read(&mut self, mode: MapRead) -> Result<Option<Scene>> {
        let mut result = self.read_frame_status(mode);
        if matches!(result, Ok(FrameRead::CaptureBusy)) {
            let moving = matches!(mode, MapRead::Moving | MapRead::Arrival);
            let crop = self.roi.is_some();
            if crop && mode != MapRead::Preview {
                // A transient capture-lock contention does NOT mean the minimap moved
                // or vanished. Keep `self.roi` and learned terrain intact instead of
                // falling back to an expensive 800x480 full-area re-search storm.
                if moving {
                    for attempt in 1..=2 {
                        self.wait(self.options.moving.min(40), true)?;
                        result = self.read_frame_status(mode);
                        self.check(true)?;
                        self.event(
                            "nav_recover",
                            format!(
                                "reason=capture_busy attempt={attempt} crop={crop} found={}",
                                matches!(result, Ok(FrameRead::Scene(_)))
                            ),
                        );
                        if !matches!(result, Ok(FrameRead::CaptureBusy)) {
                            break;
                        }
                    }
                }
                if matches!(result, Ok(FrameRead::CaptureBusy)) {
                    return Ok(None);
                }
            }
        }
        if matches!(result, Ok(FrameRead::Missing | FrameRead::CaptureBusy)) {
            let moving = matches!(mode, MapRead::Moving | MapRead::Arrival);
            let crop = self.roi.is_some();
            // The output gate stays closed throughout navigation, including
            // between taps. Only retry missing frames at a key-free boundary.
            if moving || (crop && mode != MapRead::Strict) {
                self.wide_capture |= crop;
                self.roi = None;
                for attempt in 1..=if moving { 2 } else { 1 } {
                    if moving {
                        self.wait(self.options.moving.min(100), true)?;
                    } else {
                        self.check(false)?;
                    }
                    result = self.read_frame_status(mode);
                    if moving {
                        self.check(true)?;
                        self.event(
                            "nav_recover",
                            format!(
                                "reason=missing_map attempt={attempt} crop={crop} found={}",
                                matches!(result, Ok(FrameRead::Scene(_)))
                            ),
                        );
                    }
                    if !matches!(result, Ok(FrameRead::Missing | FrameRead::CaptureBusy)) {
                        break;
                    }
                }
            }
        }
        let result = result.map(|r| match r {
            FrameRead::Scene(scene) => Some(scene),
            FrameRead::Missing | FrameRead::CaptureBusy => None,
        });
        if !matches!(&result, Ok(Some(_))) {
            // The frame and route are one observation. Never leave an old
            // target/route on display while waiting for a new map.
            self.roi = None;
            self.last_preview = None;
            self.vision.forget_terrain();
            let mut state = self.state.lock();
            state.scene = None;
            state.preview = None;
            state.elapsed = 0.;
        }
        result
    }
    fn read_frame_status(&mut self, mode: MapRead) -> Result<FrameRead> {
        self.frames += 1;
        let started = Instant::now();
        let region = self.roi;
        #[cfg(not(test))]
        let captured = platform::navigation_frame(self.snap.target(), region);
        #[cfg(test)]
        let captured = tests::capture(region);
        let image = match captured {
            Ok(i) => i,
            Err(e) if region.is_some() => {
                let msg = format!("{e:#}");
                self.event("nav_capture", format!("roi={region:?} error={msg}"));
                return Ok(if msg.contains("截图资源忙") {
                    FrameRead::CaptureBusy
                } else {
                    FrameRead::Missing
                });
            }
            Err(e) if mode != MapRead::Preview => {
                let msg = format!("{e:#}");
                self.event("nav_capture", format!("search_error={msg}"));
                return Ok(if msg.contains("截图资源忙") {
                    FrameRead::CaptureBusy
                } else {
                    FrameRead::Missing
                });
            }
            Err(e) => return Err(e),
        };
        let grabbed = started.elapsed();
        let Some(mut s) = self.vision.read(&image) else {
            // Avoid alternating between a valid search frame and a failed tight crop.
            if region.is_some() {
                self.wide_capture = true;
                self.event("nav_reacquire", "crop missed, using full search area");
            }
            self.event(
                "nav_capture",
                format!(
                    "roi={region:?} missed=true capture_us={} vision_us={} {}",
                    grabbed.as_micros(),
                    started.elapsed().saturating_sub(grabbed).as_micros(),
                    self.vision.miss(&image)
                ),
            );
            return Ok(FrameRead::Missing);
        };
        let elapsed = started.elapsed();
        let vision_us = elapsed.saturating_sub(grabbed).as_micros();
        let refresh = matches!(mode, MapRead::Preview | MapRead::Arrival)
            || (region.is_none() && !self.wide_capture)
            || self
                .last_preview
                .is_none_or(|at| at.elapsed() >= Duration::from_millis(250));
        let display = refresh.then(|| map_preview(&image, s.frame));
        if let Some([a, b, _, _]) = region {
            s.frame[0] += a;
            s.frame[1] += b;
        }
        let observed = s.goal;
        if let Some(track) = &mut self.target {
            track.observe(&mut s, Instant::now());
        }
        // Periodically retry a small crop during idle search only.
        if self.target.is_none() && self.frames.is_multiple_of(60) && !self.gate.automatic_paused()
        {
            self.wide_capture = false;
        }
        self.roi = (!self.wide_capture
            && !s.ambiguous
            && !s.terrain.shelves.is_empty()
            && (s.terrain.anchored || s.player.is_some()))
        .then_some(s.frame);
        let resized = region != self.roi;
        let mut state = self.state.lock();
        state.elapsed = elapsed.as_secs_f32() * 1000.0;
        if let Some(display) = display {
            state.preview = Some(display);
            self.last_preview = Some(Instant::now());
        }
        let changed = state.scene.as_ref().is_none_or(|old| {
            old.goal != s.goal
                || old.ambiguous != s.ambiguous
                || old.tracked != s.tracked
                || old.player.is_some() != s.player.is_some()
        });
        let map_changed = resized
            || state.scene.as_ref().is_some_and(|old| {
                old.terrain.shelves != s.terrain.shelves && !s.terrain.consistent_with(&old.terrain)
            });
        state.scene = Some(s.clone());
        drop(state);
        if s.tracked && changed {
            self.event(
                "nav_overlap",
                format!(
                    "player={:?} observed={observed:?} locked={:?}",
                    s.player, s.goal
                ),
            );
        }
        if resized || changed || self.frames.is_multiple_of(10) {
            self.event(
                "nav_frame",
                format!(
                    "roi={:?} capture_us={} vision_us={vision_us} player={:?} goal={:?} tracked={} ambiguous={} anchored={} shelves={} ropes={}",
                    s.frame, grabbed.as_micros(), s.player, s.goal, s.tracked, s.ambiguous,
                    s.terrain.anchored, s.terrain.shelves.len(), s.terrain.ropes.len()
                ),
            );
        }
        if map_changed {
            self.event("nav_map", format!("{:?}", s.terrain));
        }
        Ok(FrameRead::Scene(s))
    }
    fn status(&self, msg: impl Into<String>) {
        let message = msg.into();
        let mut state = self.state.lock();
        if state.message != message {
            state.message = message.clone();
            drop(state);
            self.event("nav_status", message);
        }
    }
    fn acquire(&self) -> Result<crate::output_gate::WorkflowLease> {
        let mut request = self.gate.request_workflow();
        let start = Instant::now();
        loop {
            self.check(true)?;
            if let Some(lease) = request.try_begin() {
                self.event(
                    "nav_lease",
                    format!("acquired_ms={}", start.elapsed().as_millis()),
                );
                return Ok(lease);
            }
            ensure!(
                start.elapsed() < Duration::from_secs(4),
                RouteExhausted("等待其他按键释放超时")
            );
            self.wait(15, true)?;
        }
    }
    fn prepare_capture(&self, requested: bool) -> Result<()> {
        self.check(false)?;
        if requested {
            let start = Instant::now();
            while !keys::focused(self.snap.target()) && start.elapsed() < Duration::from_millis(750)
            {
                self.wait(25, false)?;
            }
            // Allow the compositor to repaint before a single-frame preview.
            self.wait(100, false)?;
        }
        self.event(
            "nav_focus",
            format!(
                "requested={requested} focused={}",
                keys::focused(self.snap.target())
            ),
        );
        Ok(())
    }

    fn reset_round(&mut self) {
        self.vision.forget_terrain();
        self.reset_progress();
    }

    fn reset_progress(&mut self) {
        self.target = None;
        self.roi = None;
        self.run_id = keys::owner();
        self.frames = 0;
        let mut state = self.state.lock();
        state.steps = 0;
        state.sent = 0;
        state.failures.clear();
        state.prompts.clear();
    }

    fn resume_automatic(&self, input: ManualInput, reason: &str) -> Result<()> {
        // An old automatic worker ignores Start while draining its stop flag.
        // Keep the gate closed until that worker has relinquished the session.
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.gate.automatic_stopping() {
            ensure!(Instant::now() < deadline, "等待原自动按键停止超时");
            self.wait(10, false)?;
        }
        while !keys::focused(self.snap.target()) {
            self.status("等待绑定窗口回到前台，再恢复自动按键");
            self.wait(self.options.idle, false)?;
        }
        self.request_automatic(input, reason)
    }

    fn request_automatic(&self, input: ManualInput, reason: &str) -> Result<()> {
        let epoch = input.automatic;
        self.check(true)?;
        if input.changed(self.options) {
            self.event(
                "nav_automatic",
                "requested_start=false reason=manual_override",
            );
            return Ok(());
        }
        // A scheduled follow-up has released its first round's keys. Later
        // rounds acquire their own workflow leases just like manual tasks.
        self.tasks
            .commands
            .send(crate::AppCommand::ResumeAutomatic {
                epoch,
                generation: self.snap.generation(),
                run: self.run_id,
            })
            .context("自动按键调度线程已关闭")?;
        self.event(
            "nav_automatic",
            format!("requested_start=true epoch={epoch} reason={reason} handoff_complete=true"),
        );
        Ok(())
    }

    fn run(&mut self, preview: bool) -> Result<String> {
        self.navigate(preview, &mut RoundInput::default())
    }

    fn navigate(&mut self, preview: bool, round: &mut RoundInput) -> Result<String> {
        self.event(
            "navigation",
            format!(
                "start preview={preview} hwnd={:x} generation={} options={:?}",
                self.snap.target().hwnd(),
                self.snap.generation(),
                self.options
            ),
        );
        self.check(false)?;
        let can_jump = self.options.jump.is_some();
        let rope = self.options.rope;
        if preview {
            let s = self
                .read(MapRead::Preview)?
                .context("未识别到完整的小地图边框或地图特征")?;
            self.event(
                "nav_plan",
                format!("preview={:?}", s.preview_with_jump(&[], can_jump, rope)),
            );
            return Ok(format!(
                "{} · 仅预览，未发送按键",
                preview_status(&s, can_jump, rope)
            ));
        }
        self.status("请切到绑定窗口，等待紫点出现");
        let mut confirmed = None;
        let mut lease = None;
        let mut motion = Motion::default();
        let mut corridor = Corridor::default();
        let mut footing = support::Observation::default();
        let mut last_plan = None;
        let mut failures = Vec::new();
        let mut locked = None;
        let mut candidate = None;
        let mut probe = Probe::default();
        let mut recovered = false;
        let mut unanchored_frames = 0u8;
        let mut unanchored_since: Option<Instant> = None;
        loop {
            let active = lease.is_some();
            ensure!(
                round
                    .started
                    .is_none_or(|v: Instant| v.elapsed() < Duration::from_secs(90)),
                RouteExhausted("本轮寻路超时，已松键")
            );
            self.check(active)?;
            if !keys::focused(self.snap.target()) {
                ensure!(round.automatic.is_none(), FocusLost);
                candidate = None;
                confirmed = None;
                probe.pending = None;
                self.status("请切到绑定窗口，等待紫点出现");
                self.wait(self.options.idle, false)?;
                continue;
            }
            let scene = self.read(if active {
                MapRead::Moving
            } else {
                MapRead::Search
            })?;
            round.check_manual(self.options)?;
            let Some((s, (p, q))) = scene.as_ref().and_then(|s| Some((s, s.pair()?))) else {
                if round.automatic.is_some() {
                    if scene.as_ref().is_some_and(|s| {
                        !s.ambiguous
                            && s.goal.is_none()
                            && s.player.zip(confirmed).is_some_and(|(a, b)| near(a, b))
                    }) {
                        return Err(SceneLost("黄点已接近目标，紫点被遮挡或消失").into());
                    }
                    return Err(SceneLost("画面或目标消失，已松键").into());
                }
                self.status(match scene {
                    None => "未定位小地图，正在重新搜索左上区域",
                    Some(s) if s.ambiguous => "候选不唯一，等待清晰画面",
                    Some(s) if s.player.is_none() => "等待黄点",
                    _ => "等待紫点出现",
                });
                candidate = None;
                confirmed = None;
                probe.pending = None;
                self.wait(self.options.idle, false)?;
                continue;
            };
            if confirmed.is_none_or(|old| !near(old, q)) {
                footing = support::Observation::default();
                ensure!(!active, SceneLost("紫点位置改变"));
                candidate = None;
                probe.pending = None;
                confirmed = Some(q);
                self.status("确认紫点");
                self.wait(self.options.moving, false)?;
                continue;
            }
            round.goal = Some(q);
            round.started.get_or_insert_with(Instant::now);
            if round.automatic.is_none() {
                // A retry releases the output gate while waiting. Do not
                // overwrite manual input during the two new confirmation frames.
                round.retry = round.retry.take().filter(|retry| near(retry.goal, q));
                let input = if let Some(retry) = &mut round.retry {
                    if !retry.current(self.options) {
                        self.event("nav_recover", "reason=manual_override revisit=false");
                        return Ok("已取消原目标重试".into());
                    }
                    round.blocked_drop = retry.blocked_drop;
                    round.failed_lift = retry.failed_lift.clone();
                    round.recovery.clone_from(&retry.recovery);
                    if round.failed_lift.is_some() {
                        // A retry starts with a fresh Observation. Do not let
                        // its first floor sample count as an already settled
                        // landing, otherwise a failed lift can be cleared
                        // before the vertical escape gets a turn.
                        footing = support::Observation::released(Instant::now());
                    }
                    retry.input
                } else {
                    ManualInput::read(self.options)
                };
                if !cfg!(test) && crate::hook::key_is_down(27) {
                    confirmed = None;
                    self.wait(self.options.idle, false)?;
                    continue;
                }
                self.escape = Some(input.escape);
                let epoch = input.automatic;
                let pause = self.gate.stop_for_navigation();
                self.event(
                    "nav_pause",
                    format!(
                        "confirmed player={p:?} goal={q:?} automatic_running={} epoch={epoch}",
                        pause.was_running
                    ),
                );
                round.progress.observe(p, Instant::now());
                round.automatic = Some((input, pause));
                // Plan from a fresh frame after stopping the old schedule.
                self.wait(self.options.moving, true)?;
                continue;
            }
            if round
                .progress
                .stalled(p, Instant::now(), self.options.timeout)
            {
                self.event(
                    "nav_stall",
                    format!("reason=no_progress player={p:?} goal={q:?}"),
                );
                return Err(RouteExhausted("黄点持续没有进展，已松键").into());
            }
            if let Some((frame, ref terrain)) = locked {
                if !s.terrain.consistent_with(terrain)
                    && is_transient_unanchored(frame, terrain, s, confirmed.unwrap_or(q))
                {
                    let now = Instant::now();
                    let since = *unanchored_since.get_or_insert(now);
                    if unanchored_frames < TRANSIENT_UNANCHORED_FRAMES
                        && now.duration_since(since) < TRANSIENT_UNANCHORED_WINDOW
                    {
                        unanchored_frames += 1;
                        if unanchored_frames == 1 {
                            self.event(
                                "nav_recover",
                                format!(
                                    "reason=transient_unanchored stage=navigate shelves={} player={p:?}",
                                    s.terrain.shelves.len()
                                ),
                            );
                        }
                        self.wait(self.options.moving, active)?;
                        continue;
                    }
                }
                ensure!(
                    s.frame == frame && s.terrain.consistent_with(terrain),
                    SceneLost("地图位置、尺寸或地标改变")
                );
                unanchored_frames = 0;
                unanchored_since = None;
            }
            // A failed lift must acquire the navigation lease before its
            // escape action. This branch runs before the normal observation,
            // because a hidden rope has no usable footing by definition.
            if round.failed_lift.is_some() && !active {
                locked = Some((s.frame, s.terrain.clone()));
                lease = Some(self.acquire()?);
                footing.acquired(Instant::now());
                continue;
            }
            // Do not let the ordinary 1.5 second unsupported timeout abort a
            // rope escape before its first opposite direction is sent.
            let now = Instant::now();
            let observation = if round.failed_lift.is_some() {
                footing.observe_failed_lift(s, p, now)?
            } else {
                footing.observe(s, p, active || self.target.is_some(), now)?
            };
            let observation = match observation {
                Footing::Grounded => support::BlockedDrop::contact(&mut round.blocked_drop, s)?
                    .map_or(Footing::Grounded, Footing::Contact),
                // Reacquiring output requires several frames of landing
                // review. Keep the blocked column through those frames.
                other @ Footing::Waiting { .. } => other,
                other => {
                    round.blocked_drop = None;
                    other
                }
            };
            let mut lift_context = None;
            round.pending_recovery = None;
            let recovery = if let Some(failed) = round.failed_lift.clone() {
                match observation {
                    Footing::Grounded => {
                        // A stable shelf means the lift has already ended
                        // safely, even if it stopped on a different visible
                        // level than the planned destination.
                        self.event(
                            "nav_recover",
                            format!(
                                "reason=failed_lift_landed at={p:?} shelf={:?}",
                                s.terrain.on(p)
                            ),
                        );
                        round.failed_lift = None;
                        None
                    }
                    Footing::Waiting { sampling, .. } => {
                        // A moving marker, an uncertain floor, or an unsettled
                        // contact is not enough evidence to send the opposite
                        // direction. Observation requires a stable contact for
                        // 550 ms before the saved upper and lower shelves can
                        // authorize an escape.
                        probe.pending = None;
                        candidate = None;
                        self.status(if s.terrain.footing(p).is_some() {
                            "绳索落点已出现，等待稳定后继续寻路"
                        } else {
                            "绳索动作中断，等待黄点稳定后上下脱困"
                        });
                        self.wait(
                            if active || self.target.is_some() || sampling {
                                self.options.moving
                            } else {
                                self.options.idle
                            },
                            active,
                        )?;
                        continue;
                    }
                    Footing::Contact(contact) => {
                        // Preserve real rope exits and normal ledge corrections.
                        // The extra pixel only authorizes vertical recovery.
                        let step = if failed.phase != support::FailedLiftPhase::Exhausted {
                            match round.recovery.failed_lift(
                                &failed,
                                contact,
                                s,
                                self.options,
                                &failures,
                            ) {
                                Ok(step) => step,
                                Err(error) => return Err(error),
                            }
                        } else {
                            let step = round.recovery.take(contact, s, self.options, &failures)?;
                            if matches!(step.action, Action::Lift(_)) {
                                lift_context =
                                    Some(support::FailedLift::from_contact(s, p, step, contact));
                            }
                            step
                        };
                        round.pending_recovery = Some(contact);
                        motion = Motion::default();
                        corridor = Corridor::default();
                        footing = support::Observation::default();
                        self.event(
                            "nav_recover",
                            format!(
                                "reason=failed_lift_escape at={p:?} contact={contact:?} failed={:?} phase={:?} next={step:?}",
                                failed.lift, failed.phase,
                            ),
                        );
                        Some(vec![step])
                    }
                }
            } else {
                match observation {
                    Footing::Grounded => None,
                    Footing::Waiting { first, sampling } => {
                        probe.pending = None;
                        candidate = None;
                        if first {
                            // A horizontal tap cannot explain time or distance
                            // spent airborne. Landing now owns the stability check.
                            motion.end_segment();
                            corridor = Corridor::default();
                            let prediction = s.preview_with_jump(&failures, can_jump, rope);
                            self.event(
                                "nav_airborne",
                                format!(
                                    "observed={p:?} anchored={} player_support={:?} goal_support={:?} prediction={prediction:?}",
                                    s.terrain.anchored, s.terrain.footing(p), s.terrain.on(q)
                                ),
                            );
                            // Before acquiring the lease, only a direct fall
                            // onto the goal justifies tracking an occluded marker.
                            if !active
                                && !s.tracked
                                && self.target.is_none()
                                && prediction.is_some_and(|(landing, path)| {
                                    landing.is_some() && path.is_empty()
                                })
                            {
                                self.target = tracking::Target::begin(s, confirmed.unwrap_or(q), p);
                                if self.target.is_some() {
                                    locked = Some((s.frame, s.terrain.clone()));
                                }
                            }
                        }
                        self.status(if s.terrain.shelves.is_empty() {
                            "已识别标记，未识别到平台，暂不移动"
                        } else if !s.terrain.anchored && s.terrain.on(p).is_none() {
                            "未确认黄点所在平台，正在重新识别"
                        } else {
                            "等待黄点在平台落稳"
                        });
                        self.wait(
                            if active || self.target.is_some() || sampling {
                                self.options.moving
                            } else {
                                self.options.idle
                            },
                            active,
                        )?;
                        continue;
                    }
                    Footing::Contact(contact) => {
                        if !active {
                            // Reconfirm the same contact after acquiring the output lease.
                            locked = Some((s.frame, s.terrain.clone()));
                            lease = Some(self.acquire()?);
                            footing.acquired(Instant::now());
                            continue;
                        }
                        let step = round.recovery.take(contact, s, self.options, &failures)?;
                        round.pending_recovery = Some(contact);
                        self.event(
                            "nav_recover",
                            format!(
                                "reason={} at={p:?} contact={contact:?} next={step:?}",
                                contact.reason()
                            ),
                        );
                        motion = Motion::default();
                        corridor = Corridor::default();
                        footing = support::Observation::default();
                        Some(vec![step])
                    }
                }
            };
            let feedback = motion.observe(p, s.terrain.dark, Instant::now());
            ensure!(
                feedback != Feedback::Unstable,
                RouteExhausted("松开方向键后位置持续变化，已松键")
            );
            if feedback == Feedback::Wait {
                self.wait(self.options.moving, true)?;
                continue;
            }
            if let Feedback::Blocked(block) = feedback {
                round.blocked_drop = support::BlockedDrop::after_block(s, &failures);
                if round.blocked_drop.is_some() {
                    self.event("nav_recover", format!("reason=blocked_drop at={p:?}"));
                }
                self.reject(&mut failures, block, &mut corridor)?;
                self.status("连续三次无位移，复核地图并寻找其他方向");
                self.wait(self.options.moving.max(120), true)?;
                continue;
            }
            let recovering = recovery.is_some();
            let Some(route) = recovery.or_else(|| corridor.route(s, &failures, self.options))
            else {
                let stalled = failures
                    .last()
                    .is_some_and(|m| m.walking() && near(m.to, p));
                if active && !recovered && !s.tracked && !failures.is_empty() {
                    // One fresh search within the same lease, target and deadline.
                    // Retain failed transitions so a missed ledge cannot loop.
                    recovered = true;
                    self.status("路线受阻，松键后重新确认地图和落点");
                    self.event(
                        "nav_recover",
                        format!("player={p:?} goal={q:?} failures={failures:?}"),
                    );
                    self.wait(350, true)?;
                    self.target = None;
                    self.roi = None;
                    self.vision.forget_terrain();
                    for _ in 0..2 {
                        let check = self
                            .read(MapRead::Moving)?
                            .context(SceneLost("重新寻路时地图不可见"))?;
                        let (at, goal) = check
                            .pair()
                            .context(SceneLost("重新寻路时标记缺失或冲突"))?;
                        ensure!(
                            check.frame == s.frame
                                && check.terrain.consistent_with(&s.terrain)
                                && near(q, goal)
                                && check.terrain.footing(at).is_some(),
                            SceneLost("重新寻路时地图、目标或落点变化")
                        );
                        self.wait(self.options.moving, true)?;
                    }
                    failures.retain(|m| !m.walking());
                    self.state.lock().failures.clone_from(&failures);
                    motion = Motion::default();
                    corridor = Corridor::default();
                    last_plan = None;
                    continue;
                }
                ensure!(!stalled, NoDisplacement);
                ensure!(
                    can_jump || s.plan_with_jump(&failures, true, rope).is_none(),
                    RouteExhausted("路线需要跳跃，请先设置跳跃键")
                );
                if candidate.is_some() || self.frames % 25 == 3 {
                    self.event(
                        "nav_plan",
                        format!(
                            "unreachable player={p:?} goal={q:?} terrain={:?}",
                            s.terrain
                        ),
                    );
                }
                candidate = None;
                match probe.observe(s, p, q) {
                    ProbeAction::Review => {
                        self.status("未找到路线，正在复核平台和绳索");
                        self.wait(self.options.idle, active)?;
                    }
                    ProbeAction::Move(m) => {
                        if !active {
                            lease = Some(self.acquire()?);
                            locked = Some((s.frame, s.terrain.clone()));
                            continue;
                        }
                        probe.start(p, m);
                        self.event("nav_probe", format!("origin={p:?} goal={q:?} search={m:?}"));
                        self.status("未找到路线，短移后重新识别");
                        self.state.lock().steps += 1;
                        let tap = motion.tap(m, p, self.options, s.terrain.dark).min(70);
                        self.act(m, s, tap, round, None)?;
                        motion.released(m, p, tap, Instant::now(), None);
                        self.wait(self.options.moving.max(80), true)?;
                    }
                    ProbeAction::Wait => {
                        ensure!(!active, RouteExhausted("复核后仍无可通行路线，已松键"));
                        self.status("两点已找到，等待可通行路线");
                        self.wait(self.options.idle, false)?;
                    }
                }
                continue;
            };
            probe.pending = None;
            let Some(&m) = route.first() else {
                // Starting on the target is valid. Take ownership before the
                // final check so an intervening task cannot move the player.
                if !active && self.options.collect.is_some() {
                    locked = Some((s.frame, s.terrain.clone()));
                    lease = Some(self.acquire()?);
                    continue;
                }
                self.wait(self.options.moving, active)?;
                let review = self.read(MapRead::Arrival)?;
                let Some((fresh, (player, goal))) = review.as_ref().and_then(|v| {
                    let pair = v.pair()?;
                    (v.frame == s.frame && v.terrain.consistent_with(&s.terrain) && near(pair.1, q))
                        .then_some((v, pair))
                }) else {
                    if active {
                        let detail = match review.as_ref() {
                            None => "未读到地图",
                            Some(v)
                                if v.frame != s.frame || !v.terrain.consistent_with(&s.terrain) =>
                            {
                                "地图地标改变"
                            }
                            Some(v) if v.ambiguous => "标记冲突",
                            Some(v) if v.player.is_none() => "黄点丢失",
                            Some(v) if v.goal.is_none() => "紫点被遮挡或消失",
                            _ => "紫点位置改变",
                        };
                        return Err(SceneLost(detail).into());
                    }
                    confirmed = None;
                    candidate = None;
                    continue;
                };
                if near(player, p)
                    && s.terrain.at_target(p, q)
                    && fresh.terrain.at_target(player, goal)
                {
                    self.check(true)?;
                    round.check_manual(self.options)?;
                    self.event(
                        "nav_arrival",
                        format!(
                            "player={player:?} target={goal:?} confirmations=2 tracked={}",
                            s.tracked || fresh.tracked
                        ),
                    );
                    let outcome = if let Some(collect) = self.options.collect {
                        // Bind the optional task to this arrival, not the start of
                        // an arbitrarily long wait for a marker.
                        let follow = self.tasks.selected(self.options);
                        let pause = self.gate.collection_pause()?;
                        self.event(
                            "nav_collect",
                            format!("automatic_running={}", pause.was_running()),
                        );
                        round.goal = Some(goal);
                        let answer = self.collect(collect, fresh, round)?;
                        round.stage = Stage::Answered;
                        pause.complete();
                        drop(lease);
                        match follow {
                            Ok(Some(task)) => self.follow(task, answer)?,
                            Ok(None) => {
                                FollowOutcome::Complete("已到达紫点，已发送采集键和四个方向".into())
                            }
                            Err(error) => {
                                self.event(
                                    "nav_follow",
                                    format!(
                                        "task_id={:?} skipped=invalid reason={error:#}",
                                        self.options.follow
                                    ),
                                );
                                FollowOutcome::Incomplete(format!(
                                    "已发送四个方向，跳过后续任务 · {error}"
                                ))
                            }
                        }
                    } else {
                        drop(lease);
                        FollowOutcome::Complete("已到达紫点，已松键".into())
                    };
                    let message = match outcome {
                        FollowOutcome::Complete(message) => {
                            let (input, _pause) =
                                round.automatic.take().context("缺少自动按键暂停状态")?;
                            self.resume_automatic(input, "completed")?;
                            message
                        }
                        FollowOutcome::Incomplete(message) => {
                            self.event(
                                "nav_automatic",
                                "requested_start=false reason=follow_incomplete",
                            );
                            round.automatic = None;
                            format!("{message} · 未开启自动按键")
                        }
                    };
                    self.event("nav_automatic", "navigation_output_released=true");
                    return Ok(message);
                }
                continue;
            };
            if !active {
                if candidate.take().is_none_or(
                    |(frame, old, prev, ref terrain): (Rect, Move, Point, plan::Terrain)| {
                        frame != s.frame
                            || !s.terrain.consistent_with(terrain)
                            || old.action != m.action
                            || !near(old.to, m.to)
                            || (prev.0 - p.0).abs() > 2
                            || (prev.1 - p.1).abs() > 1
                    },
                ) {
                    candidate = Some((s.frame, m, p, s.terrain.clone()));
                    self.wait(self.options.moving, false)?;
                    continue;
                }
                locked = Some((s.frame, s.terrain.clone()));
                self.event("nav_plan", format!("initial={route:?} map={:?}", s.terrain));
                lease = Some(self.acquire()?);
                // Automatic input has stopped, but its motion may outlast
                // the handoff. Reuse the released-key landing check before
                // the first movement, then plan from the actual position.
                if s.terrain.anchored && s.terrain.dark {
                    footing = support::Observation::handoff(Instant::now(), p);
                    if self.target.is_none() {
                        self.target = tracking::Target::begin(s, confirmed.unwrap_or(q), p);
                    }
                    corridor = Corridor::default();
                }
                continue;
            }
            if feedback == Feedback::Oscillating && m.walking() {
                let blocked = route.get(1).copied().unwrap_or(Move { to: p, ..m });
                self.reject(&mut failures, blocked, &mut corridor)?;
                self.event(
                    "nav_motion",
                    format!("local_reversals=3 player={p:?} entrance={m:?} excluded={blocked:?}"),
                );
                self.status("同层反复折返，正在调整路线");
                self.wait(self.options.moving.max(120), true)?;
                continue;
            }
            if last_plan != Some(m) {
                self.event(
                    "nav_plan",
                    format!("route={route:?} attempts={}", failures.len()),
                );
                last_plan = Some(m);
            }
            let step = {
                let mut state = self.state.lock();
                state.steps += 1;
                state.steps
            };
            let start = Instant::now();
            let tap = if recovering && m.walking() {
                self.options.tap.max(RECOVERY_WALK_TAP_MS)
            } else if matches!(m.action, Action::Walk(_) | Action::Edge(_)) {
                motion.tap(m, p, self.options, s.terrain.dark)
            } else {
                0
            };
            if self.target.is_none() {
                self.target = tracking::Target::begin(s, confirmed.unwrap_or(q), p);
            }
            let lift_attempt = matches!(m.action, Action::Lift(_))
                && (round.failed_lift.is_none() || lift_context.is_some());
            let outcome = self.act(m, s, tap, round, lift_context);
            let released = Instant::now();
            self.event(
                "nav_step",
                format!(
                    "step={} from={p:?} goal={q:?} next={m:?} duration_ms={} outcome={outcome:?}",
                    step,
                    start.elapsed().as_millis()
                ),
            );
            if m.walking() {
                outcome?;
                if recovering {
                    // Do not feed an uncertain contact into the speed estimator.
                    // Require normal support and a stable landing before planning.
                    footing = support::Observation::released(released);
                } else {
                    motion.released(m, p, tap, released, route.get(1).map(|step| step.action));
                }
                self.wait(self.options.moving, true)?;
            } else {
                motion.end_segment();
                let actual = match outcome? {
                    MoveOutcome::Complete => {
                        if m.action == Action::Descend {
                            round.blocked_drop = None;
                        }
                        if lift_attempt {
                            round.failed_lift = None;
                        }
                        continue;
                    }
                    MoveOutcome::Missed(m) => {
                        // The execution layer found a stable floor at a
                        // different level. This is a normal replanning case,
                        // not a stranded rope, so discard the escape guard.
                        if lift_attempt {
                            round.failed_lift = None;
                        }
                        m
                    }
                    MoveOutcome::Unconfirmed(m) => {
                        footing = support::Observation::released(released);
                        self.roi = None;
                        m
                    }
                };
                self.reject_transition(&mut failures, m, actual, &mut corridor)?;
                self.status("落点与计划不符，从实际位置重新选路");
                self.wait(self.options.moving, true)?;
            }
        }
    }
    fn reject_transition(
        &self,
        failures: &mut Vec<Move>,
        planned: Move,
        actual: Move,
        corridor: &mut Corridor,
    ) -> Result<()> {
        // A failed drop can also consume an attempt on the rope. Replanning
        // must account for both, but a repeated tap counts only once.
        self.reject(failures, planned, corridor)?;
        if !planned.same_passage(actual) {
            self.reject(failures, actual, corridor)?;
        }
        Ok(())
    }
    fn reject(&self, failures: &mut Vec<Move>, m: Move, corridor: &mut Corridor) -> Result<()> {
        failures.push(m);
        *corridor = Corridor::default();
        self.state.lock().failures.clone_from(failures);
        self.event(
            "nav_replan",
            format!("rejected={m:?} failures={}", failures.len()),
        );
        ensure!(
            failures.len() < 8,
            RouteExhausted("可用通道尝试完毕，已松键")
        );
        Ok(())
    }
}
#[cfg(test)]
mod tests;
