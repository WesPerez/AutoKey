mod arrows;
mod collection;
mod follow;
pub(crate) use follow::Continuation;
use follow::Tasks;
mod execution;
mod motion;
mod plan;
use motion::{Corridor, Feedback, Motion};
mod registration;
mod samples;
mod tracking;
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
        let Some(i) = t.on(p) else {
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
            if t.on(origin) != Some(i) || moved < 0 || moved >= radius {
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

#[derive(Default)]
struct RoundInput {
    automatic: Option<(u64, crate::output_gate::NavigationPause)>,
    resume_requested: bool,
    goal: Option<Point>,
    stage: Stage,
    started: Option<Instant>,
}

#[derive(Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Moving,
    Collecting,
    Answered,
}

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
fn landed(m: Move, p: Point) -> bool {
    (p.1 - m.to.1).abs() <= 3 && (p.0 - m.to.0).abs() <= 6
}
// Do not count a sequence of small advances as being at rest. The most
// advanced height is allowed to jitter back by one pixel, but any further
// progress restarts the full observation interval.
struct Landing {
    height: i32,
    since: Instant,
    confirmations: u32,
}
impl Landing {
    fn at(height: i32, since: Instant) -> Self {
        Self {
            height,
            since,
            confirmations: 0,
        }
    }
    fn observe(&mut self, y: i32, rising: bool, now: Instant) {
        let advancing = if rising {
            y < self.height
        } else {
            y > self.height
        };
        if advancing || self.height.abs_diff(y) > 1 {
            *self = Self::at(y, now);
        } else {
            self.confirmations += 1;
        }
    }
    fn ready(&self, vertical: bool, now: Instant) -> bool {
        self.confirmations >= 2
            && (!vertical || now.duration_since(self.since) >= Duration::from_millis(160))
    }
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
    fn read(&mut self, preview: bool) -> Result<Option<Scene>> {
        let mut result = self.read_frame(preview);
        // An ROI may have missed a border. Recheck once in the same cycle
        // while stationary. During a held action, release on loss instead.
        if matches!(result, Ok(None)) && self.roi.is_some() && !self.gate.automatic_paused() {
            self.check(false)?;
            self.wide_capture = true;
            self.roi = None;
            result = self.read_frame(preview);
        }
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
    fn read_frame(&mut self, preview: bool) -> Result<Option<Scene>> {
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
                self.event("nav_capture", format!("roi={region:?} error={e:#}"));
                return Ok(None);
            }
            Err(e) if !preview => {
                self.event("nav_capture", format!("search_error={e:#}"));
                return Ok(None);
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
            return Ok(None);
        };
        let elapsed = started.elapsed();
        let vision_us = elapsed.saturating_sub(grabbed).as_micros();
        let refresh = preview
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
        Ok(Some(s))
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

    fn monitor(&mut self) -> Result<String> {
        let mut round = RoundInput::default();
        loop {
            let result = self.navigate(false, &mut round);
            self.check(false)?;
            let message = match result {
                Ok(message) => message,
                Err(error)
                    if error.is::<SceneLost>()
                        || error.is::<FocusLost>()
                        || error.is::<keys::InputBusy>() =>
                {
                    // Held keys and the workflow lease have been released.
                    // Do not inject automatic keys between two attempts.
                    if let Some(busy) = error.downcast_ref::<keys::InputBusy>() {
                        self.status("等待松开按键及修饰键，随后重新识图");
                        let start = Instant::now();
                        while keys::input_busy(busy.0) {
                            self.wait(40, false)?;
                        }
                        self.wait(100, false)?;
                        self.event(
                            "nav_recover",
                            format!(
                                "reason=input_busy waited_ms={}",
                                start.elapsed().as_millis()
                            ),
                        );
                    } else {
                        self.status(format!("{error}，等待前台并重新识别"));
                        self.wait(750, false)?;
                    }
                    while !keys::focused(self.snap.target()) {
                        self.wait(self.options.idle, false)?;
                    }
                    if round.stage == Stage::Moving {
                        self.reset_round();
                        if self.read(false)?.and_then(|s| s.pair()).is_none() {
                            self.resume(&mut round, false)?;
                            self.escape = None;
                            round = RoundInput::default();
                        }
                        continue;
                    }
                    if round.stage == Stage::Answered {
                        self.resume(&mut round, true)?;
                    }
                    format!("{error}，本轮采集不重复执行")
                }
                Err(error) if error.is::<RouteExhausted>() => {
                    self.resume(&mut round, false)?;
                    error.to_string()
                }
                Err(error) if error.is::<collection::PromptTimeout>() => error.to_string(),
                Err(error) => return Err(error),
            };
            self.escape = None;
            self.event("nav_round", &message);
            let last = round.goal.context("本轮目标位置丢失")?;
            round = RoundInput::default();
            self.target = None;
            self.status(format!("{message} · 等待下一个紫点"));
            let mut absent = 0;
            loop {
                self.wait(self.options.idle, false)?;
                if !keys::focused(self.snap.target()) {
                    absent = 0;
                    continue;
                }
                let frame = self.read(false)?;
                if tracking::next_target(last, frame.as_ref(), &mut absent) {
                    break;
                }
            }
            self.reset_round();
        }
    }

    fn reset_round(&mut self) {
        self.target = None;
        self.roi = None;
        self.vision = Default::default();
        self.run_id = keys::owner();
        self.frames = 0;
        let mut state = self.state.lock();
        state.steps = 0;
        state.sent = 0;
        state.failures.clear();
        state.prompts.clear();
    }

    fn resume(&self, round: &mut RoundInput, completed: bool) -> Result<()> {
        if round.resume_requested {
            return Ok(());
        }
        let Some((epoch, pause)) = round.automatic.as_ref() else {
            return Ok(());
        };
        let epoch = *epoch;
        if !completed && !pause.was_running {
            self.event(
                "nav_automatic",
                "requested_start=false reason=previously_off",
            );
            round.automatic = None;
            return Ok(());
        }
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
        self.check(true)?;
        // Start the schedule now. Keep its output gated until the first
        // workflow round returns, including the gap before the first step.
        self.tasks
            .commands
            .send(crate::AppCommand::ResumeAutomatic {
                epoch,
                generation: self.snap.generation(),
                run: self.run_id,
            })
            .context("自动按键调度线程已关闭")?;
        round.resume_requested = true;
        self.event(
            "nav_automatic",
            format!("requested_start=true epoch={epoch} completed={completed}"),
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
                .read(true)?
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
        let follow = self.tasks.selected(self.options)?;
        self.status("请切到绑定窗口，等待紫点出现");
        let mut confirmed = None;
        let mut lease = None;
        let mut motion = Motion::default();
        let mut corridor = Corridor::default();
        let mut floating_since = None;
        let mut last_plan = None;
        let mut failures = Vec::new();
        let mut locked = None;
        let mut candidate = None;
        let mut probe = Probe::default();
        let mut recovered = false;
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
            let scene = self.read(false)?;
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
                let armed = crate::hook::escape_epoch();
                if !cfg!(test) && crate::hook::key_is_down(27) {
                    confirmed = None;
                    self.wait(self.options.idle, false)?;
                    continue;
                }
                self.escape = Some(armed);
                let epoch = crate::control_keys::start_epoch();
                let pause = self.gate.stop_for_navigation();
                self.event(
                    "nav_pause",
                    format!(
                        "confirmed player={p:?} goal={q:?} automatic_running={} epoch={epoch}",
                        pause.was_running
                    ),
                );
                round.automatic = Some((epoch, pause));
                // Plan from a fresh frame after stopping the old schedule.
                self.wait(self.options.moving, true)?;
                continue;
            }
            if let Some((frame, ref terrain)) = locked {
                ensure!(
                    s.frame == frame && s.terrain.consistent_with(terrain),
                    SceneLost("地图位置、尺寸或地标改变")
                );
            }
            if s.terrain.on(p).is_none() {
                probe.pending = None;
                candidate = None;
                if floating_since.is_none() {
                    self.event(
                        "nav_airborne",
                        format!(
                            "observed={p:?} prediction={:?}",
                            s.preview_with_jump(&failures, can_jump, rope)
                        ),
                    );
                }
                let start = floating_since.get_or_insert_with(Instant::now);
                ensure!(
                    !active || start.elapsed() < Duration::from_millis(1500),
                    RouteExhausted("未确认落脚点，已松键")
                );
                self.status(if s.terrain.shelves.is_empty() {
                    "已识别标记，未识别到平台，暂不移动"
                } else {
                    "等待黄点落到平台"
                });
                self.wait(
                    if active {
                        self.options.moving
                    } else {
                        self.options.idle
                    },
                    active,
                )?;
                continue;
            }
            floating_since = None;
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
                self.reject(&mut failures, block, &mut corridor)?;
                self.status("连续三次无位移，复核地图并寻找其他方向");
                self.wait(self.options.moving.max(120), true)?;
                continue;
            }
            let Some(route) = corridor.route(s, &failures, self.options) else {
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
                            .read(false)?
                            .context(SceneLost("重新寻路时地图不可见"))?;
                        let (at, goal) = check
                            .pair()
                            .context(SceneLost("重新寻路时标记缺失或冲突"))?;
                        ensure!(
                            check.frame == s.frame
                                && check.terrain.consistent_with(&s.terrain)
                                && near(q, goal)
                                && check.terrain.on(at).is_some(),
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
                ensure!(
                    !stalled,
                    RouteExhausted("连续三次无位移，复核后无其他安全路线，请检查方向键或步长")
                );
                ensure!(
                    can_jump || s.plan_with_jump(&failures, true, rope).is_none(),
                    "路线需要跳跃，请先设置跳跃键"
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
                        self.act(m, p, q, s, self.options.tap.min(70))?;
                        motion.released(m, p, self.options.tap.min(70), Instant::now());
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
                let review = self.read(true)?;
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
                if near(player, p) && fresh.plan(&failures).is_some_and(|r| r.is_empty()) {
                    self.check(true)?;
                    self.event(
                        "nav_arrival",
                        format!(
                            "player={player:?} target={goal:?} confirmations=2 tracked={}",
                            s.tracked || fresh.tracked
                        ),
                    );
                    let message = if let Some(collect) = self.options.collect {
                        ensure!(
                            self.tasks.selected(self.options)? == follow,
                            "后续任务已修改，请重新确认"
                        );
                        let pause = self.gate.collection_pause()?;
                        self.event(
                            "nav_collect",
                            format!("automatic_running={}", pause.was_running()),
                        );
                        round.goal = Some(goal);
                        self.collect(collect, fresh, &mut round.stage)?;
                        round.stage = Stage::Answered;
                        pause.complete();
                        self.resume(round, true)?;
                        drop(lease);
                        if let Some(task) = follow {
                            self.follow(task)?
                        } else {
                            "已到达紫点，已发送采集键和四个方向".into()
                        }
                    } else {
                        drop(lease);
                        self.resume(round, true)?;
                        "已到达紫点，已松键".into()
                    };
                    round.automatic = None;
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
            let tap = if matches!(m.action, Action::Walk(_) | Action::Edge(_)) {
                motion.tap(m, p, self.options, s.terrain.dark)
            } else {
                0
            };
            if self.target.is_none() {
                self.target = tracking::Target::begin(s, confirmed.unwrap_or(q), p);
            }
            let outcome = self.act(m, p, q, s, tap);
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
                motion.released(m, p, tap, released);
                self.wait(self.options.moving, true)?;
            } else {
                motion.clear_turns();
                if !outcome? {
                    self.reject(&mut failures, m, &mut corridor)?;
                    self.status("落点与计划不符，从实际位置重新选路");
                    self.wait(self.options.moving, true)?;
                }
            }
        }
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
